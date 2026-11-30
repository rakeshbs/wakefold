//! Exercise file publication and the desktop PDF reader with a portable two-page fixture.
use super::*;

const TEST: &str = "tests::pdf::published_reports_survive_restart_and_targeted_edits";
const FIRST: &str = "Create a two-page library attendance report.";
const SECOND: &str = "On page two, move the proposed Saturday opening time to 9 am.";

struct ReportProvider;

fn outcome<'a>(messages: &'a [Message], id: &str) -> &'a Value {
    messages
        .iter()
        .find_map(|m| match m {
            Message::Tool(t) if t.call_id.as_str() == id => Some(&t.value),
            _ => None,
        })
        .unwrap()
}

#[async_trait]
impl Provider for ReportProvider {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let messages = request.messages;
        let load = |id, name| ToolCall::new(id, "load_skill", json!({"name":name})).into();
        let path = "report.pdf";
        let publish = |id, artifact_id| {
            dispatch(
                id,
                "artifacts.publish",
                json!({"title":"Library visits","path":path,"artifact_id":artifact_id}),
            )
            .into()
        };
        Ok(match messages.last().unwrap() {
            Message::Developer(_) => load("load_artifacts", "artifacts"),
            Message::User(prompt) if prompt.contains(SECOND) => {
                dispatch("read", "artifacts.read_file", json!({"path":path})).into()
            }
            Message::Tool(t) => match t.call_id.as_str() {
                "load_artifacts" => dispatch(
                    "write",
                    "artifacts.write_file",
                    json!({
                        "path":path, "content":include_str!("../../tests/fixtures/library.pdf"),
                    }),
                )
                .into(),
                "write" => publish("publish_first", Value::Null),
                // Equal-width text preserves the fixture's PDF stream lengths and offsets.
                "read" => edit_line("edit", path, &t.value, "10 am", "09 am").into(),
                "edit" => publish(
                    "publish_edit",
                    outcome(messages, "publish_first")["artifact_id"].clone(),
                ),
                "publish_first" | "publish_edit" => ModelResponse::Final("Report ready.".into()),
                id => panic!("unexpected tool result {id}"),
            },
            m => panic!("unexpected message {m:?}"),
        })
    }

    async fn stream_turn(
        &self,
        request: ModelRequest<'_>,
        _: &mut (dyn for<'c> FnMut(&'c str) + Send),
    ) -> Result<ModelTurn, ProviderError> {
        Ok(ModelTurn::new(
            self.complete_response(request).await?,
            Some(TokenUsage::new(2, 1)),
        ))
    }
}

async fn publish(
    client: &Client,
    addr: SocketAddr,
    chat: wakefold::ChatId,
    prompt: &str,
    key: &str,
) -> Result<(), DaemonError> {
    let run: Value = client
        .post(format!("http://{addr}/runs"))
        .json(&json!({"chat_id":chat,"run_key":key,"prompt":prompt}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = run["run_id"].as_i64().unwrap();
    let (mut events, _) = connect_async(format!("ws://{addr}/runs/{id}/events?after=0")).await?;
    loop {
        let event = next_event(&mut events).await;
        match event["event"]["kind"].as_str() {
            Some("run_finished") => return Ok(()),
            Some("run_failed") => return Err(format!("PDF run failed: {event}").into()),
            _ => {}
        }
    }
}

#[tokio::test]
async fn published_reports_survive_restart_and_targeted_edits() -> Result<(), DaemonError> {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let runtime = Runtime::build(Config::load(&path)?, BTreeMap::new(), |_| {
            Ok(Box::new(ReportProvider))
        })
        .await?;
        let listener = TcpListener::bind(runtime.bind).await?;
        std::fs::write(
            path.parent().unwrap().join("listen"),
            listener.local_addr()?.to_string(),
        )?;
        return server::serve(listener, runtime, CancellationToken::new()).await;
    }
    tokio::time::timeout(Duration::from_secs(75), async {
        let state = tempfile::tempdir()?;
        let config = state.path().join("config.json");
        std::fs::write(&config, json!({"state_directory":"state","bind":"127.0.0.1:0","chat_titles":false,"defaults":{"model":"report-test","max_model_turns":8,"token_budget":100}}).to_string())?;
        let chat = wakefold::ChatId::new_v4();
        let client = Client::builder().no_proxy().build()?;
        let (first, addr) = launch(&config, TEST).await;
        publish(&client, addr, chat, FIRST, "first").await?;
        let url = |addr, rev| format!("http://{addr}/artifacts/1/revisions/{rev}?chat_id={chat}");
        let original = client.get(url(addr,1)).send().await?.error_for_status()?.bytes().await?;
        assert!(original.starts_with(b"%PDF-"));
        drop(first);
        let (_second, addr) = launch(&config, TEST).await;
        publish(&client, addr, chat, SECOND, "second").await?;
        assert_eq!(original,client.get(url(addr,1)).send().await?.error_for_status()?.bytes().await?);
        let edited = client.get(url(addr,2)).send().await?.error_for_status()?.bytes().await?;
        assert!(edited.starts_with(b"%PDF-") && edited != original);
        Ok::<_,DaemonError>(())
    }).await?
}
