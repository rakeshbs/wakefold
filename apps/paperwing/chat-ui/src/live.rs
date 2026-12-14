//! Server-owned dashboards. Only the display snapshot travels to Home.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Dashboard {
    pub id: Uuid,
    pub chat: Uuid,
    pub title: String,
    pub source: String,
    pub revision: u64,
    pub updated: i64,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub revision: u64,
    pub updated: i64,
    pub html: String,
    pub input: String,
}
