//! Wakefold adapter for the shared Pi benchmark in comparison/README.md.

#[path = "comparison/fixture.rs"]
mod fixture;

use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fixture::{Latencies, Replies, Settings};
use serde_json::json;
use tokio::sync::mpsc;
use wakefold::{
    AgentSettings, CancellationToken, ChatId, JsonValue, Message, ModelRequest, ModelResponse,
    Provider, ProviderError, RunOptions, RunOutcome, ScheduledRunConfig, Skill, Tool, ToolCall,
    ToolContext, ToolError, ToolOutput, ToolSpec, WaitOn, WakeEvent, WorkspaceStore,
};

struct Script<'a> {
    replies: &'a Replies,
    latency: &'a Latencies,
}

#[async_trait]
impl Provider for Script<'_> {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let last = request
            .messages
            .iter()
            .rev()
            .find(|message| !matches!(message, Message::Developer(_)))
            .unwrap();
        Ok(match last {
            Message::User(tag) => {
                let prompts = request
                    .messages
                    .iter()
                    .filter(|message| matches!(message, Message::User(text) if text.starts_with("case-")))
                    .count();
                assert_eq!(prompts, fixture::turn(tag), "{tag}");
                ModelResponse::ToolCalls {
                    text: Some(self.replies.request.clone()),
                    calls: vec![ToolCall::new(
                        tag.as_str(),
                        fixture::TOOL,
                        fixture::arguments(tag),
                    )],
                }
            }
            Message::Tool(result) => {
                let tag = self.replies.check_result(result.value.as_str().unwrap());
                assert_eq!(result.call_id.as_str(), tag);
                self.latency.resume(tag);
                ModelResponse::Final(self.replies.answer.clone())
            }
            message => panic!("unexpected last message: {message:?}"),
        })
    }
}

struct Lookup;

#[async_trait]
impl Tool for Lookup {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "lookup",
            "Read a scripted fixture.",
            json!({"type":"object","properties":{"case":{"type":"string"}},"required":["case"]}),
        )
    }

    async fn call(&self, _: &JsonValue) -> Result<JsonValue, ToolError> {
        unreachable!("the benchmark uses durable waits")
    }

    async fn call_with_output(
        &self,
        _: ToolContext,
        arguments: &JsonValue,
    ) -> Result<ToolOutput, ToolError> {
        assert!(arguments["case"].as_str().unwrap().starts_with("case-"));
        Ok(ToolOutput::Wait(WaitOn::Webhook))
    }
}

enum Outcome {
    Waiting { tag: String, wait_id: String },
    Finished,
}

async fn workload(
    settings: &Settings,
    script: &Script<'_>,
    mut outcomes: mpsc::UnboundedReceiver<Outcome>,
    cancellation: &CancellationToken,
) {
    let mut ingress = WorkspaceStore::open(&settings.state).unwrap();
    let agent = AgentSettings {
        model: "scripted".into(),
        instructions: "Use the scripted fixture.".into(),
        max_model_turns: NonZeroUsize::new(2).unwrap(),
        token_budget: 100_000,
        context_byte_budget: None,
        catalog: Default::default(),
        tool_grants: Default::default(),
    };
    for batch in settings.batches() {
        for turn in 1..=settings.turns {
            for agent_id in batch.clone() {
                let tag = fixture::tag(agent_id, turn);
                ingress
                    .queue_chat_turn(
                        ChatId::from_u128(agent_id as u128 + 1),
                        &tag,
                        &tag,
                        &agent,
                        None,
                    )
                    .unwrap();
            }
            let mut pending = Vec::with_capacity(batch.len());
            for _ in batch.clone() {
                let Outcome::Waiting { tag, wait_id } = outcomes.recv().await.unwrap() else {
                    panic!("expected a waiting turn");
                };
                pending.push((tag, wait_id));
            }
            pending.sort_unstable();
            tokio::time::sleep(fixture::HOLD).await;
            for (tag, wait_id) in pending {
                let event = WakeEvent::Webhook(json!(script.replies.tool_result(&tag)));
                script.latency.deliver(tag);
                assert!(ingress.resolve_wait(&wait_id, event).unwrap());
            }
            for _ in batch.clone() {
                assert!(matches!(outcomes.recv().await.unwrap(), Outcome::Finished));
            }
        }
        tokio::time::sleep(fixture::SETTLE).await;
        settings.sample(batch.end);
    }
    cancellation.cancel();
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let settings = Settings::read();
    let replies = Replies::new();
    let latency = Latencies::default();
    settings.describe("wakefold", &replies);
    settings.check_space();
    let script = Script {
        replies: &replies,
        latency: &latency,
    };
    let tools: [&dyn Tool; 1] = [&Lookup];
    let skills = [Skill::built_in(
        "benchmark",
        "Scripted fixtures",
        "",
        &tools,
    )];
    let (sender, outcomes) = mpsc::unbounded_channel();
    let cancellation = CancellationToken::new();
    let store = WorkspaceStore::open(&settings.state).unwrap();
    let start = Instant::now();
    let scheduler = store.run_admitted_agents(
        NonZeroUsize::new(settings.wave).unwrap(),
        &cancellation,
        |_| {
            Some(ScheduledRunConfig::new(
                &script,
                &skills,
                RunOptions::new(2),
            ))
        },
        |run, outcome| {
            let outcome = match outcome {
                RunOutcome::Suspended(wait) => {
                    assert_eq!(wait.on, WaitOn::Webhook);
                    Outcome::Waiting {
                        tag: run.run_key.clone(),
                        wait_id: wait.id.clone(),
                    }
                }
                RunOutcome::Finished(report) => {
                    assert_eq!(report.answer, replies.answer);
                    Outcome::Finished
                }
                outcome => panic!("unexpected run outcome: {outcome:?}"),
            };
            sender.send(outcome).unwrap();
        },
    );
    tokio::time::timeout(Duration::from_secs(1_200), async {
        let ((), result) = tokio::join!(
            workload(&settings, &script, outcomes, &cancellation),
            scheduler
        );
        result.unwrap();
    })
    .await
    .expect("benchmark workload stalled");
    latency.report(settings.agents * settings.turns);
    let elapsed = start.elapsed().as_secs_f64();
    let database = rusqlite::Connection::open(settings.state.join("wakefold.sqlite3")).unwrap();
    let completed: usize = database
        .query_row(
            "SELECT count(*) FROM agent_runs WHERE status = 'completed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(completed, settings.agents * settings.turns);
    drop(database);
    println!(
        "done completed={completed} elapsed_s={elapsed:.3} closed_state_kib={}",
        settings.state_kib()
    );
}
