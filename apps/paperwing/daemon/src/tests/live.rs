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
                "create" => {
                    assert!(t.value["schedule"].is_null());
                    call(
                        "timer",
                        "dashboard.schedule",
                        json!({
                            "id":t.value["id"],"title":"Price",
                            "change":{"action":"set","timing":{"kind":"interval","minutes":5}}
                        }),
                    )
                }
                "timer" => call(
                    "alert",
                    "dashboard.alert",
                    json!({
                        "id":t.value["id"],"title":"Price",
                        "change":{"action":"add","rule":{"field":"total","comparison":"above","threshold":800}}
                    }),
                ),
                "alert" => ModelResponse::Final(t.value.to_string()),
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
        "defaults":{"model":"test","max_model_turns":14,"token_budget":100}});
    let client = Client::builder().no_proxy().build().unwrap();
    let chat = wakefold::ChatId::new_v4();
    let mut manifest = PathBuf::new();
    for restart in 0..3 {
        // Exercise a future deadline and a missed batch after downtime
        // without sleeping for multiple refresh periods.
        if restart > 0 {
            let mut saved: Value =
                serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
            let offset = if restart == 1 { 3 } else { -615 };
            saved["dashboard"]["schedule"]["next"] =
                json!(wakefold_chat_ui::schedules::now() + offset);
            std::fs::write(&manifest, saved.to_string()).unwrap();
            std::fs::write(&price, "500").unwrap();
        }
        if restart == 2 {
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
        let inbox = format!("http://{address}/dashboard-alerts");
        let stop = CancellationToken::new();
        let exercise = async {
            if restart == 0 {
                let run = submit(&client,address,&json!({"chat_id":chat,"run_key":"create","prompt":"Create a live price dashboard and schedule it every five minutes"})).await;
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
                let timer = next_approval(&client, address, wait).await;
                assert_eq!(
                    timer["wait"]["on"]["ToolApproval"]["tool_name"],
                    "dashboard.schedule"
                );
                assert!(get(&client, &root).await[0]["schedule"].is_null());
                let timer_id = timer["wait"]["id"].as_str().unwrap();
                client
                    .post(format!("http://{address}/approvals/{timer_id}"))
                    .json(&json!({"approved":true}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                let alert = next_approval(&client, address, timer_id).await;
                assert_eq!(
                    alert["wait"]["on"]["ToolApproval"]["tool_name"],
                    "dashboard.alert"
                );
                assert_eq!(get(&client, &root).await[0]["rules"], json!([]));
                let token = alert["wait"]["id"].as_str().unwrap();
                client
                    .post(format!("http://{address}/approvals/{token}"))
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
                assert_eq!(result["schedule"]["timing"]["minutes"], 5);
                assert_eq!(result["rules"][0]["field"], "total");
                assert_eq!(get(&client, &inbox).await, json!([]));
                let first = get(
                    &client,
                    &format!("{root}/{}", result["id"].as_str().unwrap()),
                )
                .await;
                assert_eq!(first["source_run"]["run"], run["run_id"]);
            }
            let board = &get(&client, &root).await[0];
            assert_eq!(board["chat"], chat.to_string());
            let url = format!("{root}/{}", board["id"].as_str().unwrap());
            let refresh = format!("{url}/refresh");
            let schedule = format!("{url}/schedule");
            let change = |action| client.post(&schedule).json(&json!({"action":action}));
            if restart > 0 {
                let current = loop {
                    let current = get(&client, &root).await;
                    if current[0]["schedule"]["last_attempt"].is_number()
                        && current[0]["schedule"]["next"].as_i64().unwrap()
                            > wakefold_chat_ui::schedules::now() + 60
                    {
                        break current;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                };
                assert!(current[0]["schedule"]["last_attempt"].is_number());
                assert_eq!(current[0]["error"].is_string(), restart == 2);
                assert_eq!(get(&client, &url).await["input"], r#"{"total":1000}"#);
                assert_eq!(current[0]["revision"], 3);
                let alerts = get(&client, &inbox).await;
                assert_eq!(alerts.as_array().unwrap().len(), 1);
                assert_eq!(alerts[0]["revision"], 2);
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("catalog-calls.jsonl"))
                        .unwrap()
                        .lines()
                        .count(),
                    4
                );
                if restart == 2 {
                    let key = alerts[0]["id"].as_str().unwrap();
                    client
                        .post(format!("{url}/alerts/{key}/dismiss"))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                    assert_eq!(get(&client, &inbox).await, json!([]));
                    client
                        .post(format!("{url}/alerts"))
                        .json(&json!({"action":"remove","rule":board["rules"][0]}))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                    assert_eq!(get(&client, &root).await[0]["rules"], json!([]));
                    change("remove")
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                    assert!(get(&client, &root).await[0]["schedule"].is_null());
                    assert_eq!(
                        client.post(&refresh).send().await.unwrap().status(),
                        StatusCode::FORBIDDEN
                    );
                }
                stop.cancel();
                return;
            } else {
                manifest = dir
                    .path()
                    .join("state/live-dashboards")
                    .join(board["id"].as_str().unwrap())
                    .join("dashboard.json");
                change("pause")
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                assert_eq!(get(&client, &root).await[0]["schedule"]["paused"], true);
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
                change("resume")
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                let resumed = get(&client, &root).await;
                assert_eq!(resumed[0]["schedule"], board["schedule"]);
            }
            let latest = get(&client, &url).await;
            assert_eq!(latest["summary"]["metrics"][0]["previous"], 700.0);
            assert_eq!(latest["summary"]["metrics"][0]["current"], 850.0);
            assert_eq!(get(&client, &inbox).await[0]["revision"], 2);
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
