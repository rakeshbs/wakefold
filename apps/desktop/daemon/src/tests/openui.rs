//! Serve a deterministic OpenUI reply and verify its persisted block.
use super::{
    continuation::{submit, until_event},
    *,
};

const TEST: &str = "tests::openui::rich_reply_survives_restart";
const PROGRAM: &str = r#"root = Card([heading, chart, assumptions, actions])
$scenario = "base"
heading = CardHeader("Quarterly revenue outlook", "Projected year-over-year growth")
chart = BarChart(["Oct", "Nov", "Dec"], [series], null, null, "Growth (%)", 200)
series = $scenario == "base" ? Series("Base case", [4, 6, 8]) : Series("Conservative", [1, 2, 3])
assumptions = TextContent($scenario == "base" ? "Base case · December growth reaches 8%." : "Conservative · December growth reaches 3%.")
actions = Buttons([base, conservative, explain])
base = Button("Base case", @Set($scenario, "base"), "secondary")
conservative = Button("Conservative", @Set($scenario, "conservative"), "secondary")
explain = Button("Explain assumptions", @ToAssistant("Explain the assumptions behind the selected forecast.", $scenario), "primary")"#;

const EXPLANATION: &str = r#"root = Card([heading, steps])
heading = CardHeader("How a library hold works")
steps = Steps([queue, notice])
queue = StepsItem("Join the queue", "Request a copy of the book.")
notice = StepsItem("Get notified", "Pick up the book once a copy becomes available.")"#;

struct Forecast;

#[async_trait]
impl Provider for Forecast {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let prompt = request.messages.iter().rev().find_map(|message| {
            if let Message::User(text) = message {
                Some(text.as_str())
            } else {
                None
            }
        });
        let explanation = prompt == Some("How does a library hold work?");
        let (id, program, fallback) = if explanation {
            (
                "library",
                EXPLANATION,
                "Place a hold and pick it up after the library notifies you.",
            )
        } else {
            (
                "forecast",
                PROGRAM,
                "December growth reaches 8% in the base case and 3% in the conservative case.",
            )
        };
        Ok(match request.messages.last() {
            Some(Message::User(message)) if message.contains("Explain the assumptions") => {
                let scenario = if message.contains("conservative") {
                    "conservative"
                } else {
                    "base"
                };
                ModelResponse::Final(format!("Here are the {scenario} forecast assumptions."))
            }
            Some(Message::Developer(_)) | Some(Message::User(_)) => {
                let dispatcher = request
                    .tools
                    .iter()
                    .find(|tool| tool.name == "call_tool")
                    .expect("the built-in OpenUI tool is advertised through call_tool");
                for expected in [
                    "openui.render",
                    "Use OpenUI whenever",
                    "explanations",
                    "scenarios",
                    "calculations",
                    "Include an inline SVG on the first reply",
                    "BarChart accepts `\"grouped\"` or `\"stacked\"`",
                ] {
                    assert!(
                        dispatcher.description.contains(expected),
                        "the initial model request must include {expected}"
                    );
                }
                dispatch(
                    "present",
                    "openui.render",
                    json!({
                        "id": id,
                        "program": program,
                        "fallback": fallback
                    }),
                )
                .into()
            }
            Some(Message::Tool(result)) if result.call_id.as_str() == "present" => {
                assert_eq!(result.value, json!({"kind": "ui_openui", "id": id}));
                ModelResponse::Final(fallback.into())
            }
            message => panic!("Unexpected forecast model turn: {message:?}"),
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

#[tokio::test]
async fn rich_reply_survives_restart() -> Result<(), DaemonError> {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let root = path.parent().expect("forecast config has a parent");
        let runtime = Runtime::build(Config::load(&path)?, BTreeMap::new(), |_| {
            Ok(Box::new(Forecast))
        })
        .await?;
        let listener = TcpListener::bind(runtime.bind).await?;
        std::fs::write(root.join("listen"), listener.local_addr()?.to_string())?;
        return server::serve(listener, runtime, CancellationToken::new()).await;
    }

    tokio::time::timeout(Duration::from_secs(30), async {
        let state = tempfile::tempdir()?;
        let config = state.path().join("config.json");
        std::fs::write(
            &config,
            json!({
                "state_directory": "state", "bind": "127.0.0.1:0", "chat_titles": false,
                "defaults": {"model": "forecast", "max_model_turns": 10, "token_budget": 100},
            })
            .to_string(),
        )?;
        let client = Client::builder().no_proxy().build()?;
        let chat = wakefold::ChatId::new_v4();
        let legacy_chat = wakefold::ChatId::new_v4();
        let directory = state.path().join("state");
        std::fs::create_dir_all(&directory)?;
        let legacy_settings = serde_json::from_value(json!({
            "model": "forecast",
            "max_model_turns": 10,
            "token_budget": 100,
            "catalog": {"ui": "Present native comparisons and choices."},
            "tool_grants": {"ui.openui": "allow"}
        }))?;
        let (_, legacy_run) = wakefold::WorkspaceStore::open(directory)?.queue_chat_turn(
            legacy_chat,
            "library",
            "How does a library hold work?",
            &legacy_settings,
            None,
        )?;
        let (daemon, addr) = launch(&config, TEST).await;
        until_event(addr, legacy_run.get(), "run_finished").await;
        let legacy_reply: Value = client
            .get(format!(
                "http://{addr}/chats/{legacy_chat}/runs?openui=true"
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(
            legacy_reply[0]["ui_blocks"][0]["reply"]["program"],
            EXPLANATION
        );
        let started = submit(
            &client,
            addr,
            &json!({
                "chat_id": chat, "run_key": "forecast", "prompt": "Show a forecast."
            }),
        )
        .await;
        let run = started["run_id"]
            .as_i64()
            .expect("the forecast run started");
        until_event(addr, run, "run_finished").await;

        let legacy: Value = client
            .get(format!("http://{addr}/chats/{chat}/runs"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(
            legacy[0]["ui_blocks"].is_null(),
            "legacy clients only receive blocks they recognize"
        );

        drop(daemon);
        let (_daemon, addr) = launch(&config, TEST).await;
        let restored: Value = client
            .get(format!("http://{addr}/chats/{chat}/runs?openui=true"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let block = &restored[0]["ui_blocks"][0];
        assert_eq!(block["kind"], "open_ui");
        assert_eq!(block["reply"]["program"], PROGRAM);
        assert_eq!(block["reply"]["id"], "forecast");
        assert!(
            !block["reply"]["fallback"]
                .as_str()
                .unwrap_or_default()
                .is_empty()
        );
        Ok(())
    })
    .await?
}
