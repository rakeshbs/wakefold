//! Exercise the UI skill, same-run wakeup, and journal replay through the HTTP API.
use super::{
    continuation::{submit, until_event},
    *,
};
const TEST: &str = "tests::chat_ui::choice_resumes_the_same_run_after_restart";

struct UiProvider(PathBuf);
#[async_trait]
impl Provider for UiProvider {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let show = |id, rows: Value| {
            let comparison = json!({
                "id": "forecast", "title": "Forecasts",
                "columns": ["Low", "Base", "High"], "rows": rows
            });
            dispatch(id, "ui.present", comparison).into()
        };
        let response = match request.messages.last() {
            Some(Message::Developer(_)) => {
                ToolCall::new("load", "load_skill", json!({"name": "ui"})).into()
            }
            Some(Message::Tool(tool)) => match tool.call_id.as_str() {
                "load" => show("first", json!([])),
                "first" => {
                    assert_eq!(tool.value["id"], "forecast");
                    while !self.0.exists() {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    show(
                        "next",
                        json!([{"criterion": "Growth", "values": ["1%", "3%", "5%"]}]),
                    )
                }
                "next" => {
                    let question = json!({
                        "question": "Which forecast?",
                        "options": [
                            {"id": "low", "label": "Conservative"},
                            {"id": "base", "label": "Base"},
                            {"id": "high", "label": "High"}
                        ]
                    });
                    dispatch("ask", "ui.ask", question).into()
                }
                "ask" => {
                    assert_eq!(
                        tool.value,
                        json!({"option_id": "low", "label": "Conservative"})
                    );
                    ModelResponse::Final("Using the conservative forecast.".into())
                }
                id => panic!("unexpected tool result {id}"),
            },
            _ => panic!("unexpected model turn"),
        };
        Ok(response)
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
async fn blocks(
    client: &Client,
    addr: SocketAddr,
    chat: wakefold::ChatId,
) -> Result<Value, DaemonError> {
    let runs: Value = client
        .get(format!("http://{addr}/chats/{chat}/runs"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(runs[0]["ui_blocks"].clone())
}

#[tokio::test]
async fn choice_resumes_the_same_run_after_restart() -> Result<(), DaemonError> {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let root = path.parent().unwrap();
        let runtime = Runtime::build(Config::load(&path)?, BTreeMap::new(), |_| {
            Ok(Box::new(UiProvider(root.join("more"))))
        })
        .await?;
        let listener = TcpListener::bind(runtime.bind).await?;
        std::fs::write(root.join("listen"), listener.local_addr()?.to_string())?;
        return server::serve(listener, runtime, CancellationToken::new()).await;
    }
    tokio::time::timeout(Duration::from_secs(40), exercise()).await?
}

async fn exercise() -> Result<(), DaemonError> {
    let state = tempfile::tempdir()?;
    let config = state.path().join("config.json");
    let settings = json!({
        "state_directory": "state", "bind": "127.0.0.1:0", "chat_titles": false,
        "defaults": {"model": "ui-test", "max_model_turns": 12, "token_budget": 100}
    });
    std::fs::write(&config, settings.to_string())?;
    let client = Client::builder().no_proxy().build()?;
    let chat = wakefold::ChatId::new_v4();
    let (daemon, addr) = launch(&config, TEST).await;
    let title = "📈".repeat(96);
    let prompt =
        json!({"chat_id": chat, "run_key": "forecast", "prompt": format!("{title} extra")});
    let started = submit(&client, addr, &prompt).await;
    let run = started["run_id"].as_i64().unwrap();
    loop {
        let cards = blocks(&client, addr, chat).await?;
        if let Some(card) = cards.get(0) {
            assert_eq!(card["comparison"]["rows"], json!([]));
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    std::fs::write(state.path().join("more"), "")?;
    until_event(addr, run, "wait_started").await;
    let before = blocks(&client, addr, chat).await?;
    assert_eq!(before.as_array().unwrap().len(), 2);
    assert_eq!(before[0]["comparison"]["rows"][0]["values"][1], "3%");
    let wait = before[1]["wait_id"].as_str().unwrap();
    let listing = chat_list(&client, addr).await;
    assert_eq!(
        listing,
        [json!({
            "chat_id": chat, "root_agent_id": started["agent_id"], "title": title,
            "latest_run_id": run, "latest_status": "message", "pending_action": "choice"
        })]
    );
    drop(daemon);
    let (daemon, addr) = launch(&config, TEST).await;
    assert_eq!(blocks(&client, addr, chat).await?, before);
    assert_eq!(chat_list(&client, addr).await, listing);
    for paused in [true, false] {
        client
            .post(format!("http://{addr}/chats/{chat}/runs/{run}/pause"))
            .json(&json!({"paused": paused}))
            .send()
            .await?
            .error_for_status()?;
        let listing = chat_list(&client, addr).await;
        if paused {
            assert_eq!(listing[0]["latest_status"], "paused");
            assert!(listing[0].get("pending_action").is_none());
        } else {
            assert_eq!(listing[0]["pending_action"], "choice");
        }
    }
    for (target, option, expected) in [
        (wakefold::ChatId::new_v4(), "low", StatusCode::NOT_FOUND),
        (chat, "unknown", StatusCode::BAD_REQUEST),
        (chat, "low", StatusCode::NO_CONTENT),
        (chat, "low", StatusCode::NO_CONTENT),
        (chat, "high", StatusCode::CONFLICT),
    ] {
        let url = format!("http://{addr}/chats/{target}/runs/{run}/choices/{wait}");
        let status = client
            .post(url)
            .json(&json!({"option_id": option}))
            .send()
            .await?
            .status();
        assert_eq!(status, expected);
    }
    let finished = until_event(addr, run, "run_finished").await;
    assert!(
        chat_list(&client, addr).await[0]
            .get("pending_action")
            .is_none()
    );
    assert_eq!(
        finished["event"]["data"],
        "Using the conservative forecast."
    );
    drop(daemon);
    let (_daemon, addr) = launch(&config, TEST).await;
    let restored = blocks(&client, addr, chat).await?;
    assert_eq!(restored[0], before[0]);
    assert_eq!(restored[1]["selected"], "low");
    Ok(())
}
