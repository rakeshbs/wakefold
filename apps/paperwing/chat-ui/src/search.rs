//! Paginated search of the conversations currently listed by the desktop.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const CHAT_BATCH: usize = 64;

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    /// These saved chats are visited in the order displayed by the client.
    pub chats: Vec<Uuid>,
    /// Exclusive run cursor for the first chat when continuing a long transcript.
    pub before_run: Option<i64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SearchPage {
    pub matches: Vec<SearchHit>,
    /// Start the next request at this chat and run boundary, if present.
    pub resume: Option<SearchCursor>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchCursor {
    pub chat_id: Uuid,
    pub before_run: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchHit {
    pub chat_id: Uuid,
    pub run_id: i64,
    pub source: Source,
    pub snippet: String,
    /// UTF-8 byte range of the matched text within the snippet.
    pub highlight: std::ops::Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    Prompt,
    Reply,
    Attachment { index: usize },
    Artifact { artifact_id: i64, revision: u64 },
}
