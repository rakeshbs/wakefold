use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Client, Response, StatusCode, header};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, Registry};
use wakefold::{
    CancellationToken, Message, ModelRequest, ModelResponse, ModelTurn, Provider, ProviderError,
    TokenUsage, Tool, ToolCall, ToolCallId, ToolContext, ToolError, ToolSpec,
};

use super::{CHILD_CONFIG, dispatch, launch, next_approval, next_event};
use crate::config::{Config, RegisteredSkill, Runtime};
use crate::{DaemonError, server};

const TEST: &str = "tests::artifacts::artifact_publication_survives_daemon_crash";
const STOP_AFTER_COPY: &str = "pause-after-artifact-copy";
const COPY_READY: &str = "artifact-copy-ready";
const DRAFT_NAME: &str = "inventory report.csv";
const ORIGINAL: &str = "item,quantity\nnotebook,4\n";
const UPDATED: &str = "item,quantity\nnotebook,6\n";
const FIRST_TASK: &str = "Write the first inventory report.";
const SECOND_TASK: &str = "Write the updated inventory report.";

#[tokio::test]
async fn model_can_correct_invalid_preview_and_publication_arguments() -> Result<(), DaemonError> {
    struct Repair;
    #[async_trait]
    impl Provider for Repair {
        async fn complete_response(
            &self,
            request: ModelRequest<'_>,
        ) -> Result<ModelResponse, ProviderError> {
            let valid = json!({"title":"Report","path":"report.html"});
            let Message::Tool(result) = request.messages.last().unwrap() else {
                return Ok(dispatch(
                    "write",
                    "artifacts.write_file",
                    json!({"path":"report.html","content":"<p>Ready</p>"}),
                )
                .into());
            };
            Ok(match result.call_id.as_str() {
                "write" => dispatch("bad-preview", "artifacts.preview", json!({})).into(),
                "bad-preview" => {
                    assert!(result.value["error"].as_str().unwrap().contains("title"));
                    dispatch("preview", "artifacts.preview", valid).into()
                }
                "preview" => {
                    assert!(result.value["preview_id"].is_string());
                    dispatch("bad-publish", "artifacts.publish", json!({})).into()
                }
                "bad-publish" => {
                    assert!(result.value["error"].as_str().unwrap().contains("title"));
                    dispatch("publish", "artifacts.publish", valid).into()
                }
                "publish" => {
                    assert_eq!(result.value["revision"], 1);
                    ModelResponse::Final("Published".into())
                }
                other => panic!("unexpected tool result {other}"),
            })
        }
    }

    let state = tempfile::tempdir()?;
    let mut store = wakefold::WorkspaceStore::open(state.path())?;
    let chat = wakefold::ChatId::new_v4();
    let skill = crate::files::skill(crate::package::Publish {
        read_peers: BTreeMap::new(),
    });
    let handlers: Vec<_> = skill.tools.iter().map(Box::as_ref).collect();
    let artifacts = wakefold::Skill::built_in("artifacts", "Files", "", &handlers);
    let report = store
        .open_journal(chat, "repair")?
        .run_or_resume(
            "Publish",
            &Repair,
            &[artifacts],
            wakefold::RunOptions::new(6),
        )
        .await?;
    assert_eq!(report.answer, "Published");
    assert_eq!(store.artifact_revisions(chat)?.len(), 1);
    Ok(())
}

struct PauseAfterCopy(PathBuf);

impl<S: Subscriber> Layer<S> for PauseAfterCopy {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "wakefold::artifact" {
            fs::write(&self.0, "ready").unwrap();
            loop {
                std::thread::park();
            }
        }
    }
}

struct ArtifactProvider {
    use_catalog: bool,
}

fn tool_result<'a>(request: &ModelRequest<'a>, call_id: &str) -> &'a Value {
    let call_id = ToolCallId::from(call_id);
    request
        .messages
        .iter()
        .find_map(|message| match message {
            Message::Tool(result) if result.call_id == call_id => Some(&result.value),
            _ => None,
        })
        .expect("previous tool result must survive")
}

#[async_trait]
impl Provider for ArtifactProvider {
    async fn stream_turn(
        &self,
        request: ModelRequest<'_>,
        _: &mut (dyn for<'chunk> FnMut(&'chunk str) + Send),
    ) -> Result<ModelTurn, ProviderError> {
        let response = self.complete_response(request).await?;
        Ok(ModelTurn::new(response, Some(TokenUsage::new(2, 1))))
    }

    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let Message::User(prompt) = &request.messages[1] else {
            panic!("expected a user prompt");
        };
        let draft = matches!(prompt.as_str(), FIRST_TASK | SECOND_TASK);
        let load = |name: &str| ToolCall::new("load", "load_skill", json!({ "name": name }));
        let response = match request.messages.last().unwrap() {
            Message::Developer(_) if prompt == FIRST_TASK && self.use_catalog => {
                ToolCall::new("catalog", "load_skill", json!({"name":"catalog"})).into()
            }
            Message::Developer(_) => load(if draft { "drafts" } else { "agents" }).into(),
            Message::Tool(result) => {
                let work = |id, task| dispatch(id, "agents.spawn", json!({ "task": task }));
                match result.call_id.to_string().as_str() {
                    "catalog" => {
                        let tools = result.value["tools"].as_array().unwrap();
                        assert_eq!(tools.len(), 1);
                        assert_eq!(tools[0]["name"], "catalog.lookup_price");
                        dispatch("price", "catalog.lookup_price", json!({"sku":"WF-318"})).into()
                    }
                    "price" => {
                        assert_eq!(result.value["structuredContent"]["price_cents"], 350);
                        load("drafts").into()
                    }
                    "load" if draft => dispatch(
                        "write",
                        "drafts.write",
                        json!({ "updated": prompt == SECOND_TASK }),
                    )
                    .into(),
                    "write" => ModelResponse::Final(result.value.as_str().unwrap().into()),
                    "load" => work("first_draft", FIRST_TASK).into(),
                    "first_draft" => {
                        ToolCall::new("mail", "load_skill", json!({"name":"mailbox"})).into()
                    }
                    "mail" => dispatch(
                        "first_result",
                        "mailbox.receive",
                        json!({"completion_only":true}),
                    )
                    .into(),
                    "first_result" => ToolCall::new(
                        "load_artifacts",
                        "load_skill",
                        json!({ "name": "artifacts" }),
                    )
                    .into(),
                    "load_artifacts" => {
                        assert_eq!(result.value["tools"][0]["name"], "artifacts.publish");
                        dispatch(
                            "first_publish",
                            "artifacts.publish",
                            json!({
                                "title": "Weekly inventory",
                                "path": tool_result(&request, "first_result")["payload"]["answer"],
                            }),
                        )
                        .into()
                    }
                    "first_publish" => {
                        assert_eq!(result.value["revision"], 1);
                        work("second_draft", SECOND_TASK).into()
                    }
                    "second_draft" => dispatch(
                        "second_result",
                        "mailbox.receive",
                        json!({"completion_only":true}),
                    )
                    .into(),
                    "second_result" => dispatch(
                        "second_publish",
                        "artifacts.publish",
                        json!({
                            "title": "Weekly inventory",
                            "path": result.value["payload"]["answer"],
                            "artifact_id": tool_result(&request, "first_publish")["artifact_id"],
                        }),
                    )
                    .into(),
                    "second_publish" => {
                        assert_eq!(result.value["revision"], 2);
                        ModelResponse::Final("Published both revisions.".into())
                    }
                    id => panic!("unexpected result {id}"),
                }
            }
            other => panic!("unexpected message {other:?}"),
        };
        Ok(response)
    }
}

struct DraftReport;

#[async_trait]
impl Tool for DraftReport {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("write", "Write an inventory CSV", json!({"type": "object"}))
    }

    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        unreachable!("test report needs a workspace")
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        arguments: &Value,
    ) -> Result<Value, ToolError> {
        let workspace = context.workspace().unwrap();
        let path = workspace.agent_relative_directory().join(DRAFT_NAME);
        let bytes = if arguments["updated"].as_bool().unwrap() {
            UPDATED
        } else {
            ORIGINAL
        };
        fs::write(workspace.chat_root().join(&path), bytes)
            .map_err(|error| ToolError::with_source("could not write inventory report", error))?;
        Ok(json!(path))
    }
}

async fn daemon(config: &Path) -> Result<(), DaemonError> {
    let directory = config.parent().unwrap();
    let pause = directory
        .join(STOP_AFTER_COPY)
        .exists()
        .then(|| PauseAfterCopy(directory.join(COPY_READY)));
    Registry::default()
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(std::io::stderr),
        )
        .with(pause)
        .try_init()?;

    let settings: Value = serde_json::from_slice(&fs::read(config)?)?;
    let use_catalog = settings["skills"].get("catalog").is_some();
    let runtime = Runtime::build(
        Config::load(config)?,
        BTreeMap::from([(
            "drafts".into(),
            RegisteredSkill {
                description: "Write inventory reports".into(),
                tools: vec![Box::new(DraftReport)],
            },
        )]),
        |_| Ok(Box::new(ArtifactProvider { use_catalog })),
    )
    .await?;
    let socket = TcpListener::bind(runtime.bind).await?;
    fs::write(directory.join("listen"), socket.local_addr()?.to_string())?;
    server::serve(socket, runtime, CancellationToken::new()).await
}

async fn catalog(client: &Client, address: SocketAddr, chat_id: wakefold::ChatId) -> Vec<Value> {
    client
        .get(format!("http://{address}/artifacts"))
        .query(&[("chat_id", chat_id)])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn download(
    client: &Client,
    address: SocketAddr,
    chat_id: wakefold::ChatId,
    artifact_id: i64,
    revision: u64,
) -> Response {
    client
        .get(format!(
            "http://{address}/artifacts/{artifact_id}/revisions/{revision}"
        ))
        .query(&[("chat_id", chat_id)])
        .send()
        .await
        .unwrap()
}

async fn approve(client: &Client, address: SocketAddr, wait: &str) {
    let response = client
        .post(format!("http://{address}/approvals/{wait}"))
        .json(&json!({"approved": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn artifact_publication_survives_daemon_crash() {
    if let Some(config) = std::env::var_os(CHILD_CONFIG) {
        daemon(Path::new(&config)).await.unwrap();
        return;
    }
    tokio::time::timeout(Duration::from_secs(35), async {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let config = root.join("wakefold.json");
        fs::write(root.join(STOP_AFTER_COPY), "").unwrap();
        fs::write(
            &config,
            json!({
                "state_directory": "state",
                "bind": "127.0.0.1:0",
                "chat_titles":false,"defaults":{"model":"scripted","max_model_turns":16,"token_budget":100,
                    "tool_grants":{"artifacts.publish":"require_approval"}}
            })
            .to_string(),
        )
        .unwrap();

        let client = Client::builder().no_proxy().build().unwrap();
        let (child, address) = launch(&config, TEST).await;
        let created = client
            .post(format!("http://{address}/chats"))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let created: Value = created.json().await.unwrap();
        let chat_id: wakefold::ChatId = serde_json::from_value(created["chat_id"].clone()).unwrap();
        let other_chat = wakefold::ChatId::new_v4();

        let invalid = client
            .post(format!("http://{address}/runs"))
            .json(&json!({
                "chat_id": "../inventory", "run_key": "report",
                "prompt": "Publish two revisions of the inventory report."
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let start: Value = client
            .post(format!("http://{address}/runs"))
            .json(&json!({
                "chat_id": chat_id, "run_key": "report",
                "prompt": "Publish two revisions of the inventory report."
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let run = start["agent_id"].as_i64().unwrap();

        let approval = next_approval(&client, address, "").await;
        assert_eq!(approval["agent_id"], run);
        let wait = &approval["wait"];
        let first_wait = wait["id"].as_str().unwrap();
        let publish = &wait["on"]["ToolApproval"];
        assert_eq!(publish["tool_name"], "artifacts.publish");
        let path = publish["arguments"]["path"].as_str().unwrap();
        assert!(path.ends_with(DRAFT_NAME));
        assert!(catalog(&client, address, chat_id).await.is_empty());
        approve(&client, address, first_wait).await;

        while !root.join(COPY_READY).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            catalog(&client, address, chat_id).await.is_empty(),
            "a saved file is visible only after publication commits"
        );
        let workspace = root.join("state/workspaces").join(chat_id.to_string());
        assert_eq!(fs::read_to_string(workspace.join(path)).unwrap(), ORIGINAL);
        drop(child);
        fs::write(workspace.join(path), "edited after the copy").unwrap();
        fs::remove_file(root.join(STOP_AFTER_COPY)).unwrap();

        let (_child, address) = launch(&config, TEST).await;
        let second = next_approval(&client, address, first_wait).await;
        assert_eq!(second["agent_id"], run);
        let published = catalog(&client, address, chat_id).await;
        assert_eq!(published.len(), 1);
        let artifact_id = published[0]["artifact_id"].as_i64().unwrap();
        assert_eq!(published[0]["title"], "Weekly inventory");
        assert_eq!(published[0]["revision"], 1);
        assert_eq!(published[0]["filename"], DRAFT_NAME);
        let original = download(&client, address, chat_id, artifact_id, 1).await;
        assert_eq!(original.status(), StatusCode::OK);
        assert_eq!(original.headers()[header::CONTENT_TYPE], "text/csv");
        assert_eq!(
            original.headers()[header::CONTENT_DISPOSITION],
            "attachment; filename*=UTF-8''inventory%20report%2Ecsv"
        );
        assert_eq!(original.text().await.unwrap(), ORIGINAL);
        assert_eq!(
            download(&client, address, other_chat, artifact_id, 1)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        assert!(catalog(&client, address, other_chat).await.is_empty());

        let wait = &second["wait"];
        assert_eq!(
            wait["on"]["ToolApproval"]["arguments"]["artifact_id"],
            artifact_id
        );
        let (mut socket, _) = connect_async(format!("ws://{address}/runs/{run}/events"))
            .await
            .unwrap();
        approve(&client, address, wait["id"].as_str().unwrap()).await;
        let mut revisions = Vec::new();
        let mut results = Vec::new();
        loop {
            let frame = next_event(&mut socket).await;
            let event = &frame["event"];
            match event["kind"].as_str() {
                Some("artifact_published") => revisions.push(event["data"].clone()),
                Some("tool_call_completed")
                    if event["data"]["value"]["artifact_id"] == artifact_id =>
                {
                    results.push(event["data"]["value"].clone());
                }
                Some("run_finished") => {
                    assert_eq!(event["data"], "Published both revisions.");
                    break;
                }
                Some("run_failed") => panic!("run failed {event}"),
                _ => {}
            }
        }
        assert_eq!(revisions, results);
        assert_eq!(
            revisions.len(),
            2,
            "recovery must publish exactly one revision"
        );
        assert_eq!(revisions[0], published[0]);
        assert_eq!(revisions[1]["artifact_id"], artifact_id);
        assert_eq!(revisions[1]["revision"], 2);
        assert_eq!(catalog(&client, address, chat_id).await, revisions[1..]);
        for query in ["weekly inventory", "report.csv", "inventory"] {
            let hits = super::search_chat(&client, address, chat_id, query).await;
            let files = hits.iter().filter(|hit| hit["source"]["kind"] == "artifact")
                .map(|hit| &hit["source"]).collect::<Vec<_>>();
            assert_eq!(files.len(), 2);
            assert_eq!(files[0]["revision"], 2);
            assert_eq!(files[1]["revision"], 1);
            assert!(files.iter().all(|file| file["artifact_id"] == artifact_id));
        }
        for (chat, expected_count) in [(chat_id, 2), (other_chat, 0)] {
            let versions: Vec<Value> = client
                .get(format!("http://{address}/chats/{chat}/artifact-revisions"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(versions.len(), expected_count);
            for (version, published) in versions.into_iter().zip(revisions.iter().rev()) {
                let mut expected = published.clone();
                expected["run_id"] = json!(run);
                assert_eq!(version, expected);
            }
        }
        for (revision, expected) in [(1, ORIGINAL), (2, UPDATED)] {
            let response = download(&client, address, chat_id, artifact_id, revision).await;
            assert_eq!(
                response.error_for_status().unwrap().text().await.unwrap(),
                expected
            );
        }
        let deleted = client
            .delete(format!("http://{address}/chats/{chat_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        assert!(super::search_chat(&client, address, chat_id, "inventory").await.is_empty());
        assert!(super::search_chat(&client, address, chat_id, "Published both").await.is_empty());
        assert!(catalog(&client, address, chat_id).await.is_empty());
        assert_eq!(
            download(&client, address, chat_id, artifact_id, 2).await.status(),
            StatusCode::NOT_FOUND
        );
        assert!(workspace.join(path).is_file());
    })
    .await
    .expect("the artifact workflow must finish");
}
