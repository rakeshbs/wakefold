//! Membership changes run on the same writer as turn admission and the report clock.
use super::*;
use wakefold::RunStatus;
use wakefold_chat_ui::projects::Change;

pub(super) async fn change(
    State(s): State<AppState>,
    Json(change): Json<Change>,
) -> Result<StatusCode> {
    let schedules = s.schedules.clone();
    s.write(move |store| {
        let book = &schedules.projects;
        match change {
            Change::Move { chat, from, to } => {
                if from == Some(to) || store.chat_is_deleted(chat).map_err(ApiError::internal)? {
                    return Err(STALE);
                }
                if schedules
                    .entries
                    .lock()
                    .map_err(ApiError::internal)?
                    .iter()
                    .any(|s| s.history.iter().any(|run| run.chat == chat))
                {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "Scheduled reports stay in their original project.",
                    ));
                }
                let runs = store.chat_run_summaries(chat).map_err(ApiError::internal)?;
                if runs.iter().any(|r| {
                    !matches!(
                        r.status,
                        RunStatus::Completed | RunStatus::Failed | RunStatus::Stopped
                    )
                }) {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "Finish the chat and any pending approvals before moving it.",
                    ));
                }
                if runs.is_empty() {
                    let mut before = None;
                    loop {
                        let page = store
                            .saved_chats(before, PAGE_SIZE)
                            .map_err(ApiError::internal)?;
                        if page.iter().any(|c| c.chat_id == chat) {
                            break;
                        }
                        if page.len() < PAGE_SIZE.get() {
                            return Err(STALE);
                        }
                        before = page.last().map(|c| c.root_agent_id);
                    }
                }
                let mut catalog = book.lock()?;
                let mut next = catalog.items.clone();
                let owner = next.iter().position(|p| p.chats.contains(&chat));
                if owner.map(|i| next[i].id) != from {
                    return Err(STALE);
                }
                if let Some(index) = owner {
                    next[index].chats.remove(&chat);
                    next[index..].rotate_left(1);
                }
                let index = next
                    .iter()
                    .position(|p| p.id == to && !p.archived)
                    .ok_or(STALE)?;
                next[index].chats.insert(chat);
                next[index..].rotate_left(1);
                book.publish(&mut catalog, next)?;
            }
            Change::Delete { id, revision } => {
                if schedules
                    .entries
                    .lock()
                    .map_err(ApiError::internal)?
                    .iter()
                    .any(|s| s.spec.project == Some(id) && (s.next.is_some() || s.busy()))
                {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "Finish or cancel project schedules before deleting.",
                    ));
                }
                let mut catalog = book.lock()?;
                let p = catalog.items.iter().find(|p| p.id == id).ok_or(UNKNOWN)?;
                if p.revision != revision {
                    return Err(STALE);
                }
                for chat in &p.chats {
                    if !store.chat_is_deleted(*chat).map_err(ApiError::internal)? {
                        return Err(ApiError(
                            StatusCode::CONFLICT,
                            "Move or delete the remaining chats first, or archive this project.",
                        ));
                    }
                }
                let mut next = catalog.items.clone();
                next.retain(|p| p.id != id);
                book.publish(&mut catalog, next)?;
                if let Err(e) = std::fs::remove_dir_all(book.library(id))
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(%e,"Could not remove retired project files");
                }
            }
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}
