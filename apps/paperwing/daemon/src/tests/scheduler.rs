use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::Notify;
use wakefold::{ChatId, RunEvent, RunId, WorkspaceStore};

use super::*;

struct SchedulerProvider;

#[async_trait]
impl Provider for SchedulerProvider {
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
        if request
            .messages
            .contains(&Message::User("provider failure".into()))
        {
            return Err(ProviderError::new("scripted provider failure"));
        }
        Ok(match request.messages.last() {
            Some(Message::Developer(_)) => {
                ToolCall::new("load", "load_skill", json!({"name":"fixture"})).into()
            }
            Some(Message::Tool(result)) if result.call_id.as_str() == "load" => {
                dispatch("work", "fixture.work", json!({})).into()
            }
            Some(Message::Tool(result)) if result.call_id.as_str() == "work" => {
                assert_eq!(result.value, json!("tool completed"));
                ModelResponse::Final("done".into())
            }
            other => panic!("unexpected message {other:?}"),
        })
    }
}

#[derive(Default)]
struct ToolProgress {
    started: Notify,
    release: Notify,
    calls: AtomicUsize,
}

struct InFlightTool(Arc<ToolProgress>);

#[async_trait]
impl Tool for InFlightTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("work", "Do work once", json!({"type":"object"}))
    }

    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        self.0.calls.fetch_add(1, Ordering::Relaxed);
        self.0.started.notify_one();
        self.0.release.notified().await;
        Ok(json!("tool completed"))
    }
}

async fn terminal_event(store: &WorkspaceStore, run: RunId) -> RunEvent {
    loop {
        let page = store
            .run_event_page(run, 0, NonZeroUsize::new(100).unwrap())
            .unwrap()
            .unwrap();
        if page.complete {
            return page.entries.into_iter().last().unwrap().event;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_failed_run_does_not_interrupt_another_agents_tool() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("wakefold.json");
    std::fs::write(
        &config,
        json!({"state_directory":"state","bind":"127.0.0.1:0","chat_titles":false,
            "max_concurrent":2,
            "defaults":{"model":"scripted","max_model_turns":4,"token_budget":40}})
        .to_string(),
    )
    .unwrap();
    let tool = Arc::new(ToolProgress::default());
    let skills = BTreeMap::from([(
        "fixture".into(),
        RegisteredSkill {
            description: "Test tools".into(),
            tools: vec![Box::new(InFlightTool(tool.clone())) as Box<dyn Tool>],
        },
    )]);
    let runtime = Runtime::build(Config::load(&config).unwrap(), skills, |_| {
        Ok(Box::new(SchedulerProvider))
    })
    .await
    .unwrap();
    let state = runtime.state_directory.clone();
    let settings = runtime.defaults.clone();
    let mut store = WorkspaceStore::open(&state).unwrap();
    let (_, healthy) = store
        .queue_chat_turn(
            ChatId::new_v4(),
            "healthy",
            "hold the tool",
            &settings,
            None,
        )
        .unwrap();

    let stop = CancellationToken::new();
    let listener = TcpListener::bind(runtime.bind).await.unwrap();
    let daemon = server::serve(listener, runtime, stop.clone());
    let exercise = async {
        tool.started.notified().await;
        let (_, missing) = store
            .queue_chat_turn_with_model(
                ChatId::new_v4(),
                "missing",
                "missing model",
                &settings,
                None,
                Some("removed"),
            )
            .unwrap();
        let (_, failed) = store
            .queue_chat_turn(
                ChatId::new_v4(),
                "failed",
                "provider failure",
                &settings,
                None,
            )
            .unwrap();
        assert!(
            matches!(terminal_event(&store, missing).await, RunEvent::RunFailed(error)
            if error.contains("no agent configuration"))
        );
        assert!(
            matches!(terminal_event(&store, failed).await, RunEvent::RunFailed(error)
            if error.contains("scripted provider failure"))
        );
        tool.release.notify_one();
        let outcome = terminal_event(&store, healthy).await;
        assert!(
            matches!(&outcome, RunEvent::RunFinished(answer) if answer == "done"),
            "{outcome:?}"
        );
        stop.cancel();
        Ok::<_, DaemonError>((missing, failed))
    };
    let ((), (missing, failed)) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::try_join!(daemon, exercise)
    })
    .await
    .expect("all three runs should reach a terminal state")
    .unwrap();
    assert_eq!(tool.calls.load(Ordering::Relaxed), 1);

    drop(store);
    let reopened = WorkspaceStore::open(state).unwrap();
    for run in [missing, failed] {
        let page = reopened
            .run_event_page(run, 0, NonZeroUsize::new(100).unwrap())
            .unwrap()
            .unwrap();
        assert!(page.complete);
        assert_eq!(
            page.entries
                .iter()
                .filter(|entry| matches!(entry.event, RunEvent::RunFailed(_)))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn scheduled_report_survives_approval_restart_and_runs_once() {
    exercise_report(false).await;
}

#[tokio::test]
async fn weekly_report_runs_without_the_desktop_and_resumes_after_restart() {
    exercise_report(true).await;
}

async fn exercise_report(automatic: bool) {
    use wakefold_chat_ui::schedules::{local_time, now};
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("wakefold.json");
    std::fs::write(
        &config,
        json!({"state_directory":"state","bind":"127.0.0.1:0","chat_titles":false,
        "defaults":{"model":"scripted","max_model_turns":4,"token_budget":40}})
        .to_string(),
    )
    .unwrap();
    let tool = Arc::new(ToolProgress::default());
    let client = Client::builder().no_proxy().build().unwrap();
    let id = ChatId::new_v4();
    let manual = json!({"action":"run", "request":ChatId::new_v4()});
    let first = if automatic { now() - 120 } else { now() + 3600 };
    let spec = json!({"id":id, "title":"Weekly report", "prompt":"Read the fixture",
        "calendar":{"cadence":"weekly", "start":local_time(first,"UTC"), "zone":"UTC"},
        "source":{"kind":"tool", "name":"fixture.work"}});
    if automatic {
        // Restore a calendar due two minutes ago. No client submits a run.
        let state = directory.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join("schedules.json"),
            json!([{
                "spec":spec, "history":[], "status":"active", "next":first-first%60,
            }])
            .to_string(),
        )
        .unwrap();
    }
    let mut approval = None;
    for restart in [false, true] {
        let skills = BTreeMap::from([(
            "fixture".into(),
            RegisteredSkill {
                description: "Test tools".into(),
                tools: vec![Box::new(InFlightTool(tool.clone())) as Box<dyn Tool>],
            },
        )]);
        let runtime = Runtime::build(Config::load(&config).unwrap(), skills, |_| {
            Ok(Box::new(SchedulerProvider))
        })
        .await
        .unwrap();
        let stop = CancellationToken::new();
        let listener = TcpListener::bind(runtime.bind).await.unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("http://{address}/schedules");
        let control = format!("{url}/{id}");
        let daemon = server::serve(listener, runtime, stop.clone());
        let exercise = async {
            if !restart && !automatic {
                let mut denied = spec.clone();
                denied["source"]["name"] = json!("agents.spawn");
                assert_eq!(
                    client
                        .post(&url)
                        .json(&denied)
                        .send()
                        .await
                        .unwrap()
                        .status(),
                    StatusCode::BAD_REQUEST
                );
                for _ in 0..2 {
                    client
                        .post(&url)
                        .json(&spec)
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                    client
                        .post(&control)
                        .json(&manual)
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                }
            }
            if !restart {
                approval = Some(next_approval(&client, address, "").await);
                assert_eq!(tool.calls.load(Ordering::Relaxed), 0);
            } else {
                let wait = approval.as_ref().unwrap()["wait"]["id"].as_str().unwrap();
                assert_eq!(
                    approvals(&client, address).await,
                    [approval.clone().unwrap()]
                );
                let other = json!({"action":"run","request":ChatId::new_v4()});
                assert_eq!(
                    client
                        .post(&control)
                        .json(&other)
                        .send()
                        .await
                        .unwrap()
                        .status(),
                    StatusCode::CONFLICT
                );
                client
                    .post(&control)
                    .json(&json!({"action":"pause"}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                client
                    .post(format!("http://{address}/approvals/{wait}"))
                    .json(&json!({"approved":true}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                tool.release.notify_one();
                loop {
                    let data: Vec<Value> =
                        client.get(&url).send().await.unwrap().json().await.unwrap();
                    assert_eq!(data.len(), 1);
                    assert_eq!(data[0]["status"], "paused");
                    let history = data[0]["history"].as_array().unwrap();
                    assert_eq!(history.len(), 1);
                    assert_eq!(history[0]["manual"].is_null(), automatic);
                    if automatic {
                        assert_eq!(data[0]["next"], first - first % 60 + 7 * 86400);
                    }
                    if history[0]["state"] == "completed" {
                        assert!(history[0]["run_id"].is_number());
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            stop.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(daemon, exercise)
        })
        .await
        .unwrap();
        result.unwrap();
    }
    assert_eq!(tool.calls.load(Ordering::Relaxed), 1);
}
