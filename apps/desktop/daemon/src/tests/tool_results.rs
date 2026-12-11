use super::*;
use wakefold::{ChatId, RunEvent, WorkspaceStore};

#[tokio::test]
async fn http_result_is_durable_and_specific_to_webhook_waits() -> Result<(), DaemonError> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("wakefold.json");
    std::fs::write(
        &config,
        json!({
            "state_directory": "state", "defaults": {"model": "scripted-workflow-provider",
            "max_model_turns": 4, "token_budget": 40}
        })
        .to_string(),
    )?;
    let runtime = Runtime::build(Config::load(&config)?, BTreeMap::new(), |_| {
        Ok(Box::new(WorkflowProvider))
    })
    .await?;
    runtime
        .writer
        .submit(|store| {
            for (chat, id, kind) in [(1, "tool", "Webhook"), (2, "human", "Approval")] {
                let wait = serde_json::from_value(json!({"id":id, "on":kind}))?;
                store.open_journal(ChatId::from_u128(chat), "run")?.append(
                    0,
                    &[
                        RunEvent::RunStarted("wait".into()),
                        RunEvent::WaitStarted(wait),
                    ],
                )?;
            }

            Ok::<_, DaemonError>(())
        })
        .await?;
    let app = crate::api::router(
        &runtime,
        CancellationToken::new(),
        Some("test-token".into()),
        Default::default(),
    )?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = Client::builder().no_proxy().build()?;
    let post = |id| {
        client
            .post(format!("http://{addr}/waits/{id}/result"))
            .json(&json!({"value": 42}))
    };
    assert_eq!(
        post("tool").send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    // Keep the writer occupied without locking SQLite. A separate database
    // connection could incorrectly acknowledge the tool while this job waits.
    let (release, gate) = std::sync::mpsc::channel();
    let (entered, started) = tokio::sync::oneshot::channel();
    let blocked = runtime.writer.submit(move |_| {
        entered.send(()).unwrap();
        gate.recv()?;
        Ok::<_, DaemonError>(())
    });
    let requests = async {
        started.await?;
        let result = post("tool").bearer_auth("test-token").send();
        tokio::pin!(result);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut result)
                .await
                .is_err()
        );
        let chats = client
            .get(format!("http://{addr}/chats"))
            .bearer_auth("test-token")
            .send();
        tokio::time::timeout(Duration::from_secs(3), chats)
            .await??
            .error_for_status()?;
        release.send(())?;
        let reply = result.await?.error_for_status()?;
        assert_eq!(reply.json::<Value>().await?, json!({"recorded":true}));
        Ok::<_, DaemonError>(())
    };
    tokio::try_join!(blocked, requests)?;
    for (id, recorded) in [("human", false), ("tool", false)] {
        let reply = post(id)
            .bearer_auth("test-token")
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(reply.json::<Value>().await?, json!({"recorded":recorded}));
    }
    server.abort();
    runtime.writer.shutdown().await?;
    let mut reopened = WorkspaceStore::open(&runtime.state_directory)?;
    let events = reopened
        .open_journal(ChatId::from_u128(1), "run")?
        .load_after(2)?;
    assert_eq!(events.len(), 1);
    assert!(
        matches!(&events[0].event, RunEvent::Woken { wait_id, payload }
        if wait_id == "tool" && *payload == json!({"value": 42}))
    );
    Ok(())
}

struct Webhook;

#[async_trait]
impl Tool for Webhook {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "receive",
            "Wait for a tool result",
            json!({"type":"object"}),
        )
    }

    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        unreachable!("a durable run uses call_with_output")
    }

    async fn call_with_output(
        &self,
        _: wakefold::ToolContext,
        _: &Value,
    ) -> Result<wakefold::ToolOutput, ToolError> {
        Ok(wakefold::ToolOutput::Wait(wakefold::WaitOn::Webhook))
    }
}

struct WaitProvider;

#[async_trait]
impl Provider for WaitProvider {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        Ok(match request.messages.last().unwrap() {
            Message::Developer(_) => {
                ToolCall::new("load", "load_skill", json!({"name":"fixture"})).into()
            }
            Message::Tool(result) if result.call_id.as_str() == "load" => {
                dispatch("hook", "fixture.receive", json!({})).into()
            }
            Message::Tool(result) if result.call_id.as_str() == "hook" => {
                assert_eq!(result.value, json!("saved"));
                dispatch("timer", "fixture.wait", json!({"seconds":0})).into()
            }
            Message::Tool(result) if result.call_id.as_str() == "timer" => {
                assert!(result.value["wake_at_unix_ms"].is_number());
                ModelResponse::Final("done".into())
            }
            other => panic!("unexpected model request {other:?}"),
        })
    }

    async fn stream_turn(
        &self,
        request: ModelRequest<'_>,
        _: &mut (dyn for<'chunk> FnMut(&'chunk str) + Send),
    ) -> Result<ModelTurn, ProviderError> {
        Ok(ModelTurn::new(
            self.complete_response(request).await?,
            Some(TokenUsage::new(2, 1)),
        ))
    }
}

#[tokio::test]
async fn concurrent_http_results_survive_crash_and_resume_once() -> Result<(), DaemonError> {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let skills = BTreeMap::from([(
            "fixture".into(),
            RegisteredSkill {
                description: "Wait for external results and timers".into(),
                tools: vec![Box::new(Webhook), Box::new(wakefold::TimerWait)],
            },
        )]);
        let runtime =
            Runtime::build(Config::load(&path)?, skills, |_| Ok(Box::new(WaitProvider))).await?;
        let listener = TcpListener::bind(runtime.bind).await?;
        std::fs::write(
            path.parent().unwrap().join("listen"),
            listener.local_addr()?.to_string(),
        )?;
        return server::serve(listener, runtime, CancellationToken::new()).await;
    }
    tokio::time::timeout(Duration::from_secs(40), exercise_recovery()).await?
}

async fn exercise_recovery() -> Result<(), DaemonError> {
    use super::continuation::{submit, until_event};
    use futures_util::future::join_all;

    const TEST: &str = "tests::tool_results::concurrent_http_results_survive_crash_and_resume_once";
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("daemon.json");
    std::fs::write(
        &config,
        json!({
            "state_directory":"state","bind":"127.0.0.1:0","chat_titles":false,"max_concurrent":4,
            "defaults":{"model":"fixture","max_model_turns":5,"token_budget":100}
        })
        .to_string(),
    )?;
    let client = Client::builder().no_proxy().build()?;
    let (daemon, addr) = launch(&config, TEST).await;
    let mut runs = Vec::new();
    for _ in 0..16 {
        let chat = ChatId::new_v4();
        let run = submit(
            &client,
            addr,
            &json!({"chat_id":chat,"run_key":"turn","prompt":"wait"}),
        )
        .await;
        runs.push((
            chat,
            run["run_id"].as_i64().unwrap(),
            run["agent_id"].as_i64().unwrap(),
        ));
    }
    let waits = join_all(
        runs.iter()
            .map(|&(_, run, _)| until_event(addr, run, "wait_started")),
    )
    .await;
    let (chat, paused_run, _) = runs[0];
    let pause = |address, paused| {
        client
            .post(format!(
                "http://{address}/chats/{chat}/runs/{paused_run}/pause"
            ))
            .json(&json!({"paused":paused}))
            .send()
    };
    pause(addr, true).await?.error_for_status()?;

    // Overlap webhook deliveries, model commits and zero-delay timers. Keep one
    // run paused so it can only consume its acknowledged result after restart.
    let deliver = |address, payload: &'static str| {
        join_all(waits.iter().map(|frame| {
            let id = frame["event"]["data"]["id"].as_str().unwrap();
            let post = client
                .post(format!("http://{address}/waits/{id}/result"))
                .json(&payload);
            async move { post.send().await?.error_for_status()?.json::<Value>().await }
        }))
    };
    for response in deliver(addr, "saved").await {
        assert_eq!(response?, json!({"recorded":true}));
    }
    drop(daemon); // Kill the process immediately after the acknowledgements.

    let (_daemon, addr) = launch(&config, TEST).await;
    for response in deliver(addr, "retry").await {
        assert_eq!(response?, json!({"recorded":false}));
    }
    pause(addr, false).await?.error_for_status()?;
    let state = dir.path().join("state");
    for (_, run, agent) in runs {
        let finished = until_event(addr, run, "run_finished").await;
        assert_eq!(finished["event"]["data"], "done");
        let history = saved_replay(&state, agent);
        let count = |kind| {
            history
                .iter()
                .filter(|entry| entry["event"]["kind"] == kind)
                .count()
        };
        assert_eq!(count("woken"), 2, "one webhook and one timer");
        assert_eq!(count("run_finished"), 1);
    }
    Ok(())
}
