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
    let mut store = WorkspaceStore::open(&runtime.state_directory)?;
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

    let app = crate::api::router(
        store,
        runtime.state_directory.join("workspaces"),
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
    for (id, recorded) in [("human", false), ("tool", true), ("tool", false)] {
        let reply = post(id)
            .bearer_auth("test-token")
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(reply.json::<Value>().await?, json!({"recorded":recorded}));
    }
    let mut reopened = WorkspaceStore::open(&runtime.state_directory)?;
    let events = reopened
        .open_journal(ChatId::from_u128(1), "run")?
        .load_after(2)?;
    assert_eq!(events.len(), 1);
    assert!(
        matches!(&events[0].event, RunEvent::Woken { wait_id, payload }
        if wait_id == "tool" && *payload == json!({"value": 42}))
    );
    server.abort();
    Ok(())
}
