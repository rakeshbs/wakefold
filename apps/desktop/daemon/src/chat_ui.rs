//! Project the desktop UI skill's validated tool calls and answers from the run journal.
use crate::config::RegisteredSkill;
use async_trait::async_trait;
use schemars::schema_for;
use serde_json::{Value, json};
use std::{collections::HashMap, num::NonZeroUsize};
use wakefold::{
    ChatId, JournalError, RunEvent, RunId, Tool, ToolCallId, ToolContext, ToolError, ToolOutput,
    ToolRecovery, ToolSpec, WaitOn, WorkspaceStore,
};
use wakefold_chat_ui::{Block, Choice, Comparison};

pub(crate) fn skill() -> RegisteredSkill {
    RegisteredSkill {
        description: "Show native comparisons and ask the user to choose in desktop chat. Present a comparison early and revise it as information arrives. Ask when the user's selection is needed to continue.".into(),
        tools: vec![Box::new(Present), Box::new(Ask)],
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

enum Pending {
    Comparison(ToolCallId, Comparison),
    Choice(String, Choice),
}
#[derive(Default)]
struct RunBlocks {
    through: u64,
    pending: Option<Pending>,
    blocks: Vec<Block>,
}
impl RunBlocks {
    fn apply(&mut self, event: RunEvent) {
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
                    ("call_tool", Some("ui.ask")) => {
                        choice(args).ok().map(|c| Pending::Choice(tool_call_key, c))
                    }
                    _ => None,
                };
            }
            RunEvent::ToolCallCompleted(result) => {
                if let Some(Pending::Comparison(id, c)) = self.pending.take()
                    && result.call_id == id
                    && result.value["kind"] == "ui_comparison"
                    && result.value["id"].as_str() == Some(&c.id)
                {
                    if let Some(Block::Comparison { comparison }) = self.blocks.iter_mut().find(
                        |b| matches!(b, Block::Comparison { comparison } if comparison.id == c.id),
                    ) {
                        *comparison = c;
                    } else {
                        self.blocks.push(Block::Comparison { comparison: c });
                    }
                }
            }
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
    runs: HashMap<RunId, RunBlocks>,
}

impl Cache {
    pub(crate) fn blocks(
        &mut self,
        store: &WorkspaceStore,
        chat: ChatId,
        run: &Value,
    ) -> Result<&[Block], JournalError> {
        if self.chat != Some(chat) {
            self.runs.clear();
            self.chat = Some(chat);
        }
        let Some(id) = run["run_id"].as_i64().map(RunId::from) else {
            return Ok(&[]);
        };
        if run["reply_deleted"] == true {
            return Ok(&[]);
        }
        let Some(first_sequence) = run["activity"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| matches!(a["tool"].as_str(), Some("ui.present" | "ui.ask")))
            .and_then(|a| a["sequence"].as_u64())
        else {
            return Ok(&[]);
        };
        // Before the first presentation, provider events have nothing to render.
        let state = self.runs.entry(id).or_insert_with(|| RunBlocks {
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
                state.apply(entry.event);
                state.through = entry.sequence;
            }
        }
        Ok(&state.blocks)
    }
}
