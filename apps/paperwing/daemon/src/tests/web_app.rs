use std::io::{Cursor, Read};

use super::{
    continuation::{submit, until_event},
    *,
};

const TEST: &str = "tests::web_app::revises_a_live_app_and_preserves_published_builds";
const INDEX: &str =
    "<h1>Task tracker</h1><script type=\"module\" src=\"./assets/tasks.js\"></script>";
const SCRIPT: &str = "export const filter = 'Open';\n";
const FOLLOW_UP: &str = "Show completed tasks by default.";

struct AppProvider(PathBuf);

#[async_trait]
impl Provider for AppProvider {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let load = |name| ToolCall::new(name, "load_skill", json!({"name":name})).into();
        let call = |id, name, args| dispatch(id, name, args).into();
        let write = |id, path, content| {
            call(
                id,
                "artifacts.write_file",
                json!({"path":path, "content":content}),
            )
        };
        let path = "tracker/assets/tasks.js";
        let app = json!({"title":"Task tracker","directory":"tracker"});
        Ok(match request.messages.last().unwrap() {
            Message::Developer(_) => load("webapp"),
            Message::User(text) if text == FOLLOW_UP => {
                call("read", "artifacts.read_file", json!({"path":path}))
            }
            Message::Tool(tool) => match tool.call_id.as_str() {
                "webapp" => {
                    assert!(
                        tool.value["instructions"]
                            .as_str()
                            .unwrap()
                            .contains("artifacts.preview")
                    );
                    load("artifacts")
                }
                "artifacts" => write("write_index", "tracker/index.html", INDEX),
                "write_index" => write("write_script", path, SCRIPT),
                "write_script" => call("preview", "artifacts.preview", app),
                "preview" => {
                    assert_eq!(tool.value["kind"], "artifact_preview");
                    while !self.0.exists() {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    call("publish", "artifacts.publish", app)
                }
                "read" => edit_line("edit", path, &tool.value, "'Open'", "'Done'").into(),
                "edit" => {
                    assert_eq!(tool.value["kind"], "artifact_preview");
                    let mut app = app;
                    app["artifact_id"] = request
                        .messages
                        .iter()
                        .find_map(|message| match message {
                            Message::Tool(result) if result.call_id.as_str() == "publish" => {
                                Some(result.value["artifact_id"].clone())
                            }
                            _ => None,
                        })
                        .expect("the existing app artifact is in the transcript");
                    call("publish_revision", "artifacts.publish", app)
                }
                "publish" | "publish_revision" => ModelResponse::Final("The app is ready.".into()),
                id => panic!("unexpected tool {id}"),
            },
            message => panic!("unexpected app message {message:?}"),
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

fn entry(bytes: &[u8], name: &str) -> Result<String, DaemonError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let mut result = String::new();
    archive.by_name(name)?.read_to_string(&mut result)?;
    Ok(result)
}

#[tokio::test]
async fn revises_a_live_app_and_preserves_published_builds() -> Result<(), DaemonError> {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let root = path.parent().unwrap();
        let runtime = Runtime::build(Config::load(&path)?, BTreeMap::new(), |_| {
            Ok(Box::new(AppProvider(root.join("continue"))))
        })
        .await?;
        let listener = TcpListener::bind(runtime.bind).await?;
        std::fs::write(root.join("listen"), listener.local_addr()?.to_string())?;
        return server::serve(listener, runtime, CancellationToken::new()).await;
    }

    tokio::time::timeout(Duration::from_secs(35), async {
        let temp = tempfile::tempdir()?;
        let config = temp.path().join("config.json");
        std::fs::write(&config, json!({"state_directory":"state","bind":"127.0.0.1:0",
            "chat_titles":false,"defaults":{"model":"app-test","max_model_turns":12,"token_budget":100}}).to_string())?;
        let client = Client::builder().no_proxy().build()?;
        let chat = wakefold::ChatId::new_v4();
        let (daemon, addr) = launch(&config, TEST).await;
        let started = submit(&client, addr, &json!({"chat_id":chat,"run_key":"build","prompt":"Build a task tracker."})).await;
        let drafts = |addr| format!("http://{addr}/chats/{chat}/dashboards");
        let draft = loop {
            let list: Vec<Value> = client.get(drafts(addr)).send().await?.error_for_status()?.json().await?;
            if let Some(draft) = list.into_iter().next() {
                break draft;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(draft["web_app"], true);
        let bundle_url = |addr, draft: &Value| format!(
            "{}/{}/{}/bundle/{}", drafts(addr), draft["agent_id"],
            draft["dashboard_id"].as_str().unwrap(), draft["view_revision"].as_str().unwrap()
        );
        let bundle = client.get(bundle_url(addr, &draft)).send().await?.error_for_status()?.bytes().await?;
        assert_eq!(entry(&bundle, "index.html")?, INDEX);
        assert_eq!(entry(&bundle, "assets/tasks.js")?, SCRIPT);
        std::fs::write(temp.path().join("continue"), "")?;
        until_event(addr, started["run_id"].as_i64().unwrap(), "run_finished").await;
        drop(daemon);

        let (_daemon, addr) = launch(&config, TEST).await;
        let revised = submit(&client, addr, &json!({"chat_id":chat,"run_key":"revise","prompt":FOLLOW_UP})).await;
        assert_eq!(revised["agent_id"], started["agent_id"]);
        until_event(addr, revised["run_id"].as_i64().unwrap(), "run_finished").await;
        let later: Vec<Value> = client.get(drafts(addr)).send().await?.error_for_status()?.json().await?;
        assert_eq!(later[0]["dashboard_id"], draft["dashboard_id"]);
        assert_ne!(later[0]["view_revision"], draft["view_revision"]);
        assert_eq!(client.get(bundle_url(addr, &draft)).send().await?.status(), StatusCode::NOT_FOUND);
        let bundle = client.get(bundle_url(addr, &later[0])).send().await?.error_for_status()?.bytes().await?;
        assert_eq!(entry(&bundle, "assets/tasks.js")?, SCRIPT.replace("Open", "Done"));

        let versions: Vec<Value> = client.get(format!("http://{addr}/chats/{chat}/artifact-revisions"))
            .send().await?.error_for_status()?.json().await?;
        assert_eq!(versions.len(), 2);
        for version in versions {
            assert_eq!(version["filename"], crate::web_app::FILENAME);
            let revision = version["revision"].as_u64().unwrap();
            let response = client.get(format!("http://{addr}/artifacts/{}/revisions/{revision}?chat_id={chat}", version["artifact_id"]))
                .send().await?.error_for_status()?.bytes().await?;
            assert_eq!(entry(&response, "index.html")?, INDEX);
            let script = if revision == 1 { SCRIPT.to_owned() } else { SCRIPT.replace("Open", "Done") };
            assert_eq!(entry(&response, "assets/tasks.js")?, script);
        }
        Ok::<_, DaemonError>(())
    }).await?
}
