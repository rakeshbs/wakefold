//! Current model drafts, kept for clients reconnecting to a running daemon.
mod openui;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wakefold::{ModelUpdate, RunId};
use wakefold_chat_ui::ReplyDraft;

const MAX_DRAFT_BYTES: usize = 128 * 1024;

#[derive(Clone, Default)]
pub(crate) struct ReplyStreams(Arc<Mutex<HashMap<RunId, ReplyDraft>>>);

impl ReplyStreams {
    pub(crate) fn draft(&self, run: RunId, through: u64) -> Option<ReplyDraft> {
        let drafts = self.0.lock().ok()?;
        drafts
            .get(&run)
            .filter(|draft| draft.request_sequence <= through)
            .cloned()
    }

    pub(crate) fn publish(&self, run: RunId) -> impl FnMut(u64, ModelUpdate<'_>) + Send + use<> {
        let mut publisher = Publisher {
            streams: self.clone(),
            run,
            published: false,
            request_sequence: 0,
            calls: HashMap::new(),
        };
        move |sequence, update| publisher.append(sequence, update)
    }
}

struct Publisher {
    streams: ReplyStreams,
    run: RunId,
    published: bool,
    request_sequence: u64,
    calls: HashMap<String, openui::Arguments>,
}

impl Publisher {
    fn append(&mut self, request_sequence: u64, update: ModelUpdate<'_>) {
        if self.request_sequence != request_sequence {
            self.request_sequence = request_sequence;
            self.calls.clear();
        }
        match update {
            ModelUpdate::Text(text) if !text.is_empty() => {
                self.write(|draft| append_text(&mut draft.text, text))
            }
            ModelUpdate::Commentary(text) if !text.is_empty() => {
                self.write(|draft| append_text(&mut draft.commentary, text))
            }
            ModelUpdate::ToolArguments {
                call_id,
                tool: "call_tool",
                delta,
            } => {
                // Bound the number of incomplete calls held for one turn.
                if self.calls.len() >= 8 && !self.calls.contains_key(call_id) {
                    return;
                }
                let call = self.calls.entry(call_id.to_owned()).or_default();
                if let Some(preview) = call.append(call_id, delta) {
                    self.write(|draft| {
                        if let Some(old) = draft
                            .openui
                            .iter_mut()
                            .find(|old| old.call_id == preview.call_id)
                        {
                            *old = preview;
                        } else {
                            draft.openui.push(preview);
                        }
                    });
                }
            }
            ModelUpdate::Reset => {
                let had_calls = !self.calls.is_empty();
                self.calls.clear();
                if had_calls {
                    self.write(|draft| draft.openui.clear());
                }
            }
            _ => {}
        }
    }

    fn write(&mut self, update: impl FnOnce(&mut ReplyDraft)) {
        let Ok(mut drafts) = self.streams.0.lock() else {
            return;
        };
        let draft = drafts.entry(self.run).or_default();
        if draft.request_sequence != self.request_sequence {
            *draft = ReplyDraft {
                request_sequence: self.request_sequence,
                ..Default::default()
            };
        }
        update(draft);
        self.published = true;
    }
}

fn append_text(target: &mut String, text: &str) {
    let count = text.floor_char_boundary(MAX_DRAFT_BYTES - target.len());
    target.push_str(&text[..count]);
}

impl Drop for Publisher {
    fn drop(&mut self) {
        if self.published
            && let Ok(mut drafts) = self.streams.0.lock()
        {
            drafts.remove(&self.run);
        }
    }
}
