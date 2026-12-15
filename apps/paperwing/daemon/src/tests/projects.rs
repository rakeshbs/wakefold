use super::continuation::{submit, until_event};
use super::*;
use wakefold::ChatId;
use wakefold_chat_ui::schedules::{local_time, now};

struct Memory;

#[async_trait]
impl Provider for Memory {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let context = request.request_context.unwrap();
        let known = context.contains("after closure");
        let Message::User(prompt) = &request.messages[1] else {
            panic!("missing prompt")
        };
        if prompt == "Import shared" {
            return Ok(match request.messages.last().unwrap() {
                Message::Developer(_) => dispatch("list", "project.files", json!({})).into(),
                Message::Tool(t) if t.call_id.as_str() == "list" => {
                    let files = &t.value["files"];
                    assert_eq!(files[0]["folder"], "Sales/2026");
                    assert_eq!(files[0]["versions"], 2);
                    dispatch(
                        "open",
                        "project.files",
                        json!({"version":files[0]["latest"]["id"]}),
                    )
                    .into()
                }
                Message::Tool(t) => {
                    assert_eq!(t.value["size_bytes"], 5, "{:?}", t.value);
                    assert!(
                        t.value["path"]
                            .as_str()
                            .unwrap()
                            .starts_with("project-files/")
                    );
                    ModelResponse::Final("Imported".into())
                }
                _ => panic!("unexpected import step"),
            });
        }
        if prompt.starts_with("Publish") {
            let response = match request.messages.last().unwrap() {
                Message::Developer(_) => {
                    ToolCall::new("load", "load_skill", json!({"name":"artifacts"})).into()
                }
                Message::Tool(result) if result.call_id.as_str() == "load" => dispatch(
                    "write",
                    "artifacts.write_file",
                    json!({"path":"report.csv","content":"tickets\n4\n"}),
                )
                .into(),
                Message::Tool(result) if result.call_id.as_str() == "write" => dispatch(
                    "publish",
                    "artifacts.publish",
                    json!({"title":"Weekly count","path":result.value["publish_path"]}),
                )
                .into(),
                Message::Tool(result) => {
                    assert_eq!(result.value["revision"], 1);
                    ModelResponse::Final("Published".into())
                }
                _ => panic!("unexpected publication step"),
            };
            return Ok(response);
        }
        if prompt == "remember" && !matches!(request.messages.last(), Some(Message::Tool(_))) {
            return Ok(dispatch(
                "save",
                "project.update",
                json!({"action":"save","revision":1,"key":"reopened","value":"after closure"}),
            )
            .into());
        }
        let tools = request
            .tools
            .iter()
            .find(|t| t.name == "load_skill")
            .unwrap();
        let lookup = tools.description.contains("orders:");
        if prompt.starts_with("Write a private report") {
            assert!(known && context.contains("Use active voice") && !lookup);
            assert!(
                !request
                    .tools
                    .iter()
                    .any(|t| t.description.contains("project.update"))
            );
        }
        Ok(ModelResponse::Final(format!("{known} {lookup}")))
    }

    async fn stream_turn(
        &self,
        request: ModelRequest<'_>,
        _: &mut (dyn for<'a> FnMut(&'a str) + Send),
    ) -> Result<ModelTurn, ProviderError> {
        Ok(ModelTurn::new(
            self.complete_response(request).await?,
            Some(TokenUsage::new(3, 1)),
        ))
    }
}

#[tokio::test]
async fn project_context_is_scoped_and_follows_scheduled_work() {
    tokio::time::timeout(Duration::from_secs(30), exercise())
        .await
        .unwrap();
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("daemon.json");
    std::fs::write(
        &config,
        json!({"state_directory":"state","bind":"127.0.0.1:0","chat_titles":false,
            "openconnector":null,"defaults":{"model":"test","max_model_turns":8,"token_budget":100}
        })
        .to_string(),
    )
    .unwrap();
    let client = Client::builder().no_proxy().build().unwrap();
    let id = ChatId::new_v4();
    let other = ChatId::new_v4();
    let tool = json!({"kind":"tool","name":"orders.lookup"});
    let project = json!({"id":id,"name":"Tickets","revision":0,"instructions":"Use active voice","facts":{},"sources":[tool]});
    let second =
        json!({"id":other,"name":"Private","revision":0,"instructions":"","facts":{},"sources":[]});
    for restart in [false, true] {
        let skills = BTreeMap::from([(
            "orders".to_string(),
            RegisteredSkill {
                description: "Read orders".into(),
                tools: vec![Box::new(OrderTool {
                    state: dir.path().into(),
                    name: "lookup",
                    answer: "350",
                })],
            },
        )]);
        let runtime = Runtime::build(Config::load(&config).unwrap(), skills, |_| {
            Ok(Box::new(Memory))
        })
        .await
        .unwrap();
        let stop = CancellationToken::new();
        let listener = TcpListener::bind(runtime.bind).await.unwrap();
        let address = listener.local_addr().unwrap();
        let daemon = server::serve(listener, runtime, stop.clone());
        let test = async {
            let base = format!("http://{address}");
            let projects = format!("{base}/projects");
            let schedules = format!("{base}/schedules");
            let post =
                async |url: &str, value: &Value| client.post(url).json(value).send().await.unwrap();
            let get = async |url: &str| {
                client
                    .get(url)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            };
            let turn = async |owner: ChatId, prompt: &str| {
                let chat = post(&format!("{projects}/{owner}/chats"), &json!({}))
                    .await
                    .error_for_status()
                    .unwrap()
                    .json::<ChatId>()
                    .await
                    .unwrap();
                let request = json!({"chat_id":chat,"prompt":prompt,"run_key":"first"});
                submit(&client, address, &request).await["run_id"]
                    .as_i64()
                    .unwrap()
            };
            let answer = async |run| {
                until_event(address, run, "run_finished").await["event"]["data"].clone()
            };
            if !restart {
                for item in [&project, &second] {
                    post(&projects, item).await.error_for_status().unwrap();
                }
                let list = client.get(&projects).send().await.unwrap();
                let tag = list.headers()[reqwest::header::ETAG].clone();
                assert_eq!(
                    list.json::<Vec<Value>>().await.unwrap()[1]["id"],
                    json!(other)
                );
                let refresh = async || {
                    client
                        .get(&projects)
                        .header(reqwest::header::IF_NONE_MATCH, &tag)
                        .send()
                        .await
                        .unwrap()
                };
                assert_eq!(refresh().await.status(), StatusCode::NOT_MODIFIED);
                let run = turn(id, "remember").await;
                let wait = next_approval(&client, address, "").await;
                assert_eq!(
                    wait["wait"]["on"]["ToolApproval"]["tool_name"],
                    "project.update"
                );
                let updated = refresh().await.json::<Vec<Value>>().await.unwrap();
                assert_eq!(updated[1]["id"], json!(id));
                assert_eq!(updated[1]["facts"], json!({}));
                let key = wait["wait"]["id"].as_str().unwrap();
                post(
                    &format!("{base}/approvals/{key}"),
                    &json!({"approved":true}),
                )
                .await
                .error_for_status()
                .unwrap();
                assert_eq!(answer(run).await, "true true");
                assert_eq!(
                    post(&projects, &project).await.status(),
                    StatusCode::CONFLICT
                );
            } else {
                assert_eq!(get(&projects).await[1]["id"], json!(id));
                assert_eq!(answer(turn(id, "check").await).await, "true true");
                assert_eq!(answer(turn(other, "check").await).await, "false false");
                let schedule = ChatId::new_v4();
                let mut spec = json!({"project":other,"id":schedule,"title":"Tickets","prompt":"Summarize.",
                    "calendar":{"cadence":"weekly","start":local_time(now()+3600,"UTC"),"zone":"UTC"},"source":tool});
                assert_eq!(
                    post(&schedules, &spec).await.status(),
                    StatusCode::FORBIDDEN
                );
                spec["source"] = json!({"kind":"prompt"});
                spec["project"] = json!(id);
                post(&schedules, &spec).await.error_for_status().unwrap();
                post(
                    &format!("{schedules}/{schedule}"),
                    &json!({"action":"run","request":ChatId::new_v4()}),
                )
                .await
                .error_for_status()
                .unwrap();
                loop {
                    let history = get(&schedules).await[0]["history"].clone();
                    if let Some(run) = history[0]["run_id"].as_i64() {
                        assert_eq!(answer(run).await, "true false");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                let records = get(&projects).await;
                let mut saved = records
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["id"] == json!(id))
                    .unwrap()
                    .clone();
                saved["facts"] = json!({});
                saved["sources"] = json!([]);
                saved["chats"] = json!([]);
                let updated = post(&projects, &saved)
                    .await
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                assert_eq!(updated["chats"].as_array().unwrap().len(), 3);
                assert_eq!(answer(turn(id, "check").await).await, "false false");
                check_files(&client, address, id, other).await;
                let mut replace = None::<Value>;
                for bytes in [b"old".as_slice(), b"new\0!".as_slice()] {
                    let key = ChatId::new_v4();
                    let path = format!("{projects}/{id}/uploads/{key}");
                    let manifest = json!([{"name":"sales.bin","size_bytes":bytes.len(),"sha256":crate::files::version(bytes)}]);
                    post(&path, &manifest).await.error_for_status().unwrap();
                    client
                        .put(format!("{path}/0?offset=0"))
                        .body(bytes.to_vec())
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                    let library = format!("{projects}/{id}/library");
                    assert_eq!(
                        post(&library, &json!({"key":key,"folder":"../Sales"}))
                            .await
                            .status(),
                        StatusCode::BAD_REQUEST
                    );
                    let version = post(
                        &library,
                        &json!({"key":key,"folder":"Sales/2026","replace":replace}),
                    )
                    .await
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                    let v = version["id"].as_str().unwrap();
                    assert_eq!(
                        client
                            .get(format!("{projects}/{other}/library/{v}"))
                            .send()
                            .await
                            .unwrap()
                            .status(),
                        StatusCode::NOT_FOUND
                    );
                    assert_eq!(
                        client
                            .get(format!("{library}/{v}"))
                            .send()
                            .await
                            .unwrap()
                            .bytes()
                            .await
                            .unwrap()
                            .as_ref(),
                        bytes
                    );
                    replace = Some(version["id"].clone());
                }
                assert_eq!(answer(turn(id, "Import shared").await).await, "Imported");
            }
            stop.cancel();
        };
        let (result, ()) = tokio::join!(daemon, test);
        result.unwrap();
    }
}

async fn check_files(client: &Client, address: SocketAddr, id: ChatId, other: ChatId) {
    use wakefold_chat_ui::projects::FileLink;
    use wakefold_chat_ui::search::Source;
    let base = format!("http://{address}");
    let chat = client
        .post(format!("{base}/projects/{id}/chats"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<ChatId>()
        .await
        .unwrap();
    let key = ChatId::new_v4();
    let path = format!("{base}/chats/{chat}/uploads/{key}");
    let bytes = b"tickets";
    let files = json!([{"name":"tickets.txt","size_bytes":bytes.len(),"sha256":crate::files::version(bytes)}]);
    client
        .post(&path)
        .json(&files)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .put(format!("{path}/0?offset=0"))
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let request =
        json!({"chat_id":chat,"run_key":key,"prompt":"Publish a report","attachments":files});
    let run = submit(client, address, &request).await["run_id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        until_event(address, run, "run_finished").await["event"]["data"],
        "Published"
    );
    let links = async |owner: ChatId| {
        client
            .get(format!("{base}/projects/{owner}/files"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Vec<FileLink>>()
            .await
            .unwrap()
    };
    let items = links(id).await;
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|f| f.chat == chat && f.run == run));
    assert!(items.iter().any(|f|matches!(f.source,Source::Attachment{index:0}) && f.name=="tickets.txt"));
    assert!(items.iter().any(
        |f| matches!(f.source, Source::Artifact { revision: 1, .. }) && f.name == "report.csv"
    ));
    assert!(links(other).await.is_empty());
    let change = async |body: Value| {
        client
            .post(format!("{base}/projects/change"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
    };
    let movement = json!({"action":"move","from":id,"to":other,"chat":chat});
    assert_eq!(change(movement.clone()).await, StatusCode::NO_CONTENT);
    assert_eq!(change(movement).await, StatusCode::CONFLICT);
    assert!(links(id).await.is_empty());
    assert_eq!(links(other).await.len(), 2);
    assert_eq!(
        change(json!({"action":"delete","id":other,"revision":1})).await,
        StatusCode::CONFLICT
    );
    client
        .delete(format!("{base}/chats/{chat}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(links(other).await.is_empty());
    let new_id = ChatId::new_v4();
    client.post(format!("{base}/projects")).json(&json!({"id":new_id,"name":"New","revision":0,"instructions":"","facts":{},"sources":[],"archived":true,"icon":"chart","color":"purple"})).send().await.unwrap().error_for_status().unwrap();
    assert_eq!(
        change(json!({"action":"delete","id":new_id,"revision":1})).await,
        StatusCode::NO_CONTENT
    );
}
