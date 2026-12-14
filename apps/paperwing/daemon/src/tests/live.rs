//! Exercise the chat tools, approval and Home endpoints against a real offline sandbox.
use super::{
    continuation::{submit, until_event},
    *,
};

const SCRIPT: &str = r#"import json, sys, os
assert not os.listdir(".")
data = json.load(sys.stdin)["structuredContent"]
print(json.dumps({"total": data["price_cents"] * 2}))
"#;

struct Author;

#[async_trait]
impl Provider for Author {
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
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let call = |id, name, args| dispatch(id, name, args).into();
        let load = |id, name| ToolCall::new(id, "load_skill", json!({"name":name})).into();
        Ok(match request.messages.last().unwrap() {
            Message::Developer(_) => load("guide", "dashboard"),
            Message::Tool(t) => match t.call_id.as_str() {
                "guide" => {
                    assert!(
                        t.value["instructions"]
                            .as_str()
                            .unwrap()
                            .contains("dashboard.create")
                    );
                    load("files", "artifacts")
                }
                "files" => call(
                    "view",
                    "artifacts.write_file",
                    json!({"path":"dashboard.html","content":"<script>fetch('./input.json')</script>"}),
                ),
                "view" => call(
                    "script",
                    "artifacts.write_file",
                    json!({"path":"refresh.py","content":SCRIPT}),
                ),
                "script" => call("reads", "dashboard.sources", json!({})),
                "reads" => {
                    assert_eq!(t.value["sources"].as_array().unwrap().len(), 1);
                    call(
                        "create",
                        "dashboard.create",
                        json!({"title":"Price","source":t.value["sources"][0]["source"],"input":{"sku":"WF-318"},"html_path":"dashboard.html","script_path":"refresh.py"}),
                    )
                }
                "create" => ModelResponse::Final(t.value.to_string()),
                _ => panic!("{t:?}"),
            },
            msg => panic!("{msg:?}"),
        })
    }
}

async fn get(client: &Client, url: &str) -> Value {
    client
        .get(url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires the Paperwing sandbox image or Linux Bubblewrap"]
async fn create_refresh_and_recover() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let price = dir.path().join("price.json");
    std::fs::write(
        dir.path().join("catalog_mcp.py"),
        include_str!("../../tests/fixtures/catalog_mcp.py"),
    )
    .unwrap();
    let backend = if cfg!(target_os = "macos") {
        json!({"kind":"apple_container","image":std::env::var("WAKEFOLD_SANDBOX_TEST_IMAGE").unwrap_or_else(|_|"wakefold-sandbox".into()),"executable":std::env::var("WAKEFOLD_SANDBOX_TEST_CONTAINER").unwrap_or_else(|_|"container".into())})
    } else {
        json!({"kind":"bubblewrap"})
    };
    let mut settings = json!({"bind":"127.0.0.1:0","state_directory":"state","chat_titles":false,"openconnector":null,
        "sandbox":{"backend":backend,"memory_mib":256},
        "mcp_servers":{"inventory":{"command":"python3","args":["catalog_mcp.py"]}},
        "skills":{"catalog":{"description":"Inventory","tools":[
            {"kind":"mcp","server":"inventory","tool":"lookup.price","name":"lookup_price"},
            {"kind":"mcp","server":"inventory","tool":"private_notes","name":"notes"}]}},
        "defaults":{"model":"test","max_model_turns":10,"token_budget":100}});
    let client = Client::builder().no_proxy().build().unwrap();
    let chat = wakefold::ChatId::new_v4();
    for restart in [false, true] {
        if restart {
            settings["defaults"]["tool_grants"] =
                json!({"catalog.lookup_price":"require_approval"});
        }
        std::fs::write(&config, settings.to_string()).unwrap();
        let runtime = Runtime::build(Config::load(&config).unwrap(), BTreeMap::new(), |_| {
            Ok(Box::new(Author))
        })
        .await
        .unwrap();
        let listener = TcpListener::bind(runtime.bind).await.unwrap();
        let address = listener.local_addr().unwrap();
        let root = format!("http://{address}/live-dashboards");
        let stop = CancellationToken::new();
        let exercise = async {
            if !restart {
                let run = submit(&client,address,&json!({"chat_id":chat,"run_key":"create","prompt":"Create a live price dashboard"})).await;
                let approval = next_approval(&client, address, "").await;
                assert_eq!(
                    approval["wait"]["on"]["ToolApproval"]["tool_name"],
                    "dashboard.create"
                );
                assert_eq!(get(&client, &root).await, json!([]));
                let wait = approval["wait"]["id"].as_str().unwrap();
                client
                    .post(format!("http://{address}/approvals/{wait}"))
                    .json(&json!({"approved":true}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                let event =
                    until_event(address, run["run_id"].as_i64().unwrap(), "run_finished").await;
                let result: Value =
                    serde_json::from_str(event["event"]["data"].as_str().unwrap()).unwrap();
                assert_eq!(result["revision"], 1, "{result}");
            }
            let board = &get(&client, &root).await[0];
            assert_eq!(board["chat"], chat.to_string());
            let url = format!("{root}/{}", board["id"].as_str().unwrap());
            let refresh = format!("{url}/refresh");
            if restart {
                assert_eq!(
                    client.post(&refresh).send().await.unwrap().status(),
                    StatusCode::FORBIDDEN
                );
            } else {
                std::fs::write(&price, "425").unwrap();
                client
                    .post(&refresh)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                std::fs::write(&price, r#""bad""#).unwrap();
                assert_eq!(
                    client.post(&refresh).send().await.unwrap().status(),
                    StatusCode::UNPROCESSABLE_ENTITY
                );
            }
            let latest = get(&client, &url).await;
            assert_eq!(latest["input"], r#"{"total":850}"#);
            assert_eq!(latest["revision"], 2);
            assert_eq!(
                get(&client, &format!("{url}?revision=1")).await["input"],
                r#"{"total":700}"#
            );
            assert!(get(&client, &root).await[0]["error"].is_string());
            stop.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(90), async {
            tokio::join!(server::serve(listener, runtime, stop.clone()), exercise)
        })
        .await
        .unwrap();
        result.unwrap();
    }
}
