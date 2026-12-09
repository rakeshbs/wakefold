//! Wakefold adapter for the shared Pi benchmark in comparison/README.md.

#[path = "comparison/fixture.rs"]
mod fixture;
#[path = "comparison/resume_profile.rs"]
mod resume_profile;

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fixture::{Latencies, PendingResult, Phase, Replies, Settings};
use serde_json::json;
use tokio::sync::mpsc;
use wakefold::{
    AgentSettings, CancellationToken, ChatId, JsonValue, Message, ModelRequest, ModelResponse,
    Provider, ProviderError, RunOptions, RunOutcome, ScheduledRunConfig, Skill, Tool, ToolCall,
    ToolContext, ToolError, ToolOutput, ToolSpec, WaitOn, WaitResolver, WakeEvent, WorkspaceStore,
};

struct Script<'a> {
    replies: &'a Replies,
    latency: &'a Arc<Latencies>,
}

fn check_history(tag: &str, messages: &[Message]) {
    let prompts = messages
        .iter()
        .filter(|message| matches!(message, Message::User(text) if text.starts_with("case-")))
        .count();
    assert_eq!(prompts, fixture::turn(tag), "{tag}");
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
                check_history(tag, request.messages);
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
                tracing::trace!(target: "wakefold::resume_profile", stage = "model_entered", tag);
                self.latency.resume(tag);
                check_history(tag, request.messages);
                assert!(
                    request
                        .messages
                        .iter()
                        .any(|message| matches!(message, Message::Assistant(reply)
                    if reply.tool_calls().iter().any(|call| call.id.as_str() == tag)))
                );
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
    Waiting(PendingResult),
    Finished,
}

// Keep the external sender independent of the single-threaded agent scheduler.
struct ResultWriter {
    resolver: WaitResolver,
    width: usize,
    receipts: Arc<Latencies>,
}

impl ResultWriter {
    fn from_env(settings: &Settings) -> Option<Self> {
        let width = match std::env::var("BENCH_DELIVERY").as_deref() {
            Err(std::env::VarError::NotPresent) => return None,
            Ok("sequential") => 1,
            Ok("burst16") => 16,
            _ => panic!("BENCH_DELIVERY must be sequential or burst16"),
        };
        println!("result_writer max_in_flight={width}");
        Some(Self {
            resolver: WaitResolver::new(WorkspaceStore::open(&settings.state).unwrap()).unwrap(),
            width,
            receipts: Arc::default(),
        })
    }

    async fn submit(&self, pending: &[PendingResult], script: &Script<'_>) {
        let items: Vec<_> = pending
            .iter()
            .map(|item| {
                (
                    item.tag.clone(),
                    item.address.clone(),
                    WakeEvent::Webhook(json!(script.replies.tool_result(&item.tag))),
                )
            })
            .collect();
        let resolver = self.resolver.clone();
        let latency = Arc::clone(script.latency);
        let receipts = self.receipts.clone();
        let width = self.width;
        tokio::task::spawn_blocking(move || {
            for chunk in items.chunks(width) {
                let deliveries = chunk.iter().map(|(tag, id, event)| async {
                    tracing::trace!(target: "wakefold::resume_profile", stage = "delivery_started", tag = tag.as_str());
                    latency.deliver(tag.clone());
                    receipts.deliver(tag.clone());
                    assert!(resolver.resolve(id.clone(), event.clone()).await.unwrap());
                    receipts.resume(tag);
                });
                futures_executor::block_on(futures_util::future::join_all(deliveries));
            }
        })
        .await
        .unwrap();
    }
}

async fn deliver(
    pending: &[PendingResult],
    script: &Script<'_>,
    ingress: &mut WorkspaceStore,
    writer: Option<&ResultWriter>,
    outcomes: &mut mpsc::UnboundedReceiver<Outcome>,
) {
    tokio::time::sleep(fixture::HOLD).await;
    if let Some(writer) = writer {
        writer.submit(pending, script).await;
    } else {
        for item in pending {
            let event = WakeEvent::Webhook(json!(script.replies.tool_result(&item.tag)));
            script.latency.deliver(item.tag.clone());
            tracing::trace!(target: "wakefold::resume_profile", stage = "delivery_started", tag = item.tag.as_str());
            assert!(ingress.resolve_wait(&item.address, event).unwrap());
        }
    }
    tracing::trace!(target: "wakefold::resume_profile", stage = "wave_submitted");
    for _ in pending {
        assert!(matches!(outcomes.recv().await.unwrap(), Outcome::Finished));
    }
}

async fn workload(
    settings: &Settings,
    script: &Script<'_>,
    mut outcomes: mpsc::UnboundedReceiver<Outcome>,
    cancellation: &CancellationToken,
    start: Instant,
) {
    let writer = ResultWriter::from_env(settings);
    let mut ingress = WorkspaceStore::open(&settings.state).unwrap();
    if settings.phase == Phase::Resume {
        for pending in settings.read_pending().chunks(settings.wave) {
            deliver(
                pending,
                script,
                &mut ingress,
                writer.as_ref(),
                &mut outcomes,
            )
            .await;
        }
        tokio::time::sleep(fixture::SETTLE).await;
        settings.sample(settings.agents);
        if let Some(writer) = writer {
            writer.receipts.report_as("ack", settings.expected());
        }
        cancellation.cancel();
        return;
    }

    let agent = AgentSettings {
        model: "scripted".into(),
        instructions: "Use the scripted fixture.".into(),
        max_model_turns: NonZeroUsize::new(2).unwrap(),
        token_budget: 100_000,
        context_byte_budget: None,
        catalog: Default::default(),
        tool_grants: Default::default(),
    };
    let mut parked = Vec::new();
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
                let Outcome::Waiting(item) = outcomes.recv().await.unwrap() else {
                    panic!("expected a waiting turn");
                };
                pending.push(item);
            }
            pending.sort_unstable_by(|a, b| a.tag.cmp(&b.tag));
            if settings.park(turn) {
                parked.extend(pending);
            } else {
                deliver(
                    &pending,
                    script,
                    &mut ingress,
                    writer.as_ref(),
                    &mut outcomes,
                )
                .await;
            }
        }
        tokio::time::sleep(fixture::SETTLE).await;
        settings.sample(batch.end);
    }
    if let Some(writer) = writer {
        writer.receipts.report_as("ack", settings.expected());
    }
    if settings.phase == Phase::Prepare {
        settings.exit_with_pending(&parked, script.latency, start);
    }
    cancellation.cancel();
}

fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim asks libc to release unused allocator pages.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let settings = Settings::read();
    let profile = (settings.phase == Phase::Resume
        && std::env::var("BENCH_PROFILE").as_deref() == Ok("1"))
    .then(|| resume_profile::ResumeProfile::install(settings.agents));
    let replies = Replies::new();
    let latency = Arc::new(Latencies::default());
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
    let checkpoints = std::env::var("BENCH_CHECKPOINTS").unwrap_or_else(|_| "foreground".into());
    let store = match checkpoints.as_str() {
        "foreground" => WorkspaceStore::open(&settings.state),
        "background" => WorkspaceStore::open_with_background_checkpoints(&settings.state),
        _ => panic!("BENCH_CHECKPOINTS must be foreground or background"),
    }
    .unwrap();
    println!("checkpoints mode={checkpoints}");
    let start = Instant::now();
    let scheduler = store.run_admitted_agents(
        NonZeroUsize::new(settings.wave).unwrap(),
        &cancellation,
        |run| {
            tracing::trace!(target: "wakefold::resume_profile", stage = "run_tag", run_id = run.run_id.get(), tag = run.run_key.as_str());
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
                    Outcome::Waiting(PendingResult {
                        tag: run.run_key.clone(),
                        address: wait.id.clone(),
                    })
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
            workload(&settings, &script, outcomes, &cancellation, start),
            scheduler
        );
        result.unwrap();
    })
    .await
    .expect("benchmark workload stalled");
    latency.report(settings.expected());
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
    if let Some(profile) = profile {
        profile.write_trace();
    }
}
