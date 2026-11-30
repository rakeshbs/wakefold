//! Check draft recovery and independent view and data revisions through the daemon API.

use super::{
    continuation::{submit, until_event},
    *,
};

const TEST: &str = "tests::dashboard::dashboard_builds_and_revises_input_across_restart";
const REFRESH: &str = "Refresh the input with the later snapshot.";

struct DashboardProvider(PathBuf);

fn view(panels: Value) -> Value {
    json!({"title":"Library visits","fields":{"branch":"text","visits":"number"},
        "filter":{"label":"Branch","field":"branch"},"panels":panels})
}

#[async_trait]
impl Provider for DashboardProvider {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let result = |id| {
            request
                .messages
                .iter()
                .find_map(|message| match message {
                    Message::Tool(tool) if tool.call_id.as_str() == id => Some(&tool.value),
                    _ => None,
                })
                .expect("the scripted dashboard tool result must be saved")
        };
        let load = |id, name| ToolCall::new(id, "load_skill", json!({"name":name})).into();
        let id = || result("layout")["dashboard_id"].clone();
        let view_path = "library/view.json";
        let input_path = "library/input.json";
        let call = |id, name, args| dispatch(id, name, args).into();
        let render = |call_id, dashboard_id, input_path: Option<&str>| {
            call(
                call_id,
                "dashboard.render",
                json!({
                    "view_path":view_path, "dashboard_id":dashboard_id, "input_path":input_path,
                }),
            )
        };
        Ok(match request.messages.last() {
            Some(Message::Developer(_)) => load("load_dashboard", "dashboard"),
            Some(Message::User(prompt)) if prompt == REFRESH => call(
                "read_input",
                "artifacts.read_file",
                json!({"path":input_path}),
            ),
            Some(Message::Tool(tool)) => match tool.call_id.as_str() {
                "load_dashboard" => load("load_artifacts", "artifacts"),
                "load_artifacts" => call(
                    "write_view",
                    "artifacts.write_file",
                    json!({
                        "path":view_path, "content":serde_json::to_string_pretty(&view(json!([]))).unwrap() + "\n",
                    }),
                ),
                "write_view" => render("layout", Value::Null, None),
                "layout" => {
                    while !self.0.exists() {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    let input =
                        json!({"schema_version":1,"rows":[{"branch":"Central","visits":25}]});
                    call(
                        "write_input",
                        "artifacts.write_file",
                        json!({
                            "path":input_path, "content":serde_json::to_string_pretty(&input).unwrap() + "\n",
                        }),
                    )
                }
                "write_input" => render("data", id(), Some(input_path)),
                "data" => call(
                    "read_view",
                    "artifacts.read_file",
                    json!({"path":view_path}),
                ),
                "read_view" => {
                    let panels = json!([
                        {"type":"metric","id":"total","label":"Total visits","aggregate":"sum","value":"visits"},
                        {"type":"bar","id":"branches","label":"Visits by branch","category":"branch","value":"visits"}
                    ]);
                    edit_line(
                        "edit_view",
                        view_path,
                        &tool.value,
                        "[]",
                        &panels.to_string(),
                    )
                    .into()
                }
                "edit_view" => render("charts", id(), None),
                "charts" => call(
                    "publish_view",
                    "artifacts.publish",
                    json!({
                        "title":"Library dashboard","path":tool.value["path"],"input_path":tool.value["input_path"],
                    }),
                ),
                "read_input" => edit_line("edit_input", input_path, &tool.value, "25", "42").into(),
                "edit_input" => render("input2", id(), Some(input_path)),
                "input2" => call(
                    "publish_input2",
                    "artifacts.publish",
                    json!({
                        "title":"Library dashboard","path":tool.value["path"],"input_path":tool.value["input_path"],
                        "artifact_id":result("publish_view")["artifact_id"]
                    }),
                ),
                "publish_view" | "publish_input2" => {
                    ModelResponse::Final("Dashboard and input ready.".into())
                }
                id => panic!("unexpected dashboard tool result {id}"),
            },
            message => panic!("unexpected dashboard message {message:?}"),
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

async fn json_at(client: &Client, url: String) -> Result<Value, DaemonError> {
    Ok(client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

#[tokio::test]
async fn dashboard_builds_and_revises_input_across_restart() -> Result<(), DaemonError> {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let root = path.parent().unwrap();
        let runtime = Runtime::build(Config::load(&path)?, BTreeMap::new(), |_| {
            Ok(Box::new(DashboardProvider(root.join("continue"))))
        })
        .await?;
        let listener = TcpListener::bind(runtime.bind).await?;
        std::fs::write(root.join("listen"), listener.local_addr()?.to_string())?;
        return server::serve(listener, runtime, CancellationToken::new()).await;
    }
    tokio::time::timeout(Duration::from_secs(35), async {
        let state = tempfile::tempdir()?;
        let config = state.path().join("config.json");
        std::fs::write(&config, json!({"state_directory":"state","bind":"127.0.0.1:0",
            "chat_titles":false,"defaults":{"model":"dashboard-test","max_model_turns":18,"token_budget":100}}).to_string())?;
        let chat = wakefold::ChatId::new_v4();
        let client = Client::builder().no_proxy().build()?;
        let (daemon, addr) = launch(&config, TEST).await;
        let started = submit(&client, addr, &json!({"chat_id":chat,"run_key":"build","prompt":"Build a library dashboard."})).await;
        let run_id = started["run_id"].as_i64().unwrap();
        let dashboards = |addr| format!("http://{addr}/chats/{chat}/dashboards");
        let draft = loop {
            let drafts = json_at(&client, dashboards(addr)).await?;
            if let Some(draft) = drafts.as_array().unwrap().first() { break draft.clone(); }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        let detail = |addr| format!("{}/{}/{}", dashboards(addr), draft["agent_id"], draft["dashboard_id"].as_str().unwrap());
        let original = json_at(&client, detail(addr)).await?;
        assert_eq!(original["view"]["panels"], json!([]));
        assert!(original["input"].is_null());

        drop(daemon);
        let (_daemon, addr) = launch(&config, TEST).await;
        assert_eq!(json_at(&client, detail(addr)).await?, original);
        std::fs::write(state.path().join("continue"), "")?;
        until_event(addr, run_id, "run_finished").await;
        let completed = json_at(&client, detail(addr)).await?;
        assert_eq!(completed["view"]["panels"].as_array().unwrap().len(), 2);
        assert_eq!(completed["input"]["rows"][0]["visits"], 25);

        let versions = format!("http://{addr}/chats/{chat}/artifact-revisions");
        let published = json_at(&client, versions.clone()).await?;
        let files = published.as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["filename"], "dashboard.wakefold.zip");
        let id = files[0]["artifact_id"].as_i64().unwrap();
        let download = |name: &str, rev| client.get(format!("http://{addr}/artifacts/{id}/revisions/{rev}/files/{name}?chat_id={chat}"));
        let html = download("dashboard.html", 1).send().await?.error_for_status()?.text().await?;
        assert!(html.contains("\"label\":\"Total visits\"") && !html.contains("\"visits\":25"));
        let input = download("input.json", 1).send().await?.error_for_status()?.json::<Value>().await?;
        assert_eq!(input, json!({"schema_version":1,"rows":[{"branch":"Central","visits":25}]}));
        assert_eq!(download("unknown.txt", 1).send().await?.status(), StatusCode::NOT_FOUND);
        let other_chat = wakefold::ChatId::new_v4();
        assert_eq!(client.get(format!("http://{addr}/artifacts/{id}/revisions/1/files/input.json?chat_id={other_chat}")).send().await?.status(), StatusCode::NOT_FOUND);

        let updated = submit(&client, addr, &json!({"chat_id":chat,"run_key":"refresh","prompt":REFRESH})).await;
        until_event(addr, updated["run_id"].as_i64().unwrap(), "run_finished").await;
        let updated_draft = json_at(&client, detail(addr)).await?;
        assert_eq!(updated_draft["view_revision"], completed["view_revision"]);
        assert_ne!(updated_draft["input_revision"], completed["input_revision"]);
        assert_eq!(updated_draft["input"]["rows"][0]["visits"], 42);
        let revisions = json_at(&client, versions).await?;
        assert_eq!(revisions.as_array().unwrap().len(), 2);
        assert_eq!(download("dashboard.html", 1).send().await?.error_for_status()?.text().await?, html);
        assert_eq!(download("input.json", 2).send().await?.error_for_status()?.json::<Value>().await?["rows"][0]["visits"], 42);
        assert_eq!(download("input.json", 1).send().await?.error_for_status()?.json::<Value>().await?, input);
        Ok::<_, DaemonError>(())
    }).await?
}
