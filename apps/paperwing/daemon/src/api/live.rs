//! Server-owned live dashboards. The manifest is the commit point for each
//! refresh. Readers can keep using the previous revision during a refresh.
mod alerts;
mod schedule;
mod skill;

use std::collections::BTreeMap;
use std::path::{Path as Directory, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::fs;
use tokio::sync::{Mutex, OwnedMutexGuard};
use wakefold::{ChatId, Tool};
use wakefold_chat_ui::live::{
    Change, Dashboard, DashboardAlert, RefreshSchedule, Snapshot, SourceRun,
};
use wakefold_chat_ui::schedules::{Source, now};

use super::{ApiError, AppState, connections::Manager};
use crate::sandbox::Sandbox;
pub(crate) use skill::register;

type Result<T> = std::result::Result<T, ApiError>;
const MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "Dashboard or revision unavailable.");
const ACCESS: ApiError = ApiError(
    StatusCode::FORBIDDEN,
    "Source unavailable. Check the connection and read permissions.",
);
const READ: ApiError = ApiError(
    StatusCode::BAD_GATEWAY,
    "Source read failed. Check the account and query.",
);
const OUTPUT: ApiError = ApiError(
    StatusCode::UNPROCESSABLE_ENTITY,
    "Expected a nonempty JSON object matching the original dashboard fields.",
);
const MANIFEST: &str = "dashboard.json";
const HTML: &str = "dashboard.html";
const SCRIPT: &str = "refresh.py";

enum Trigger {
    Manual,
    Chat(SourceRun),
    Scheduled,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Binding {
    Connection {
        account: String,
        action: String,
    },
    Mcp {
        name: String,
        server: String,
        tool: String,
    },
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    dashboard: Dashboard,
    binding: Binding,
    input: Value,
    #[serde(default)]
    source_run: Option<SourceRun>,
    #[serde(default)]
    alerts: Vec<DashboardAlert>,
}

#[derive(Deserialize, Serialize)]
struct Revision {
    updated: i64,
    data: Value,
    #[serde(default)]
    run: Option<SourceRun>,
}

pub(crate) struct Dashboards {
    projects: super::projects::Projects,
    root: PathBuf,
    sandbox: Arc<Sandbox>,
    manager: Option<Arc<Manager>>,
    reads: BTreeMap<String, (Binding, Box<dyn Tool>)>,
    changed: tokio::sync::Notify,
    // A concurrent retry gets a conflict instead of queuing another read.
    locks: std::sync::Mutex<BTreeMap<ChatId, std::sync::Weak<Mutex<()>>>>,
}

impl Dashboards {
    pub(crate) fn new(
        state: &Directory,
        sandbox: Arc<Sandbox>,
        manager: Option<Arc<Manager>>,
        projects: super::projects::Projects,
    ) -> Self {
        Self {
            projects,
            root: state.join("live-dashboards"),
            sandbox,
            manager,
            reads: BTreeMap::new(),
            changed: Default::default(),
            locks: Default::default(),
        }
    }

    pub(crate) fn add_read(
        &mut self,
        name: String,
        server: String,
        tool: String,
        reader: Box<dyn Tool>,
    ) {
        self.reads
            .insert(name.clone(), (Binding::Mcp { name, server, tool }, reader));
    }

    fn acquire(&self, id: ChatId) -> Result<OwnedMutexGuard<()>> {
        let mut locks = self.locks.lock().map_err(ApiError::internal)?;
        locks.retain(|_, weak| weak.strong_count() > 0);
        let lock = locks
            .get(&id)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_default();
        locks.insert(id, Arc::downgrade(&lock));
        lock.try_lock_owned().map_err(|_| {
            ApiError(
                StatusCode::CONFLICT,
                "This dashboard is already refreshing.",
            )
        })
    }

    fn permits(&self, project: Option<ChatId>, binding: &Binding) -> bool {
        project.is_none_or(|id| {
            self.projects.get(id).is_ok_and(|p| match binding {
                Binding::Connection { account, action } => p.permits_action(account, action),
                Binding::Mcp { name, .. } => p.permits_tool(name),
            })
        })
    }

    async fn sources(&self, project: Option<ChatId>) -> Value {
        let mut options = Vec::new();
        for (binding, tool) in self.reads.values() {
            if !self.permits(project, binding) {
                continue;
            }
            let spec = tool.spec();
            options.push(json!({
                "source": binding, "description": spec.description, "parameters": spec.argument_schema
            }));
        }
        if let Some(manager) = &self.manager {
            match manager.report_sources().await {
                Ok(sources) => {
                    for source in sources.into_iter().filter(Source::known_read) {
                        if let Source::Connection {
                            account,
                            action,
                            label,
                        } = source
                        {
                            let source = Binding::Connection { account, action };
                            if !self.permits(project, &source) {
                                continue;
                            }
                            options.push(json!({"source":source, "account_label":label}));
                        }
                    }
                }
                Err(_) => return json!({"sources":options,"warning":"Connections is unavailable."}),
            }
        }
        json!({"sources":options})
    }

    async fn fetch(&self, binding: &Binding, input: &Value) -> Result<Value> {
        let value = match binding {
            Binding::Connection { account, action } => self
                .manager
                .as_ref()
                .ok_or(ACCESS)?
                .dashboard_read(account, action, input)
                .await
                .map_err(|_| ACCESS)?,
            Binding::Mcp { name, .. } => {
                let (_, reader) = self
                    .reads
                    .get(name)
                    .filter(|(saved, _)| saved == binding)
                    .ok_or(ACCESS)?;
                reader.call(input).await.map_err(|_| READ)?
            }
        };
        if value.is_null()
            || value["isError"] == true
            || value["ok"] == false
            || !value["error"].is_null()
        {
            return Err(READ);
        }
        if serde_json::to_vec(&value)
            .map_err(ApiError::internal)?
            .len()
            > crate::package::LIMIT
        {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Source exceeds 4 MiB. Narrow the query.",
            ));
        }
        Ok(value)
    }

    async fn run(&self, manifest: &Manifest, script: &str) -> Result<Revision> {
        if !self.permits(
            self.projects.owner(manifest.dashboard.chat)?,
            &manifest.binding,
        ) {
            return Err(ACCESS);
        }
        let input = self.fetch(&manifest.binding, &manifest.input).await?;
        let data = self.sandbox.transform(script, &input).await.map_err(|_| {
            ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Python refresh failed. Check the sandbox, script and source format.",
            )
        })?;
        if data.as_object().is_none_or(|obj| obj.is_empty()) {
            return Err(OUTPUT);
        }
        Ok(Revision {
            updated: now(),
            data,
            run: None,
        })
    }

    async fn manifests(&self) -> Result<Vec<Manifest>> {
        let mut entries = match fs::read_dir(&self.root).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(ApiError::internal(e)),
        };
        let mut list = Vec::new();
        while let Some(entry) = entries.next_entry().await.map_err(ApiError::internal)? {
            if entry
                .file_name()
                .to_string_lossy()
                .parse::<ChatId>()
                .is_err()
            {
                continue;
            }
            match read::<Manifest>(&entry.path().join(MANIFEST)).await {
                Ok(manifest) => list.push(manifest),
                Err(error) => {
                    tracing::warn!(?error, path = ?entry.path(), "skipping unreadable dashboard")
                }
            }
        }
        Ok(list)
    }

    async fn list(&self) -> Result<Vec<Dashboard>> {
        let mut list: Vec<_> = self
            .manifests()
            .await?
            .into_iter()
            .map(|m| m.dashboard)
            .collect();
        list.sort_by_key(|d| (std::cmp::Reverse(d.updated), d.id));
        Ok(list)
    }

    async fn create(
        &self,
        mut manifest: Manifest,
        html: String,
        script: String,
    ) -> Result<Dashboard> {
        let id = manifest.dashboard.id;
        let guard = self.acquire(id)?;
        let dir = self.root.join(id.to_string());
        if fs::try_exists(&dir).await.map_err(ApiError::internal)? {
            return Ok(read::<Manifest>(&dir.join(MANIFEST)).await?.dashboard);
        }
        let first = self.run(&manifest, &script).await?;
        manifest.dashboard.updated = first.updated;
        let dashboard = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let parent = dir.parent().ok_or(MISSING)?;
            std::fs::create_dir_all(parent).map_err(ApiError::internal)?;
            let stage = tempfile::tempdir_in(parent).map_err(ApiError::internal)?;
            let path = stage.path();
            std::fs::write(path.join(HTML), html).map_err(ApiError::internal)?;
            std::fs::write(path.join(SCRIPT), script).map_err(ApiError::internal)?;
            save(path, "1.json", &first)?;
            save(path, MANIFEST, &manifest)?;
            std::fs::rename(path, dir).map_err(ApiError::internal)?;
            Ok::<_, ApiError>(manifest.dashboard)
        })
        .await
        .map_err(ApiError::internal)??;
        if dashboard.schedule.is_some() {
            self.changed.notify_one();
        }
        Ok(dashboard)
    }

    async fn refresh(&self, id: ChatId, trigger: Trigger) -> Result<Dashboard> {
        let guard = self.acquire(id)?;
        let path = self.root.join(id.to_string());
        let mut manifest: Manifest = read(&path.join(MANIFEST)).await?;
        // A pause, replacement or another refresh may have won the lock
        // since the clock listed this dashboard.
        let started = now();
        if matches!(trigger, Trigger::Scheduled)
            && manifest
                .dashboard
                .schedule
                .as_ref()
                .and_then(RefreshSchedule::due)
                .is_none_or(|due| due > started)
        {
            return Ok(manifest.dashboard);
        }
        let result = async {
            let script = fs::read_to_string(path.join(SCRIPT))
                .await
                .map_err(ApiError::internal)?;
            let mut next = self.run(&manifest, &script).await?;
            if let Trigger::Chat(run) = trigger {
                next.run = Some(run);
            }
            let prior: Revision =
                read(&path.join(format!("{}.json", manifest.dashboard.revision))).await?;
            if !compatible(&prior.data, &next.data) {
                return Err(OUTPUT);
            }
            Ok((next, prior))
        }
        .await;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let dashboard = &mut manifest.dashboard;
            // Record the attempt and the next due time in the same commit
            // as the data or error. Manual refreshes leave the timer intact.
            if matches!(trigger, Trigger::Scheduled)
                && let Some(schedule) = &mut dashboard.schedule
            {
                schedule.last_attempt = Some(started);
                schedule.advance(now().max(started));
            }
            match result {
                Ok((next, prior)) => {
                    dashboard.revision += 1;
                    dashboard.updated = next.updated;
                    dashboard.error = None;
                    save(&path, &format!("{}.json", dashboard.revision), &next)?;
                    alerts::record(dashboard, &prior.data, &next.data, &mut manifest.alerts);
                }
                Err(error) => {
                    dashboard.error = Some(error.1.into());
                    save(&path, MANIFEST, &manifest)?;
                    return Err(error);
                }
            }
            save(&path, MANIFEST, &manifest)?;
            Ok(manifest.dashboard)
        })
        .await
        .map_err(ApiError::internal)?
    }

    async fn snapshot(&self, id: ChatId, revision: Option<u64>) -> Result<Snapshot> {
        let dir = self.root.join(id.to_string());
        let manifest: Manifest = read(&dir.join(MANIFEST)).await?;
        let latest = manifest.dashboard.revision;
        let revision = revision.unwrap_or(latest);
        if !(1..=latest).contains(&revision) {
            return Err(MISSING);
        }
        let data: Revision = read(&dir.join(format!("{revision}.json"))).await?;
        let previous = if revision > 1 {
            read::<Revision>(&dir.join(format!("{}.json", revision - 1)))
                .await
                .ok()
        } else {
            None
        };
        let summary = if revision == 1 || previous.is_some() {
            Some(alerts::summary(
                &data.data,
                previous.as_ref().map(|r| &r.data),
            ))
        } else {
            None
        };
        Ok(Snapshot {
            source_run: data.run.or(manifest.source_run),
            summary,
            revision,
            updated: data.updated,
            html: fs::read_to_string(dir.join(HTML))
                .await
                .map_err(ApiError::internal)?,
            input: data.data.to_string(),
        })
    }
}

fn compatible(before: &Value, after: &Value) -> bool {
    let (Some(old), Some(new)) = (before.as_object(), after.as_object()) else {
        return false;
    };
    old.len() == new.len()
        && old.iter().all(|(key, value)| {
            new.get(key)
                .is_some_and(|v| std::mem::discriminant(value) == std::mem::discriminant(v))
        })
}

fn save(dir: &Directory, name: &str, value: &impl Serialize) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(ApiError::internal)?;
    serde_json::to_writer(&mut file, value).map_err(ApiError::internal)?;
    file.as_file().sync_all().map_err(ApiError::internal)?;
    file.persist(dir.join(name)).map_err(ApiError::internal)?;
    Ok(())
}

async fn read<T: DeserializeOwned>(path: &Directory) -> Result<T> {
    let bytes = fs::read(path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            MISSING
        } else {
            ApiError::internal(e)
        }
    })?;
    serde_json::from_slice(&bytes).map_err(ApiError::internal)
}

#[derive(Deserialize)]
struct Version {
    revision: Option<u64>,
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/live-dashboards", get(list))
        .route("/dashboard-alerts", get(alerts::inbox))
        .route("/live-dashboards/{id}/alerts", post(alerts::update))
        .route(
            "/live-dashboards/{id}/alerts/{alert}/dismiss",
            post(alerts::dismiss),
        )
        .route("/live-dashboards/{id}", get(snapshot))
        .route("/live-dashboards/{id}/refresh", post(refresh))
        .route("/live-dashboards/{id}/schedule", post(schedule::update))
}

async fn list(State(state): State<AppState>) -> Result<Json<Vec<Dashboard>>> {
    Ok(Json(state.live.ok_or(MISSING)?.list().await?))
}

async fn snapshot(
    State(state): State<AppState>,
    Path(id): Path<ChatId>,
    Query(version): Query<Version>,
) -> Result<Json<Snapshot>> {
    Ok(Json(
        state
            .live
            .ok_or(MISSING)?
            .snapshot(id, version.revision)
            .await?,
    ))
}

async fn refresh(State(state): State<AppState>, Path(id): Path<ChatId>) -> Result<Json<Dashboard>> {
    Ok(Json(
        state
            .live
            .ok_or(MISSING)?
            .refresh(id, Trigger::Manual)
            .await?,
    ))
}

#[test]
fn compatible_data_preserves_the_view_contract() {
    let prior = json!({"total":45, "rows":[{"value":45}]});
    assert!(compatible(&prior, &json!({"rows":[], "total":0.0})));
    for invalid in [
        json!({"total":45}),
        json!({"items":[], "total":45}),
        json!({"rows":[], "total":"45"}),
        json!({"rows":[], "total":45, "new":true}),
        Value::Null,
    ] {
        assert!(!compatible(&prior, &invalid));
    }
}
