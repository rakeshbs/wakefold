use serde_json::json;

use super::*;
use crate::{ToolCall, ToolResult};

fn tool_turn(id: &str, commentary: String) -> [Message; 2] {
    [
        Message::Assistant(ModelResponse::ToolCalls {
            text: Some(commentary),
            calls: vec![ToolCall::new(id, "lookup", json!({"item": "notebook"}))],
        }),
        Message::Tool(ToolResult::new(id, json!({"price": 350}))),
    ]
}

#[test]
fn prepares_a_bounded_summary_request_and_preserves_the_recent_exchange() -> Result<(), RunError> {
    let prompt = Message::User(String::from("Compare the notebook prices."));
    let prior_summary = Message::Summary(String::from("Compare the listed prices in cents."));
    let earlier = tool_turn("earlier", "Checking the first price. ".repeat(3));
    let latest = tool_turn("latest", "Checking another price. ".repeat(9));
    let mut messages = vec![prompt.clone(), prior_summary.clone()];
    messages.extend(earlier.clone());
    messages.extend(latest.clone());
    let current_reasoning = Some(json!({"reasoning": "latest"}));
    let context = vec![
        Some(json!({"reasoning": "previous".repeat(20)})),
        current_reasoning.clone(),
    ];

    let mut transcript = Transcript {
        messages,
        assistant_replay_data: context,
        ..Default::default()
    };
    let compaction = transcript
        .prepare_compaction(400)?
        .expect("the history exceeds the budget");
    let request = compaction.request();
    assert_eq!(
        request.messages[..4],
        [
            prompt.clone(),
            prior_summary,
            earlier[0].clone(),
            earlier[1].clone()
        ]
    );
    assert!(
        matches!(request.messages.last(), Some(Message::User(instruction)) if instruction.contains("Preserve relevant tool facts"))
    );
    assert!(request.tools.is_empty());
    assert!(request.assistant_replay_data.is_empty());
    assert!(request.messages.iter().map(message_bytes).sum::<u128>() <= 400);

    let summary = String::from("The first notebook costs 350 cents.");
    compaction.apply(ModelResponse::Final(summary.clone()), &mut transcript)?;

    let mut expected = vec![prompt, Message::Summary(summary)];
    expected.extend(latest);
    assert_eq!(transcript.messages, expected);
    assert_eq!(transcript.assistant_replay_data, [current_reasoning]);
    let measured_bytes = |messages: &[Message], context: &[Option<JsonValue>]| {
        messages.iter().map(message_bytes).sum::<u128>()
            + context.iter().flatten().map(json_bytes).sum::<u128>()
    };
    assert_eq!(
        transcript.sizes.total,
        measured_bytes(&transcript.messages, &transcript.assistant_replay_data)
    );
    assert!(transcript.sizes.total <= 400);

    transcript
        .messages
        .extend(tool_turn("next", "é".repeat(300)));
    transcript
        .assistant_replay_data
        .push(Some(json!({"reasoning": "line one\nline two"})));
    let exact = usize::try_from(measured_bytes(
        &transcript.messages,
        &transcript.assistant_replay_data,
    ))
    .unwrap();
    assert!(transcript.prepare_compaction(exact)?.is_none());
    assert!(transcript.prepare_compaction(exact - 1)?.is_some());
    Ok(())
}

#[test]
fn rejects_an_oversized_summary_before_replacing_history() -> Result<(), RunError> {
    let mut messages = vec![Message::User(String::from("Find the notebook."))];
    messages.extend(tool_turn("old", "Checking the price. ".repeat(4)));
    messages.extend(tool_turn(
        "latest",
        "Confirming the catalog entry. ".repeat(8),
    ));
    let context = vec![None, None];
    let original = messages.clone();
    let mut transcript = Transcript {
        messages,
        assistant_replay_data: context,
        ..Default::default()
    };
    let compaction = transcript
        .prepare_compaction(400)?
        .expect("the history exceeds the budget");

    let result = compaction.apply(
        ModelResponse::Final("too long ".repeat(100)),
        &mut transcript,
    );
    assert!(matches!(
        result,
        Err(RunError::ContextBudgetExceeded {
            limit_bytes: 400,
            ..
        })
    ));
    assert_eq!(transcript.messages, original);
    assert_eq!(transcript.assistant_replay_data, [None, None]);
    Ok(())
}

#[test]
fn an_oversized_current_exchange_cannot_be_compacted() {
    let mut messages = vec![Message::User(String::from("Find the notebook."))];
    messages.extend(tool_turn("latest", "Looking up the price.".into()));
    messages[2] = Message::Tool(ToolResult::new("latest", json!({"data": "a".repeat(500)})));
    let context = [Some(json!({"reasoning": "current"}))];

    assert!(matches!(
        ContextSizes::default().prepare(&messages, &context, 100),
        Err(RunError::ContextBudgetExceeded { limit_bytes: 100, required_bytes }) if required_bytes > 500
    ));
}

#[test]
fn repeated_compaction_preserves_loaded_schemas_and_mixed_call_turns() -> Result<(), RunError> {
    let tools = json!([{
        "name": "notes.write", "description": "Write a note",
        "parameters": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}
    }]);
    let loader = [
        Message::Assistant(ModelResponse::from(ToolCall::new(
            "load-notes",
            "load_skill",
            json!({"name": "notes"}),
        ))),
        Message::Tool(ToolResult::new(
            "load-notes",
            json!({"loaded": "notes", "tools": tools}),
        )),
    ];
    let mixed = [
        Message::Assistant(ModelResponse::ToolCalls {
            text: None,
            calls: vec![
                ToolCall::new("load-math", "load_skill", json!({"name": "math"})),
                ToolCall::new(
                    "write",
                    "call_tool",
                    json!({"tool_name": "notes.write", "arguments": {"text": "saved"}}),
                ),
            ],
        }),
        Message::Tool(ToolResult::new(
            "load-math",
            json!({"loaded": "math", "tools": []}),
        )),
        Message::Tool(ToolResult::new("write", json!("saved"))),
    ];
    let startup = [
        Message::Developer("Instructions and catalog".into()),
        Message::User("Keep the notes.".into()),
        Message::Developer("Start date: 2026-11-27".into()),
    ];
    let mut messages = startup.to_vec();
    // An invalid first attempt must never displace the successful loader exchange.
    messages.extend([
        Message::Assistant(ModelResponse::from(ToolCall::new(
            "bad-notes",
            "load_skill",
            json!({"name": "notes", "extra": true}),
        ))),
        Message::Tool(ToolResult::new(
            "bad-notes",
            json!({"error": {"code": "invalid_tool_call", "executed": false}}),
        )),
    ]);
    messages.extend(loader.clone());
    messages.extend([
        Message::Assistant(ModelResponse::from(ToolCall::new(
            "reload-notes",
            "load_skill",
            json!({"name": "notes"}),
        ))),
        Message::Tool(ToolResult::new(
            "reload-notes",
            json!({"loaded": "notes", "tools": tools}),
        )),
    ]);
    messages.extend(tool_turn("old", "x".repeat(250)));
    messages.extend(mixed.clone());
    messages.extend(tool_turn("current", "y".repeat(500)));
    let context = vec![
        Some(json!("rejected")),
        Some(json!("notes")),
        Some(json!("reloaded")),
        Some(json!("old")),
        Some(json!("math")),
        Some(json!("current")),
    ];
    let mut transcript = Transcript {
        messages,
        assistant_replay_data: context,
        ..Default::default()
    };

    for id in ["next", "last"] {
        let measured = transcript.messages.iter().map(message_bytes).sum::<u128>()
            + transcript
                .assistant_replay_data
                .iter()
                .flatten()
                .map(json_bytes)
                .sum::<u128>();
        let limit = usize::try_from(measured - 100).unwrap();
        let compaction = transcript
            .prepare_compaction(limit)?
            .expect("older task history can be summarized");
        compaction.apply(ModelResponse::Final("Notes saved.".into()), &mut transcript)?;
        assert_eq!(&transcript.messages[..3], &startup);
        assert_eq!(&transcript.messages[3..5], &loader);
        assert_eq!(&transcript.messages[5..8], &mixed);
        assert_eq!(
            &transcript.assistant_replay_data[..2],
            &[Some(json!("notes")), Some(json!("math"))]
        );
        let measured = transcript.messages.iter().map(message_bytes).sum::<u128>()
            + transcript
                .assistant_replay_data
                .iter()
                .flatten()
                .map(json_bytes)
                .sum::<u128>();
        assert_eq!(transcript.sizes.total, measured);
        assert!(measured <= limit as u128);
        transcript.messages.extend(tool_turn(id, "z".repeat(700)));
        transcript.assistant_replay_data.push(None);
    }
    Ok(())
}
