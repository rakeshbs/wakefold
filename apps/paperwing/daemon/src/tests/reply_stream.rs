//! Exercise the live reply socket and its durable journal independently.
use super::{continuation::submit, *};
use wakefold::ModelUpdate;
use wakefold_chat_ui::ReplyDraft;

const TEST: &str = "tests::reply_stream::draft_streams_and_reconnects_before_final_commit";
const FIRST: &str = "A **partial** answer";
const SECOND: &str = " with more detail.";
const COMMENTARY: &str = "I’ll explain it in two parts.";
const CARD: &str = "root = Card([heading, figures])\nheading = CardHeader(\"Forecast\")\nfigures = TextContent(\"Revenue reaches 6%.\")";

struct DelayedReply(PathBuf);

#[async_trait]
impl Provider for DelayedReply {
    async fn complete_response(&self, _: ModelRequest<'_>) -> Result<ModelResponse, ProviderError> {
        Ok(ModelResponse::Final(format!("{FIRST}{SECOND}")))
    }

    async fn stream_turn_with_updates(
        &self,
        request: ModelRequest<'_>,
        on_update: &mut (dyn for<'chunk> FnMut(ModelUpdate<'chunk>) + Send),
    ) -> Result<ModelTurn, ProviderError> {
        let prompt = request
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::User(prompt) => Some(prompt.as_str()),
                _ => None,
            });
        if prompt == Some("Present a forecast.")
            && matches!(
                request.messages.last(),
                Some(Message::Developer(_) | Message::User(_))
            )
        {
            let fallback = "Revenue reaches 6%.";
            let call = dispatch(
                "forecast-call",
                "openui.render",
                json!({
                    "id":"forecast", "program":CARD, "fallback":fallback
                }),
            );
            let arguments = format!(
                r#"{{"tool_name":"openui.render","arguments":{{"id":"forecast","program":{},"fallback":{}}}}}"#,
                json!(CARD),
                json!(fallback)
            );
            let (first, rest) = arguments.split_at(arguments.find(r#"\nfigures"#).unwrap());
            on_update(ModelUpdate::ToolArguments {
                call_id: "other-call",
                tool: "call_tool",
                delta: r#"{"tool_name":"files.read","arguments":{"program":"private input"}}"#,
            });
            on_update(ModelUpdate::ToolArguments {
                call_id: "forecast-call",
                tool: "call_tool",
                delta: first,
            });
            while !self.0.join("finish-card").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            on_update(ModelUpdate::ToolArguments {
                call_id: "forecast-call",
                tool: "call_tool",
                delta: rest,
            });
            return Ok(ModelTurn::new(call.into(), Some(TokenUsage::new(2, 1))));
        }
        if matches!(request.messages.last(), Some(Message::Tool(result)) if result.value["kind"] == "ui_openui")
        {
            return Ok(ModelTurn::new(
                ModelResponse::Final("Here is the forecast.".into()),
                Some(TokenUsage::new(2, 1)),
            ));
        }
        on_update(ModelUpdate::Commentary(COMMENTARY));
        on_update(ModelUpdate::Text(FIRST));
        while !self.0.join("more").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        on_update(ModelUpdate::Text(SECOND));
        while !self.0.join("finish").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(ModelTurn::new(
            self.complete_response(request).await?,
            Some(TokenUsage::new(2, 1)),
        ))
    }
}

async fn read_draft(socket: &mut EventSocket, expected: &str) -> ReplyDraft {
    loop {
        let frame = next_event(socket).await;
        assert_ne!(
            frame["event"]["kind"], "run_finished",
            "model is still gated"
        );
        if frame["live_reply"]["text"] == expected {
            return serde_json::from_value(frame["live_reply"].clone()).unwrap();
        }
    }
}

#[tokio::test]
async fn draft_streams_and_reconnects_before_final_commit() -> Result<(), DaemonError> {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let root = path.parent().unwrap();
        let runtime = Runtime::build(Config::load(&path)?, BTreeMap::new(), |_| {
            Ok(Box::new(DelayedReply(root.to_owned())))
        })
        .await?;
        let listener = TcpListener::bind(runtime.bind).await?;
        std::fs::write(root.join("listen"), listener.local_addr()?.to_string())?;
        return server::serve(listener, runtime, CancellationToken::new()).await;
    }

    tokio::time::timeout(Duration::from_secs(20), async {
        let state = tempfile::tempdir()?;
        let config = state.path().join("config.json");
        std::fs::write(
            &config,
            json!({
                "state_directory": "state", "bind": "127.0.0.1:0", "chat_titles": false,
                "defaults": {"model": "delayed", "max_model_turns": 10, "token_budget": 100},
            })
            .to_string(),
        )?;
        let (_daemon, address) = launch(&config, TEST).await;
        let client = Client::builder().no_proxy().build()?;
        let chat = wakefold::ChatId::new_v4();
        let started = submit(
            &client,
            address,
            &json!({"chat_id": chat, "run_key": "draft", "prompt": "Explain."}),
        )
        .await;
        let run = started["run_id"].as_i64().unwrap();
        let url = format!("ws://{address}/runs/{run}/events");
        let (mut live, _) = connect_async(format!("{url}?live=true")).await?;
        let first = read_draft(&mut live, FIRST).await;
        assert_eq!(first.commentary, COMMENTARY);
        let (mut durable, _) = connect_async(&url).await?;
        let base = format!("http://{address}/chats/{chat}/runs");
        let runs: Value = client
            .get(&base)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(runs[0]["outcome"].is_null());

        drop(live);
        std::fs::write(state.path().join("more"), "")?;
        let (mut reconnected, _) =
            connect_async(format!("{url}?after={}&live=true", first.request_sequence)).await?;
        let expected = format!("{FIRST}{SECOND}");
        let resumed = read_draft(&mut reconnected, &expected).await;
        assert_eq!(resumed.request_sequence, first.request_sequence);
        assert_eq!(resumed.commentary, COMMENTARY);

        std::fs::write(state.path().join("finish"), "")?;
        loop {
            let frame = next_event(&mut durable).await;
            assert!(
                frame.get("live_reply").is_none(),
                "the legacy socket replays only saved events"
            );
            if frame["event"]["kind"] == "run_finished" {
                assert_eq!(frame["event"]["data"], expected);
                break;
            }
        }
        let runs: Value = client
            .get(base)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(runs[0]["outcome"], expected);
        let card_chat = wakefold::ChatId::new_v4();
        let card_run = submit(
            &client,
            address,
            &json!({"chat_id": card_chat, "run_key": "card", "prompt": "Present a forecast."}),
        )
        .await["run_id"]
            .as_i64()
            .unwrap();
        let (mut card_live, _) =
            connect_async(format!("ws://{address}/runs/{card_run}/events?live=true")).await?;
        loop {
            let frame = next_event(&mut card_live).await;
            assert_ne!(frame["event"]["kind"], "tool_call_completed");
            assert_ne!(
                frame["event"]["kind"], "run_finished",
                "card must preview before the run finishes"
            );
            assert_ne!(
                frame["event"]["kind"], "run_failed",
                "{}",
                frame["event"]["data"]
            );
            assert!(!frame.to_string().contains("private input"));
            if let Some(program) = frame["live_reply"]["openui"][0]["program"].as_str() {
                assert!(program.contains("Forecast") && !program.contains("6%"));
                assert_eq!(frame["live_reply"]["openui"][0]["id"], "forecast");
                break;
            }
        }
        let url = format!("http://{address}/chats/{card_chat}/runs?openui=true");
        let preview: Value = client
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(preview[0]["ui_blocks"].is_null());
        std::fs::write(state.path().join("finish-card"), "")?;
        continuation::until_event(address, card_run, "run_finished").await;
        let saved: Value = client
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(saved[0]["ui_blocks"][0]["reply"]["program"], CARD);
        Ok::<_, DaemonError>(())
    })
    .await??;
    Ok(())
}
