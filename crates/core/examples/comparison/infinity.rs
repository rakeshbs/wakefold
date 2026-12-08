//! Infinity adapter built as an example in the pinned upstream checkout.

mod fixture;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fixture::{Latencies, PendingResult, Phase, Replies, Settings};
use infinity_agent_core::ThreadId;
use infinity_agent_core::message::{InputMessage, InputMessageContent};
use infinity_agent_core::stores::{InMemoryConversationStore, InMemoryStateStore};
use infinity_agent_core::system::local::ChannelSender;
use infinity_agent_core::system::{
    AgentEvent, AgentSystemBuilder, ReplaySnapshot, StaticModel, ThreadObserver,
};
use infinity_agent_core::tools::{Tool, ToolContext};
use infinity_agent_core::traits::{ConversationStore, InputSender, StateStore};
use infinity_daemon::ids::UuidIdSource;
use infinity_daemon::memory_store::{PersistentConversationStore, PersistentStateStore};
use infinity_daemon::session_store::SessionStore;
use infinity_protocol::ModelRef;
use infinity_provider_protocol::completion::{
    CompletionError, CompletionRequest, FinalResponse, ModelStream, StreamChunk,
};
use infinity_provider_protocol::message::{
    AssistantContent, Message, ToolCall, ToolResult, ToolResultContent, UserContent,
};
use infinity_provider_protocol::{CompletionModel, ModelEntry, SingleModelProvider};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, mpsc};

#[derive(Clone)]
struct Script {
    replies: Arc<Replies>,
    latency: Arc<Latencies>,
}

fn check_history(tag: &str, messages: &[Message]) {
    let prompts = messages
        .iter()
        .filter(|message| matches!(message, Message::User { content }
            if matches!(content.as_slice(), [UserContent::Text(text)] if text.text.starts_with("case-"))))
        .count();
    assert_eq!(prompts, fixture::turn(tag), "{tag}");
}

#[async_trait]
impl CompletionModel for Script {
    async fn stream(&self, request: CompletionRequest) -> Result<ModelStream, CompletionError> {
        let Some(Message::User { content }) = request.chat_history.last() else {
            panic!("expected user text or a tool result");
        };
        let mut chunks = match content.as_slice() {
            [UserContent::Text(text)] => {
                let tag = &text.text;
                check_history(tag, &request.chat_history);
                vec![
                    Ok(StreamChunk::Text(self.replies.request.clone())),
                    Ok(StreamChunk::ToolCall(ToolCall::new(
                        tag,
                        fixture::TOOL,
                        fixture::arguments(tag),
                    ))),
                ]
            }
            [UserContent::ToolResult(result)] => {
                let [ToolResultContent::Text(text)] = result.content.as_slice() else {
                    panic!("expected the scripted result text");
                };
                let tag = self.replies.check_result(&text.text);
                assert_eq!(result.id, tag);
                self.latency.resume(tag);
                check_history(tag, &request.chat_history);
                assert!(request.chat_history.iter().any(|message| matches!(message, Message::Assistant { content }
                    if content.iter().any(|block| matches!(block, AssistantContent::ToolCall(call) if call.id == tag)))));
                vec![Ok(StreamChunk::Text(self.replies.answer.clone()))]
            }
            _ => panic!("unexpected user content: {content:?}"),
        };
        chunks.push(Ok(StreamChunk::Final(FinalResponse { usage: None })));
        Ok(Box::pin(futures_util::stream::iter(chunks)))
    }
}

struct Pending {
    tag: String,
    message: InputMessage,
}

impl From<Pending> for PendingResult {
    fn from(pending: Pending) -> Self {
        Self {
            tag: pending.tag,
            address: serde_json::to_string(&pending.message).expect("encode Infinity tool result"),
        }
    }
}

impl From<&PendingResult> for Pending {
    fn from(pending: &PendingResult) -> Self {
        Self {
            tag: pending.tag.clone(),
            message: serde_json::from_str(&pending.address).expect("decode Infinity tool result"),
        }
    }
}

struct Lookup {
    pending: mpsc::UnboundedSender<Pending>,
    replies: Arc<Replies>,
}

#[async_trait]
impl Tool<ChannelSender> for Lookup {
    fn name(&self) -> &str {
        fixture::TOOL
    }

    fn description(&self) -> &str {
        "Read a scripted fixture."
    }

    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"tool_name":{"type":"string"},"arguments":{"type":"object"}},"required":["tool_name","arguments"]})
    }

    async fn execute(
        &self,
        args: Value,
        id: rap_protocol::ToolCallId,
        call_id: Option<rap_protocol::ProviderCallId>,
        context: &ToolContext<ChannelSender>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let tag = args["arguments"]["case"]
            .as_str()
            .expect("lookup receives a case tag");
        assert_eq!(args, fixture::arguments(tag));
        self.pending
            .send(Pending {
                tag: tag.into(),
                message: input(
                    context.group_id.clone(),
                    UserContent::ToolResult(ToolResult {
                        id: id.into_inner(),
                        call_id: call_id.map(|id| id.into_inner()),
                        content: vec![ToolResultContent::text(self.replies.tool_result(tag))],
                    }),
                ),
            })
            .unwrap_or_else(|_| panic!("result collector closed"));
        Ok(())
    }
}

fn input(group_id: ThreadId, content: UserContent) -> InputMessage {
    InputMessage {
        content: InputMessageContent::User(content),
        group_id,
        metadata: None,
        synthetic: None,
        display_as: None,
        subscription: false,
    }
}

#[derive(Default)]
struct Completions {
    count: Cell<usize>,
    changed: Notify,
}

impl Completions {
    async fn wait_for(&self, expected: usize) {
        while self.count.get() < expected {
            self.changed.notified().await;
        }
    }
}

#[async_trait(?Send)]
impl ThreadObserver for CompletionsObserver {
    type SubscribeRequest = ();

    fn on_event(&self, _: &ThreadId<str>, event: &AgentEvent) {
        if matches!(event, AgentEvent::CompletionFinished { .. }) {
            self.0.count.set(self.0.count.get() + 1);
            self.0.changed.notify_one();
        }
    }

    fn on_subscribe(&self, _: &ThreadId<str>, _: (), _: ReplaySnapshot) {}
}

struct CompletionsObserver(Rc<Completions>);

async fn deliver(
    pending: impl IntoIterator<Item = Pending>,
    sender: &ChannelSender,
    latency: &Latencies,
) {
    tokio::time::sleep(fixture::HOLD).await;
    for delivery in pending {
        let dedup = format!("result-{}", delivery.tag);
        latency.deliver(delivery.tag);
        sender
            .send_to_input_queue(delivery.message, &dedup)
            .await
            .expect("deliver tool result to Infinity");
    }
}

async fn benchmark<C, S>(settings: &Settings, conversation: C, state: S)
where
    C: ConversationStore + 'static,
    S: StateStore + 'static,
{
    let replies = Arc::new(Replies::new());
    let latency = Arc::new(Latencies::default());
    settings.describe("infinity", &replies);
    settings.check_space();
    let entry = ModelEntry {
        model_id: "scripted".into(),
        display_name: "scripted".into(),
        context_window: 0,
        max_output_tokens: None,
        supports_image_input: false,
    };
    let script = Script {
        replies: replies.clone(),
        latency: latency.clone(),
    };
    let provider = Arc::new(SingleModelProvider::new(entry.clone(), script));
    let model = StaticModel::from_entry(provider, &entry);
    let (pending, mut results) = mpsc::unbounded_channel();
    let completions = Rc::new(Completions::default());
    let observer = completions.clone();
    let mut running = AgentSystemBuilder::new_local(conversation, state, model)
        .tool(Box::new(Lookup { pending, replies }))
        .start_with_observer(move |_| CompletionsObserver(observer.clone()));
    let sender = running.sender();
    let mut expected = 0;
    let start = Instant::now();
    if settings.phase == Phase::Resume {
        for pending in settings.read_pending().chunks(settings.wave) {
            deliver(pending.iter().map(Pending::from), &sender, &latency).await;
            expected += pending.len();
            completions.wait_for(expected).await;
        }
        tokio::time::sleep(fixture::SETTLE).await;
        settings.sample(settings.agents);
    } else {
        let mut parked = Vec::new();
        for batch in settings.batches() {
            for turn in 1..=settings.turns {
                for agent in batch.clone() {
                    let tag = fixture::tag(agent, turn);
                    sender
                        .send_to_input_queue(
                            input(format!("agent-{agent}").into(), UserContent::text(&tag)),
                            &tag,
                        )
                        .await
                        .expect("submit user prompt to Infinity");
                }
                let mut pending = Vec::with_capacity(batch.len());
                for _ in batch.clone() {
                    pending.push(
                        results
                            .recv()
                            .await
                            .expect("receive pending Infinity tool result"),
                    );
                }
                pending.sort_unstable_by(|a, b| a.tag.cmp(&b.tag));
                expected += batch.len();
                if settings.park(turn) {
                    parked.extend(pending.into_iter().map(PendingResult::from));
                } else {
                    deliver(pending, &sender, &latency).await;
                    expected += batch.len();
                }
                completions.wait_for(expected).await;
            }
            tokio::time::sleep(fixture::SETTLE).await;
            while running.try_next_lifecycle_event().is_ok() {}
            settings.sample(batch.end);
        }
        if settings.phase == Phase::Prepare {
            assert_eq!(
                completions.count.get(),
                2 * settings.expected() + parked.len()
            );
            settings.exit_with_pending(&parked, &latency, start);
        }
    }
    assert_eq!(completions.count.get(), expected);
    latency.report(settings.expected());
    let elapsed = start.elapsed().as_secs_f64();
    running.shutdown().await;
    println!(
        "done completed={} elapsed_s={elapsed:.3} closed_state_kib={}",
        settings.agents * settings.turns,
        settings.state_kib()
    );
}

fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim asks libc to release unused allocator pages.
    unsafe {
        nix::libc::malloc_trim(0);
    }
}

async fn run() {
    let settings = Settings::read();
    let storage = std::env::var("BENCH_INFINITY_STORE").unwrap_or_else(|_| "json".into());
    println!("storage mode={storage}");
    match storage.as_str() {
        "memory" => {
            assert_eq!(settings.phase, Phase::Full, "restart needs JSON stores");
            benchmark(
                &settings,
                InMemoryConversationStore::new(),
                InMemoryStateStore::new(),
            )
            .await;
        }
        "json" => {
            let conversation = PersistentConversationStore::new_with_dir(
                settings.state.join("threads"),
                ModelRef {
                    provider_id: "scripted".into(),
                    model_id: "scripted".into(),
                },
                Arc::new(UuidIdSource),
            );
            let path = settings.state.join("sessions.json");
            let (updates, _receiver) = mpsc::unbounded_channel();
            let sessions = SessionStore::load(path.to_str().expect("UTF-8 session path"), updates);
            let state = PersistentStateStore::new(
                settings.state.join("threads"),
                conversation.clone(),
                Arc::new(Mutex::new(sessions)),
            );
            benchmark(&settings, conversation, state).await;
        }
        _ => panic!("BENCH_INFINITY_STORE must be json or memory"),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    tokio::task::LocalSet::new()
        .run_until(async {
            tokio::time::timeout(Duration::from_secs(1_200), run())
                .await
                .expect("benchmark workload stalled");
        })
        .await;
}
