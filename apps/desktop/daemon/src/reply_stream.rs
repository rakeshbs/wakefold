//! Current model drafts, kept for clients reconnecting to a running daemon.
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
        };
        move |sequence, update| publisher.append(sequence, update)
    }
}

struct Publisher {
    streams: ReplyStreams,
    run: RunId,
    published: bool,
}

impl Publisher {
    fn append(&mut self, request_sequence: u64, update: ModelUpdate<'_>) {
        let (text, commentary) = match update {
            ModelUpdate::Text(text) => (text, false),
            ModelUpdate::Commentary(text) => (text, true),
            _ => return,
        };
        if text.is_empty() {
            return;
        }
        let Ok(mut drafts) = self.streams.0.lock() else {
            return;
        };
        let draft = drafts.entry(self.run).or_default();
        if draft.request_sequence != request_sequence {
            *draft = ReplyDraft {
                request_sequence,
                ..Default::default()
            };
        }
        let target = if commentary {
            &mut draft.commentary
        } else {
            &mut draft.text
        };
        let count = text.floor_char_boundary(MAX_DRAFT_BYTES - target.len());
        target.push_str(&text[..count]);
        self.published = true;
    }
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
