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
