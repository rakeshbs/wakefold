//! Project membership is assigned by the daemon and stays with the chat.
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
    pub instructions: String,
    pub facts: BTreeMap<String, String>,
    pub sources: Vec<Source>,
    #[serde(default)]
    pub chats: BTreeSet<Uuid>,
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
