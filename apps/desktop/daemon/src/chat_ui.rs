//! Project the desktop UI skill's validated tool calls and answers from the run journal.
use crate::config::RegisteredSkill;
use crate::google_docs;
use async_trait::async_trait;
use schemars::schema_for;
use serde_json::{Value, json};
use std::{collections::HashMap, num::NonZeroUsize};
use wakefold::{
    ChatId, JournalError, RunEvent, RunId, Tool, ToolCallId, ToolContext, ToolError, ToolOutput,
    ToolRecovery, ToolSpec, WaitOn, WorkspaceStore,
};
use wakefold_chat_ui::{Block, Choice, Comparison, OpenUi};

pub(crate) const OPENUI_SKILL: &str = "openui";
pub(crate) const OPENUI_TOOL: &str = "openui.render";
pub(crate) const OPENUI_LEGACY_TOOL: &str = "ui.openui";
pub(crate) const OPENUI_INSTRUCTIONS: &str = include_str!("../skills/openui/SKILL.md");

pub(crate) fn openui_skill() -> RegisteredSkill {
    RegisteredSkill {
        description: "Present answers using OpenUI components in Paperwing.".into(),
        tools: vec![Box::new(PresentOpenUi("render"))],
    }
}

pub(crate) fn skill() -> RegisteredSkill {
    RegisteredSkill {
        description: "Show native comparisons and ask the user to choose when the current run needs their answer.".into(),
        tools: vec![Box::new(Present), Box::new(Ask), Box::new(PresentOpenUi("openui"))],
    }
}
fn comparison(args: &Value) -> Result<Comparison, String> {
    let value: Comparison = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    value.validate()?;
    Ok(value)
}
fn choice(args: &Value) -> Result<Choice, String> {
    let value: Choice = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    value.validate()?;
    Ok(value)
}

struct Present;
#[async_trait]
impl Tool for Present {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "present",
            "Display a native comparison in the chat. To extend it, send the full updated rows and columns with the same id in this run.",
            schema_for!(Comparison).to_value(),
        )
        .with_recovery(ToolRecovery::RetryAfterCrash)
    }
    async fn call(&self, args: &Value) -> Result<Value, ToolError> {
        Ok(match comparison(args) {
            Ok(c) => json!({"kind": "ui_comparison", "id": c.id}),
            Err(message) => json!({"error":message}),
        })
    }
}
struct Ask;
#[async_trait]
impl Tool for Ask {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ask",
            "Show a single-choice question and pause this run until the user selects an option. The result contains the selected option_id and label. Use meaningful stable option IDs.",
            schema_for!(Choice).to_value(),
        )
        .with_recovery(ToolRecovery::RetryAfterCrash)
    }
    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        Err(ToolError::new("Questions require a journaled chat"))
    }
    async fn call_with_output(
        &self,
        _: ToolContext,
        args: &Value,
    ) -> Result<ToolOutput, ToolError> {
        Ok(match choice(args) {
            Ok(_) => ToolOutput::Wait(WaitOn::Message),
            Err(message) => ToolOutput::Value(json!({"error":message})),
        })
    }
}

fn openui(args: &Value) -> Result<OpenUi, String> {
    let value: OpenUi = serde_json::from_value(args.clone()).map_err(|error| error.to_string())?;
    value.validate()?;
    Ok(value)
}

struct PresentOpenUi(&'static str);

#[async_trait]
impl Tool for PresentOpenUi {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            self.0,
            "Present a complete OpenUI Lang reply with a readable Markdown fallback. Reuse the block ID to update it.",
            schema_for!(OpenUi).to_value(),
        )
        .with_recovery(ToolRecovery::RetryAfterCrash)
    }

    async fn call(&self, args: &Value) -> Result<Value, ToolError> {
        Ok(match openui(args) {
            Ok(reply) => json!({"kind": "ui_openui", "id": reply.id}),
            Err(message) => json!({"error": message}),
        })
    }
}

enum Pending {
    Comparison(ToolCallId, Comparison),
    OpenUi(ToolCallId, OpenUi),
    Choice(String, Choice),
    GoogleDoc(ToolCallId, google_docs::Action),
}
#[derive(Default)]
pub(crate) struct RunUi {
    through: u64,
    pending: Option<Pending>,
    pub(crate) blocks: Vec<Block>,
    pub(crate) google_docs: Vec<google_docs::Reference>,
}
impl RunUi {
    fn apply(&mut self, event: RunEvent, sequence: u64) {
        match event {
            RunEvent::ToolCallPrepared {
                call,
                tool_call_key,
                ..
            } => {
                let args = &call.arguments["arguments"];
                let tool_name = call
                    .arguments
                    .get("tool_name")
                    .or_else(|| call.arguments.get("name"))
                    .and_then(Value::as_str);
                self.pending = match (call.name.as_str(), tool_name) {
                    ("call_tool", Some("ui.present")) => comparison(args)
                        .ok()
                        .map(|c| Pending::Comparison(call.id, c)),
                    ("call_tool", Some(OPENUI_TOOL | OPENUI_LEGACY_TOOL)) => openui(args)
                        .ok()
                        .map(|reply| Pending::OpenUi(call.id, reply)),
                    ("call_tool", Some("ui.ask")) => {
                        choice(args).ok().map(|c| Pending::Choice(tool_call_key, c))
                    }
                    ("call_tool", Some(tool)) => google_docs::Action::from_call(tool, &call)
                        .map(|action| Pending::GoogleDoc(call.id, action)),
                    _ => None,
                };
            }
            RunEvent::ToolCallCompleted(result) => match self.pending.take() {
                Some(Pending::Comparison(id, c))
                    if result.call_id == id
                        && result.value["kind"] == "ui_comparison"
                        && result.value["id"].as_str() == Some(&c.id) =>
                {
                    if let Some(Block::Comparison { comparison }) = self.blocks.iter_mut().find(
                        |b| matches!(b, Block::Comparison { comparison } if comparison.id == c.id),
                    ) {
                        *comparison = c;
                    } else {
                        self.blocks.push(Block::Comparison { comparison: c });
                    }
                }
                Some(Pending::OpenUi(id, reply))
                    if result.call_id == id
                        && result.value["kind"] == "ui_openui"
                        && result.value["id"].as_str() == Some(&reply.id) =>
                {
                    if let Some(Block::OpenUi { reply: previous }) = self.blocks.iter_mut().find(
                        |block| matches!(block, Block::OpenUi { reply: previous } if previous.id == reply.id),
                    ) {
                        *previous = reply;
                    } else {
                        self.blocks.push(Block::OpenUi { reply });
                    }
                }
                Some(Pending::GoogleDoc(id, action)) if result.call_id == id => {
                    if let Some(document) = action.complete(&result.value, sequence) {
                        if let Some(old) = self
                            .google_docs
                            .iter_mut()
                            .find(|old| old.same_document(&document))
                        {
                            old.update(document);
                        } else {
                            self.google_docs.push(document);
                        }
                    }
                }
                _ => {}
            },
            RunEvent::WaitStarted(wait) if wait.on == WaitOn::Message => {
                if let Some(Pending::Choice(key, choice)) = self.pending.take()
                    && key == wait.id
                {
                    self.blocks.push(Block::Choice {
                        wait_id: key,
                        choice,
                        selected: None,
                    });
                }
            }
            RunEvent::Woken { wait_id, payload } => {
                if let Some(Block::Choice { selected, .. }) = self
                    .blocks
                    .iter_mut()
                    .rev()
                    .find(|b| matches!(b, Block::Choice { wait_id: id, .. } if id == &wait_id))
                {
                    *selected = payload["option_id"].as_str().map(str::to_owned);
                }
            }
            _ => {}
        }
    }
}

/// Keep one viewed chat's projection. Switching chats or restarting reconstructs it from disk.
#[derive(Default)]
pub(crate) struct Cache {
    chat: Option<ChatId>,
    runs: HashMap<RunId, RunUi>,
}

impl Cache {
    pub(crate) fn project(
        &mut self,
        store: &WorkspaceStore,
        chat: ChatId,
        run: &Value,
    ) -> Result<Option<&RunUi>, JournalError> {
        if self.chat != Some(chat) {
            self.runs.clear();
            self.chat = Some(chat);
        }
        let Some(id) = run["run_id"].as_i64().map(RunId::from) else {
            return Ok(None);
        };
        if run["reply_deleted"] == true {
            return Ok(None);
        }
        let Some(first_sequence) = run["activity"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| {
                matches!(
                    a["tool"].as_str(),
                    Some(
                        "ui.present"
                            | "ui.ask"
                            | OPENUI_TOOL
                            | OPENUI_LEGACY_TOOL
                            | "openconnector.execute_action"
                    )
                )
            })
            .and_then(|a| a["sequence"].as_u64())
        else {
            return Ok(None);
        };
        // Before the first presentation, provider events have nothing to render.
        let state = self.runs.entry(id).or_insert_with(|| RunUi {
            through: first_sequence.saturating_sub(1),
            ..Default::default()
        });
        let last = run["latest_sequence"].as_u64().unwrap_or(0);
        while state.through < last {
            let Some(page) =
                store.run_event_page(id, state.through, NonZeroUsize::new(32).unwrap())?
            else {
                break;
            };
            if page.entries.is_empty() {
                break;
            }
            for entry in page.entries {
                if entry.sequence > last {
                    break;
                }
                state.apply(entry.event, entry.sequence);
                state.through = entry.sequence;
            }
        }
        Ok(Some(state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wakefold::{ToolCall, ToolResult};

    #[test]
    fn google_docs_follow_successful_creates_and_edits_in_the_journal() {
        let prepare = |id: &str, action: &str, input: Value| RunEvent::ToolCallPrepared {
            call: ToolCall::new(
                id,
                "call_tool",
                json!({
                    "tool_name": "openconnector.execute_action",
                    "arguments": {"account": "local-account", "action": action, "input": input},
                }),
            ),
            recovery: ToolRecovery::StopAfterCrash,
            tool_call_key: id.to_owned(),
        };
        let mut ui = RunUi::default();
        ui.apply(
            prepare("create", "create_document", json!({"title":"Notes"})),
            1,
        );
        assert!(ui.google_docs.is_empty(), "a prepared call may still fail");
        ui.apply(
            RunEvent::ToolCallCompleted(ToolResult::new(
                "create",
                json!({
                    "ok":true, "data":{"documentId":"doc-1","title":"Notes"},
                    "connection":{"service":"googledocs"},
                }),
            )),
            2,
        );
        let created =
            json!([{"account":"local-account","document":"doc-1","title":"Notes","sequence":2}]);
        assert_eq!(json!(ui.google_docs), created);

        ui.apply(
            prepare("other", "create_document", json!({"title":"Other"})),
            3,
        );
        ui.apply(
            RunEvent::ToolCallCompleted(ToolResult::new(
                "other",
                json!({
                    "ok":true, "data":{"documentId":"other","title":"Other"},
                    "connection":{"service":"other"},
                }),
            )),
            4,
        );
        assert_eq!(json!(ui.google_docs), created);

        let edit = |id| {
            prepare(
                id,
                "googledocs.update_document_batch",
                json!({"document_id":"doc-1"}),
            )
        };
        ui.apply(edit("failed"), 5);
        ui.apply(
            RunEvent::ToolCallCompleted(ToolResult::new(
                "failed",
                json!({
                    "ok":false, "error":{"message":"Permission denied"},
                }),
            )),
            6,
        );
        assert_eq!(json!(ui.google_docs), created);

        ui.apply(edit("edit"), 7);
        ui.apply(
            RunEvent::ToolCallCompleted(ToolResult::new(
                "edit",
                json!({
                    "ok":true, "data":{"documentId":"doc-1","replies":[{}]},
                }),
            )),
            8,
        );
        assert_eq!(
            json!(ui.google_docs),
            json!([{
                "account":"local-account","document":"doc-1","title":"Notes","sequence":8,
            }])
        );
    }
}
