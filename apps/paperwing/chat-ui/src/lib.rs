//! The desktop app's wire types for native components in a chat turn.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
mod attachments;
pub mod live;
pub mod projects;
pub mod schedules;
pub mod search;
pub use attachments::{Attachment, AttachmentLimits, UPLOAD_CHUNK, UploadFile};

/// Current unsaved output for the model request at this journal sequence.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyDraft {
    pub request_sequence: u64,
    pub text: String,
    pub commentary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub openui: Vec<OpenUiDraft>,
}

/// A read-only OpenUI preview associated with its source tool call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenUiDraft {
    pub call_id: String,
    pub id: String,
    pub program: String,
}

/// Optional live frame on a run's event socket. An empty draft clears the preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveReply {
    pub run_id: i64,
    pub live_reply: Option<ReplyDraft>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Comparison {
    /// Stable within this run. Reuse the ID to update this comparison in place.
    pub id: String,
    pub title: String,
    /// Option names in display order.
    pub columns: Vec<String>,
    /// Each row compares the options on one criterion, in column order.
    pub rows: Vec<ComparisonRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComparisonRow {
    pub criterion: String,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub question: String,
    /// Two to twelve distinct options. Return values are keyed by option ID.
    pub options: Vec<ChoiceOption>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChoiceOption {
    pub id: String,
    pub label: String,
}

/// A saved OpenUI Lang reply with a text alternative.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenUi {
    /// Stable within this run. Reuse the ID to replace the reply in place.
    pub id: String,
    /// A complete OpenUI Lang program for Paperwing's chat component library.
    pub program: String,
    /// A Markdown summary containing the information needed to read the reply.
    pub fallback: String,
}

impl OpenUi {
    pub const MAX_PROGRAM_BYTES: usize = 32 * 1024;

    pub fn valid_id(id: &str) -> bool {
        identifier(id)
    }

    /// Check the bounds of the reply payload.
    ///
    /// # Errors
    ///
    /// Returns an explanation when an ID, program, or fallback is missing or oversized.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !Self::valid_id(&self.id) {
            return Err("Supply a stable alphanumeric, dash or underscore ID");
        }
        if self.program.trim().is_empty() || self.program.len() > Self::MAX_PROGRAM_BYTES {
            return Err("Supply an OpenUI Lang program of at most 32 KiB");
        }
        if self.fallback.trim().is_empty() || self.fallback.len() > 8192 {
            return Err("Supply a Markdown fallback of at most 8 KiB");
        }
        Ok(())
    }
}

fn identifier(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
fn text(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 512
}
impl Comparison {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !identifier(&self.id) || !text(&self.title) {
            return Err("Supply a short title and a stable alphanumeric, dash or underscore ID");
        }
        if !(2..=6).contains(&self.columns.len()) || !self.columns.iter().all(|s| text(s)) {
            return Err("Supply two to six labeled option columns");
        }
        if self.rows.len() > 40
            || !self.rows.iter().all(|r| {
                text(&r.criterion)
                    && r.values.len() == self.columns.len()
                    && r.values.iter().all(|s| text(s))
            })
        {
            return Err("Supply at most 40 criteria with one short value per option in each row");
        }
        Ok(())
    }
}
impl Choice {
    pub fn validate(&self) -> Result<(), &'static str> {
        let mut ids = BTreeSet::new();
        if !text(&self.question)
            || !(2..=12).contains(&self.options.len())
            || !self
                .options
                .iter()
                .all(|o| identifier(&o.id) && text(&o.label) && ids.insert(&o.id))
        {
            return Err(
                "Supply a question and two to twelve labeled options with distinct short IDs",
            );
        }
        Ok(())
    }
}

/// The daemon supplies a choice's wait identity and confirmed selection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Block {
    Comparison {
        comparison: Comparison,
    },
    OpenUi {
        reply: OpenUi,
    },
    Choice {
        wait_id: String,
        choice: Choice,
        selected: Option<String>,
    },
}
