//! Keep the schedule in the dashboard manifest so each successful publication
//! and the corresponding clock advance have a single commit point.
use super::*;
use futures_util::{StreamExt, stream};
use std::time::Duration;
use wakefold::CancellationToken;

const INACTIVE: ApiError = ApiError(
    StatusCode::CONFLICT,
    "This dashboard has no active schedule.",
);

fn apply(board: &mut Dashboard, change: Change, time: i64) -> Result<()> {
    match change {
        Change::Set { timing } => {
            board.schedule = Some(
                RefreshSchedule::new(timing, time)
                    .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?,
            );
        }
        Change::Remove => board.schedule = None,
        Change::Pause | Change::Resume => {
            let schedule = board
                .schedule
                .as_mut()
                .filter(|s| s.next.is_some())
                .ok_or(INACTIVE)?;
            if matches!(change, Change::Pause) {
                schedule.paused = true;
            } else if schedule.paused {
                schedule.advance(time);
                schedule.paused = false;
            }
        }
    }
    Ok(())
}

impl Dashboards {
    pub(super) async fn schedule(
        &self,
        id: ChatId,
        title: Option<&str>,
        change: Change,
    ) -> Result<Dashboard> {
        let guard = self.acquire(id)?;
        let dir = self.root.join(id.to_string());
        let mut manifest: Manifest = read(&dir.join(MANIFEST)).await?;
        if title.is_some_and(|name| name != manifest.dashboard.title) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Dashboard title does not match. Check dashboard.list.",
            ));
        }
        apply(&mut manifest.dashboard, change, now())?;
        self.persist_edit(guard, dir, manifest).await
    }

    pub(super) async fn persist_edit(
        &self,
        guard: OwnedMutexGuard<()>,
        dir: PathBuf,
        manifest: Manifest,
    ) -> Result<Dashboard> {
        let board = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            save(&dir, MANIFEST, &manifest)?;
            Ok::<_, ApiError>(manifest.dashboard)
        })
        .await
        .map_err(ApiError::internal)??;
        self.changed.notify_one();
        Ok(board)
    }

    pub(crate) async fn clock(&self, stop: &CancellationToken, concurrency: usize) {
        loop {
            // A deadline can change while reloading or running a batch. Notify
            // keeps a permit for the next wait. Recheck wall time after sleep.
            let delay = tokio::select! {
                _ = stop.cancelled() => return,
                result = self.tick(concurrency) => match result {
                    Ok(seconds) => seconds,
                    Err(error) => {
                        tracing::warn!(?error, "could not load dashboard schedules");
                        30
                    }
                }
            };
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = self.changed.notified() => (),
                _ = tokio::time::sleep(Duration::from_secs(delay)) => (),
            }
        }
    }

    async fn tick(&self, concurrency: usize) -> Result<u64> {
        let boards = self.list().await?;
        let time = now();
        let mut ready = Vec::new();
        let mut delay = 60;
        for board in boards {
            if let Some(due) = board.schedule.as_ref().and_then(RefreshSchedule::due) {
                if due <= time {
                    ready.push(board.id);
                } else {
                    delay = delay.min(due.abs_diff(time));
                }
            }
        }
        if ready.is_empty() {
            return Ok(delay);
        }
        stream::iter(ready)
            .for_each_concurrent(concurrency, |id| async move {
                if let Err(error) = self.refresh(id, Trigger::Scheduled).await
                    && error.0 != StatusCode::CONFLICT
                {
                    tracing::warn!(%id, ?error, "scheduled dashboard refresh failed");
                }
            })
            .await;
        // Recalculate after a slow batch. Busy dashboards stay due.
        Ok(1)
    }
}

pub(super) async fn update(
    State(state): State<AppState>,
    Path(id): Path<ChatId>,
    Json(change): Json<Change>,
) -> Result<Json<Dashboard>> {
    Ok(Json(
        state
            .live
            .ok_or(MISSING)?
            .schedule(id, None, change)
            .await?,
    ))
}

#[test]
fn pause_skips_missed_reads_and_does_not_delete_history() {
    // Phase 1 manifests have no schedule field.
    let mut board: Dashboard = serde_json::from_value(json!({
        "id": ChatId::new_v4(), "chat":ChatId::new_v4(), "title":"Tickets",
        "source":"inventory", "revision":4, "updated":75, "error":null
    }))
    .unwrap();
    assert!(board.schedule.is_none());
    assert!(apply(&mut board, Change::Pause, 100).is_err());
    assert!(
        Change::deserialize(json!({"action":"set","timing":{"kind":"interval","minutes":0}}))
            .is_err()
    );
    let set = Change::deserialize(json!({"action":"set","timing":{"kind":"interval","minutes":2}}))
        .unwrap();
    apply(&mut board, set, 100).unwrap();
    apply(&mut board, Change::Pause, 106).unwrap();
    assert_eq!(board.schedule.as_ref().unwrap().due(), None);
    apply(&mut board, Change::Resume, 470).unwrap();
    assert_eq!(board.schedule.as_ref().unwrap().due(), Some(580));
    apply(&mut board, Change::Remove, 500).unwrap();
    assert!(board.schedule.is_none());
    assert_eq!(board.revision, 4);
}
