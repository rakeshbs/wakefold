//! Project membership changes are serialized by the daemon.
use crate::{schedules::Source, search};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub id: Uuid,
    pub revision: u64,
    pub name: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub color: Color,
    #[serde(default)]
    pub icon: Symbol,
    pub instructions: String,
    pub facts: BTreeMap<String, String>,
    pub sources: Vec<Source>,
    #[serde(default)]
    pub chats: BTreeSet<Uuid>,
    #[serde(default)]
    pub shared: Vec<SharedFile>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Color {
    #[default]
    Auto,
    Accent,
    Blue,
    Purple,
    Coral,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Symbol {
    #[default]
    Folder,
    Chart,
    Calendar,
    Book,
    Chat,
    Code,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Move {
        chat: Uuid,
        from: Option<Uuid>,
        to: Uuid,
    },
    Delete {
        id: Uuid,
        revision: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFile {
    pub folder: String,
    pub name: String,
    pub versions: Vec<FileVersion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileVersion {
    pub id: Uuid,
    pub size_bytes: u64,
    pub uploaded_at: i64,
}

impl Project {
    pub fn permits(&self, source: &Source) -> bool {
        match source {
            Source::Prompt => true,
            Source::Tool { name } => self.permits_tool(name),
            Source::Connection {
                account, action, ..
            } => self.permits_action(account, action),
        }
    }

    pub fn permits_tool(&self, tool: &str) -> bool {
        self.sources
            .iter()
            .any(|s| matches!(s, Source::Tool { name } if name == tool))
    }

    pub fn permits_action(&self, id: &str, operation: &str) -> bool {
        self.sources.iter().any(|s| matches!(s, Source::Connection {account,action,..} if account==id && action==operation))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FileLink {
    pub chat: Uuid,
    pub run: i64,
    pub name: String,
    pub source: search::Source,
}
