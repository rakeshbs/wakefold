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
                let run = turn(id, "remember").await;
                let wait = next_approval(&client, address, "").await;
                assert_eq!(
                    wait["wait"]["on"]["ToolApproval"]["tool_name"],
                    "project.update"
                );
                assert_eq!(get(&projects).await[0]["facts"], json!({}));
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
                let mut saved = get(&projects).await[0].clone();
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
            }
            stop.cancel();
        };
        let (result, ()) = tokio::join!(daemon, test);
        result.unwrap();
    }
}
