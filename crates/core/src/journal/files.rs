//! Immutable JSON bodies. Only the SQLite row makes a body visible to readers.

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{JournalError, RunEvent};
use crate::{ModelResponse, ModelTurn, WorkspaceError};

// A few SQLite pages are cheaper than creating and syncing a separate file.
// Compaction checkpoints always form independent recovery boundaries.
const INLINE_BYTES: usize = 16 * 1024;
const DIRECTORY: &str = "conversation-files";
const LOCK: &str = "conversation.lock";
const TEMP_PREFIX: &str = ".wakefold-pending-";

// A cleanup pass must never follow a link into another directory.
fn directory(state: &Path) -> io::Result<PathBuf> {
    let dir = state.join(DIRECTORY);
    if !fs::symlink_metadata(&dir)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid conversation directory",
        ));
    }
    Ok(dir)
}

/// A shared lock protects old WAL snapshots, including across processes. The
/// first writable opener can reclaim bodies from rolled-back writes and deleted
/// chats only when no store or replay can still see a reference to them.
pub(crate) fn open(state: &Path, db: &Connection) -> Result<File, WorkspaceError> {
    let guard = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join(LOCK))?;
    match guard.try_lock() {
        Ok(()) => {
            reclaim(state, db)?;
            guard.unlock()?;
        }
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    guard.lock_shared()?;
    Ok(guard)
}

pub(crate) fn reader(state: &Path) -> io::Result<File> {
    let guard = File::open(state.join(LOCK))?;
    guard.lock_shared()?;
    Ok(guard)
}

fn reclaim(state: &Path, db: &Connection) -> Result<(), WorkspaceError> {
    let entries = match directory(state).and_then(fs::read_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let snapshot = db.unchecked_transaction()?;
    let mut lookup = snapshot
        .prepare("SELECT 1 FROM run_events WHERE json_extract(event_json,'$.file')=?1 LIMIT 1")?;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let obsolete = if let Some(key) = name.strip_suffix(".json").filter(|key| valid_key(key)) {
            lookup.query_row([key], |_| Ok(())).optional()?.is_none()
                && digest(&fs::read(entry.path())?) == key
        } else {
            name.starts_with(TEMP_PREFIX)
        };
        if obsolete {
            fs::remove_file(entry.path())?;
        }
    }
    drop(lookup);
    snapshot.commit()?;
    Ok(())
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn publish(state: &Path, body: &[u8]) -> io::Result<String> {
    fs::create_dir_all(state.join(DIRECTORY))?;
    let dir = directory(state)?;
    let key = digest(body);
    let path = dir.join(format!("{key}.json"));
    // SQLite serializes publishers. A previous attempt may have died between
    // linking the file and committing its row, so verify reused bytes as well.
    if path.try_exists()? {
        if !fs::symlink_metadata(&path)?.is_file() || fs::read(&path)? != body {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "conversation body hash mismatch",
            ));
        }
    } else {
        let mut temp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(&dir)?;
        temp.write_all(body)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&path).map_err(|error| error.error)?;
    }
    #[cfg(unix)]
    {
        File::open(&dir)?.sync_all()?;
        File::open(state)?.sync_all()?;
    }
    Ok(key)
}

pub(crate) fn progress(turn: &ModelTurn) -> Option<&str> {
    turn.progress
        .as_deref()
        .or(match &turn.response {
            ModelResponse::Progress(text) => Some(text.as_str()),
            ModelResponse::ToolCalls { text, .. } => text.as_deref(),
            ModelResponse::Final(_) => None,
        })
        .filter(|text| !text.is_empty())
}

pub(super) fn encode(state: &Path, event: &RunEvent) -> Result<String, JournalError> {
    let json = serde_json::to_string(event)?;
    if json.len() <= INLINE_BYTES && !matches!(event, RunEvent::TranscriptCompacted(_)) {
        return Ok(json);
    }
    // Wait definitions are coordination records read inside delivery transactions.
    if matches!(event, RunEvent::WaitStarted(_)) {
        return Ok(json);
    }
    #[derive(Deserialize)]
    struct Header<'a> {
        kind: &'a str,
    }
    let kind = serde_json::from_str::<Header<'_>>(&json)?.kind;
    let key = publish(state, json.as_bytes()).map_err(JournalError::PayloadIo)?;
    let mut row = json!({"kind":kind, "file":key});
    // Index only fields used by the chat list and activity query. Full text is
    // loaded on demand, never substituted with a truncated model response.
    match event {
        RunEvent::RunStarted(prompt) => {
            row["preview"] = Value::String(prompt.chars().take(96).collect())
        }
        RunEvent::ModelCallCompleted(turn) if progress(turn).is_some() => {
            row["has_progress"] = Value::Bool(true)
        }
        RunEvent::ToolCallPrepared { call, .. } => {
            let name = if call.name == "call_tool" {
                call.arguments
                    .get("tool_name")
                    .or_else(|| call.arguments.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(&call.name)
            } else {
                &call.name
            };
            row["data"] = json!({"call":{"name":name}});
        }
        RunEvent::ToolCallCompleted(result) => {
            if let Some(id) = result.value.get("run_id").and_then(Value::as_i64) {
                row["data"] = json!({"value":{"run_id":id}});
            }
        }
        _ => {}
    }
    Ok(serde_json::to_string(&row)?)
}

pub(crate) fn load(state: &Path, key: &str) -> Result<RunEvent, JournalError> {
    if !valid_key(key) {
        return Err(JournalError::InvalidPayload);
    }
    let path = directory(state)
        .map_err(JournalError::PayloadIo)?
        .join(format!("{key}.json"));
    if !fs::symlink_metadata(&path)
        .map_err(JournalError::PayloadIo)?
        .is_file()
    {
        return Err(JournalError::InvalidPayload);
    }
    let bytes = fs::read(path).map_err(JournalError::PayloadIo)?;
    if digest(&bytes) != key {
        return Err(JournalError::InvalidPayload);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn decode(state: &Path, raw: &str) -> Result<RunEvent, JournalError> {
    #[derive(Deserialize)]
    struct Reference<'a> {
        file: Option<&'a str>,
    }
    if raw.contains(r#""file""#)
        && let Some(key) = serde_json::from_str::<Reference<'_>>(raw)?.file
    {
        return load(state, key);
    }
    Ok(serde_json::from_str(raw)?)
}
