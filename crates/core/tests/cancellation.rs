mod common;

use std::future::{Future, pending};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::json;
use wakefold::testing::{ScriptedProvider, ScriptedTurn};
use wakefold::{
    CancellationToken, JsonValue, Message, ModelRequest, ModelResponse, Provider, ProviderError,
    RunError, RunOptions, Skill, Tool, ToolContext, ToolError, ToolSpec,
    run_streaming_with_options, run_with_options,
};

#[test]
fn cancellation_before_the_first_model_call() {
    let provider = ScriptedProvider::new([]);
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let options = RunOptions::new(1).with_cancellation(cancellation);
    let result = block_on(run_with_options("Hello", &provider, &[], options));

    assert!(matches!(result, Err(RunError::Cancelled)), "{result:?}");
}

struct MarkDropped<'a>(&'a AtomicBool);

impl Drop for MarkDropped<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct StreamingProvider {
    dropped: AtomicBool,
}

#[async_trait]
impl Provider for StreamingProvider {
    async fn complete_response(
        &self,
        _request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        Err(ProviderError::new("expected a streaming request"))
    }

    async fn stream_response(
        &self,
        _request: ModelRequest<'_>,
        on_text: &mut (dyn for<'chunk> FnMut(&'chunk str) + Send),
    ) -> Result<ModelResponse, ProviderError> {
        let _drop_guard = MarkDropped(&self.dropped);
        on_text("first");
        on_text("late");
        pending().await
    }
}

#[tokio::test]
async fn pausing_drops_an_in_flight_model_request_and_reuses_its_checkpoint() {
    use wakefold::{ChatId, JournalError, RunEvent, WorkspaceStore};
    let directory = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(directory.path()).unwrap();
    let mut controls = WorkspaceStore::open(directory.path()).unwrap();
    let chat = ChatId::new_v4();
    let settings =
        serde_json::from_value(json!({"model":"test","max_model_turns":2,"token_budget":100}))
            .unwrap();
    let (_, id) = store
        .queue_chat_turn(chat, "turn", "Hello", &settings, None)
        .unwrap();
    let provider = StreamingProvider::default();
    let mut journal = store.open_journal(chat, "turn").unwrap();
    {
        let mut run = pin!(journal.run_until_blocked("Hello", &provider, &[], RunOptions::new(2)));
        fn assert_send(_: &impl Send) {}
        assert_send(&run);
        assert!(
            run.as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        controls.set_chat_turn_paused(chat, id, true).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), run)
            .await
            .unwrap();
        assert!(matches!(
            result,
            Err(RunError::Journal(JournalError::Paused))
        ));
        assert!(provider.dropped.load(Ordering::Relaxed));
    }
    let entries = journal.load_after(0).unwrap();
    let RunEvent::StartupContext {
        instructions,
        run_details,
    } = &entries[1].event
    else {
        panic!("missing saved conversation context");
    };
    let provider = ScriptedProvider::new([ScriptedTurn::new(
        vec![
            Message::Developer(instructions.clone()),
            Message::User("Hello".into()),
            Message::Developer(run_details.clone()),
        ],
        ModelResponse::Final("Resumed".into()),
    )]);
    controls.set_chat_turn_paused(chat, id, false).unwrap();
    let report = journal
        .run_or_resume("Hello", &provider, &[], RunOptions::new(2))
        .await
        .unwrap();
    assert_eq!(report.answer, "Resumed");
    assert_eq!(
        journal
            .load_after(0)
            .unwrap()
            .iter()
            .filter(|e| matches!(e.event, RunEvent::ModelCallRequested))
            .count(),
        1
    );
}

#[test]
fn paused_final_reply_survives_process_restart() {
    use wakefold::{ChatId, JournalError, RunEvent, WorkspaceStore};

    const ROOT: &str = "WAKEFOLD_PAUSED_FINAL_REPLY_STATE";
    let chat = ChatId::from_u128(1);
    let settings =
        serde_json::from_value(json!({"model":"test","max_model_turns":2,"token_budget":100}))
            .unwrap();
    if let Some(path) = std::env::var_os(ROOT) {
        let mut writer = WorkspaceStore::open(&path).unwrap();
        let mut controls = WorkspaceStore::open(&path).unwrap();
        let (_, id) = controls
            .queue_chat_turn(chat, "turn", "Hello", &settings, None)
            .unwrap();
        let mut journal = writer.open_journal(chat, "turn").unwrap();
        let entries = journal.load_after(0).unwrap();
        let RunEvent::StartupContext {
            instructions,
            run_details,
        } = &entries[1].event
        else {
            panic!("missing startup context");
        };
        let provider = ScriptedProvider::new([ScriptedTurn::new(
            vec![
                Message::Developer(instructions.clone()),
                Message::User("Hello".into()),
                Message::Developer(run_details.clone()),
            ],
            ModelResponse::Final("Saved answer".into()),
        )]);
        let result = block_on(journal.run_until_blocked_with_updates(
            "Hello",
            &provider,
            &[],
            RunOptions::new(2),
            |_, _| {
                assert!(controls.set_chat_turn_paused(chat, id, true).unwrap());
            },
        ));
        assert!(
            matches!(result, Err(RunError::Journal(JournalError::Paused))),
            "{result:?}"
        );
        // Exit with the paused writer still open.
        std::process::exit(73);
    }

    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "paused_final_reply_survives_process_restart"])
        .env(ROOT, dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let mut store = WorkspaceStore::open(dir.path()).unwrap();
    let (_, id) = store
        .queue_chat_turn(chat, "turn", "Hello", &settings, None)
        .unwrap();
    let no_more_calls = ScriptedProvider::new([]);
    {
        let mut journal = store.open_journal(chat, "turn").unwrap();
        let entries = journal.load_after(0).unwrap();
        assert!(
            matches!(&entries.last().unwrap().event, RunEvent::ModelCallCompleted(turn)
            if turn.response == ModelResponse::Final("Saved answer".into()))
        );
        let result =
            block_on(journal.run_or_resume("Hello", &no_more_calls, &[], RunOptions::new(2)));
        assert!(matches!(
            result,
            Err(RunError::Journal(JournalError::Paused))
        ));
    }
    assert!(store.set_chat_turn_paused(chat, id, false).unwrap());
    let mut journal = store.open_journal(chat, "turn").unwrap();
    let report =
        block_on(journal.run_or_resume("Hello", &no_more_calls, &[], RunOptions::new(2))).unwrap();
    assert_eq!(report.answer, "Saved answer");
    let entries = journal.load_after(0).unwrap();
    assert_eq!(
        entries
            .iter()
            .filter(|e| matches!(e.event, RunEvent::RunFinished(_)))
            .count(),
        1
    );
}

#[test]
fn cancellation_drops_the_model_stream_and_suppresses_late_text() {
    let provider = StreamingProvider::default();
    let cancellation = CancellationToken::new();
    let options = RunOptions::new(1).with_cancellation(cancellation.clone());
    let mut chunks = Vec::new();

    let result = {
        let mut run = pin!(run_streaming_with_options(
            "Hello",
            &provider,
            &[],
            options,
            |text| {
                chunks.push(text.to_owned());
                cancellation.cancel();
            },
        ));
        run.as_mut().poll(&mut Context::from_waker(Waker::noop()))
    };

    assert!(
        matches!(result, Poll::Ready(Err(RunError::Cancelled))),
        "{result:?}"
    );
    assert_eq!(chunks, ["first"]);
    assert!(provider.dropped.load(Ordering::Relaxed));
}

#[derive(Default)]
struct PendingTool {
    started: AtomicBool,
    saw_cancellation: AtomicBool,
    dropped: AtomicBool,
}

#[async_trait]
impl Tool for PendingTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("wait", "Wait for an event", json!({"type": "object"}))
    }

    async fn call(&self, _arguments: &JsonValue) -> Result<JsonValue, ToolError> {
        Err(ToolError::new("expected a tool context"))
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        _arguments: &JsonValue,
    ) -> Result<JsonValue, ToolError> {
        let _drop_guard = MarkDropped(&self.dropped);
        let cancellation = context
            .cancellation_token()
            .ok_or_else(|| ToolError::new("expected the caller's cancellation signal"))?;

        self.started.store(true, Ordering::Relaxed);
        cancellation.cancelled().await;
        self.saw_cancellation.store(true, Ordering::Relaxed);
        pending().await
    }
}

fn scripted_tool_call(prompt: &str, name: &str, spec: ToolSpec) -> ScriptedProvider {
    let (load, messages) = common::load_skill(&Message::User(prompt.to_owned()), "util", &[spec]);
    ScriptedProvider::new([
        load,
        ScriptedTurn::new(
            messages,
            ModelResponse::from(common::call_tool("call-1", name, json!({}))),
        ),
    ])
}

#[test]
fn in_flight_tool_can_observe_cancellation_before_it_is_dropped() {
    let prompt = "Wait for an event";
    let provider = scripted_tool_call(prompt, "util.wait", PendingTool::default().spec());
    let tool = PendingTool::default();
    let tools: [&dyn Tool; 1] = [&tool];
    let skills = [Skill::new("util", "Utility tools", &tools)];
    let cancellation = CancellationToken::new();
    let options = RunOptions::new(3).with_cancellation(cancellation.clone());
    let mut run = pin!(run_with_options(prompt, &provider, &skills, options));
    let mut context = Context::from_waker(Waker::noop());

    assert!(run.as_mut().poll(&mut context).is_pending());
    assert!(tool.started.load(Ordering::Relaxed));

    cancellation.cancel();
    let result = run.as_mut().poll(&mut context);
    assert!(
        matches!(result, Poll::Ready(Err(RunError::Cancelled))),
        "{result:?}"
    );
    assert!(tool.saw_cancellation.load(Ordering::Relaxed));
    assert!(tool.dropped.load(Ordering::Relaxed));
}

#[cfg(feature = "derive")]
#[test]
fn typed_tool_receives_the_run_cancellation_signal() {
    use schemars::JsonSchema;
    use serde::Deserialize;
    use wakefold::{ToolInput, typed_tool_with_context};

    #[derive(Deserialize, JsonSchema, ToolInput)]
    #[tool(name = "stop", description = "Stop the current run")]
    struct Stop {}

    let prompt = "Stop the current run";
    let cancellation = CancellationToken::new();
    let options = RunOptions::new(3).with_cancellation(cancellation.clone());
    let tool = typed_tool_with_context(|_input: Stop, context| async move {
        context
            .cancellation_token()
            .ok_or_else(|| ToolError::new("expected the caller's cancellation signal"))?
            .cancel();
        Ok(json!({}))
    });

    let provider = scripted_tool_call(prompt, "util.stop", tool.spec());
    let result = block_on(run_with_options(
        prompt,
        &provider,
        &[Skill::new("util", "Utility tools", &[&tool])],
        options,
    ));

    assert!(matches!(result, Err(RunError::Cancelled)), "{result:?}");
    assert!(cancellation.is_cancelled());
}
