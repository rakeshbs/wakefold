//! A scripted chat uses the skill loader and dispatcher, not the schedule API.
use super::continuation::{submit, until_event};
use super::*;
use wakefold::ChatId;
use wakefold_chat_ui::schedules::{local_time, now};

const TEST: &str = "tests::schedule_chat::set_a_schedule_from_chat";
const CREATE: &str = "Give me a writing prompt every morning at nine.";
const TITLE: &str = "Morning writing practice";

struct ScheduleProvider;

#[async_trait]
impl Provider for ScheduleProvider {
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
        let Some(Message::User(task)) = request.messages.get(1) else {
            panic!("missing user prompt")
        };
        let loader = request
            .tools
            .iter()
            .find(|tool| tool.name == "load_skill")
            .unwrap();
        if task.starts_with("Write a private report") {
            assert!(!loader.description.contains("schedules:"));
            return Ok(ModelResponse::Final("Write a short story.".into()));
        }
        assert!(loader.description.contains("schedules:"));
        let zone = request
            .request_context
            .unwrap()
            .rsplit_once(" (")
            .unwrap()
            .1
            .trim_end_matches(").");
        Ok(match request.messages.last().unwrap() {
            Message::Developer(_) => {
                ToolCall::new("load", "load_skill", json!({"name":"schedules"})).into()
            }
            Message::Tool(result) if result.call_id.as_str() == "load" => {
                let skill = &result.value;
                assert!(
                    skill["instructions"]
                        .as_str()
                        .unwrap()
                        .contains("schedules.create")
                );
                assert_eq!(skill["tools"].as_array().unwrap().len(), 4);
                if task == CREATE {
                    dispatch("sources", "schedules.sources", json!({"zone":zone})).into()
                } else {
                    dispatch("list", "schedules.list", json!({})).into()
                }
            }
            Message::Tool(result) if result.call_id.as_str() == "sources" => {
                assert_eq!(result.value["zone"], zone);
                let source = &result.value["sources"][0]["source"];
                assert_eq!(source["kind"], "prompt");
                let start = format!("{} 09:00", &local_time(now() + 86400, zone)[..10]);
                dispatch(
                    "create",
                    "schedules.create",
                    json!({
                        "title":TITLE,"prompt":"Give me a new writing prompt.",
                        "source":source,"calendar":{"cadence":"daily","start":start,"zone":zone}
                    }),
                )
                .into()
            }
            Message::Tool(result) if result.call_id.as_str() == "list" => {
                let s = &result.value["schedules"][0];
                assert_eq!(s["title"], TITLE);
                assert!(s.get("prompt").is_none());
                if task == "details" {
                    dispatch("details", "schedules.list", json!({"id":s["id"]})).into()
                } else {
                    let (title, action) = if task == "wrong title" {
                        ("Another report", "cancel")
                    } else {
                        (TITLE, task.as_str())
                    };
                    dispatch(
                        "manage",
                        "schedules.manage",
                        json!({
                            "id":s["id"],"title":title,"action":action
                        }),
                    )
                    .into()
                }
            }
            Message::Tool(result) if result.value["approved"] == false => {
                ModelResponse::Final("Declined".into())
            }
            Message::Tool(result) if result.value["error"].is_string() => {
                ModelResponse::Final("Rejected".into())
            }
            Message::Tool(result) if result.call_id.as_str() == "details" => {
                assert_eq!(result.value["runs"][0]["manual"], true);
                ModelResponse::Final("Found the manual run".into())
            }
            Message::Tool(result) => {
                if task == CREATE {
                    assert_eq!(
                        result.value["next_local"],
                        result.value["calendar"]["start"]
                    );
                    assert_eq!(result.value["calendar"]["zone"], zone);
                }
                ModelResponse::Final(result.value["status"].as_str().unwrap().into())
            }
            other => panic!("unexpected schedule message {other:?}"),
        })
    }
}

#[tokio::test]
async fn set_a_schedule_from_chat() {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let runtime = Runtime::build(Config::load(&path).unwrap(), BTreeMap::new(), |_| {
            Ok(Box::new(ScheduleProvider))
        })
        .await
        .unwrap();
        let profile = &runtime.profiles[&runtime.defaults];
        assert!(
            !profile
                .child_skills
                .iter()
                .any(|skill| skill.name() == "schedules")
        );
        let listener = TcpListener::bind(runtime.bind).await.unwrap();
        std::fs::write(
            path.parent().unwrap().join("listen"),
            listener.local_addr().unwrap().to_string(),
        )
        .unwrap();
        server::serve(listener, runtime, CancellationToken::new())
            .await
            .unwrap();
        return;
    }
    tokio::time::timeout(Duration::from_secs(30), exercise())
        .await
        .unwrap();
}

async fn schedules(client: &Client, address: SocketAddr) -> Vec<Value> {
    client
        .get(format!("http://{address}/schedules"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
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
    let (mut daemon, mut address) = launch(&config, TEST).await;
    for (task, approved, expected) in [
        (CREATE, false, "Declined"),
        (CREATE, true, "active"),
        ("wrong title", true, "Rejected"),
        ("pause", true, "paused"),
        ("resume", true, "active"),
        ("run_now", true, "active"),
        ("details", false, "Found the manual run"),
        ("cancel", true, "cancelled"),
    ] {
        let request = json!({"chat_id":ChatId::new_v4(),"run_key":"test","time_zone":"Asia/Kolkata","prompt":task});
        let run = submit(&client, address, &request).await["run_id"]
            .as_i64()
            .unwrap();
        if task != "details" {
            let wait = next_approval(&client, address, "").await;
            let tool = &wait["wait"]["on"]["ToolApproval"];
            assert_eq!(
                tool["tool_name"],
                if task == CREATE {
                    "schedules.create"
                } else {
                    "schedules.manage"
                }
            );
            if task == CREATE {
                assert!(schedules(&client, address).await.is_empty());
                assert_eq!(tool["arguments"]["calendar"]["zone"], "Asia/Kolkata");
                if approved {
                    drop(daemon);
                    (daemon, address) = launch(&config, TEST).await;
                    assert_eq!(
                        approvals(&client, address).await,
                        std::slice::from_ref(&wait)
                    );
                }
            }
            let wait_id = wait["wait"]["id"].as_str().unwrap();
            client
                .post(format!("http://{address}/approvals/{wait_id}"))
                .json(&json!({"approved":approved}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        let finished = until_event(address, run, "run_finished").await;
        assert_eq!(finished["event"]["data"], expected);
        assert_eq!(submit(&client, address, &request).await["run_id"], run);
        let data = schedules(&client, address).await;
        if expected == "Declined" {
            assert!(data.is_empty());
            continue;
        }
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["spec"]["title"], TITLE);
        if task == "run_now" {
            loop {
                let runs = schedules(&client, address).await[0]["history"].clone();
                assert_eq!(runs.as_array().unwrap().len(), 1);
                if runs[0]["state"] == "completed" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    drop(daemon);
}
