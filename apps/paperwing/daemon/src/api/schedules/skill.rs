//! Chat tools for the same calendar and writer used by the desktop controls.
use std::sync::Arc;

use async_trait::async_trait;
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wakefold::{
    ChatId, ChatTimeZone, Tool, ToolContext, ToolError, ToolRecovery, ToolSpec, WorkspaceWriter,
};
use wakefold_chat_ui::schedules::{
    Action, Command, CreateSchedule, ManageSchedule, Schedule, Spec, Status, local_time, now,
};

use super::{ApiError, Schedules, StatusCode, connections::Manager};
use crate::config::RegisteredSkill;

pub(crate) const NAME: &str = "schedules";
pub(crate) const INSTRUCTIONS: &str = include_str!("../../../skills/schedules/SKILL.md");

pub(crate) fn skill(
    book: Schedules,
    writer: WorkspaceWriter,
    manager: Option<Arc<Manager>>,
) -> RegisteredSkill {
    RegisteredSkill {
        description: "Schedule a prompt for later or on a daily or weekly schedule. Find, run, pause, resume or cancel Paperwing reports.".into(),
        tools: vec![
            Box::new(Sources {book: book.clone(), manager: manager.clone()}),
            Box::new(List(book.clone())),
            Box::new(Create {book: book.clone(), writer: writer.clone(), manager}),
            Box::new(Manage {book, writer}),
        ],
    }
}

const PAGE: usize = 20;

fn invalid(error: serde_json::Error) -> Value {
    json!({"error":format!("Invalid schedule arguments. {error}")})
}

fn failure_tool(error: ApiError) -> ToolError {
    ToolError::new(error.1)
}

fn failure(error: ApiError) -> Value {
    json!({"error":error.1})
}

// The journal supplies the same key if an approved tool is replayed after a
// crash. Neither an ID nor a manual request key is chosen by the model.
fn request_id(context: &ToolContext) -> Result<ChatId, ToolError> {
    let key = context
        .tool_call_key()
        .ok_or_else(|| ToolError::new("Scheduling requires a journaled chat."))?;
    let digest = Sha256::digest(key.as_bytes());
    let mut id = [0_u8; 16];
    id.copy_from_slice(&digest[..16]);
    Ok(ChatId::from_bytes(id))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SourceQuery {
    /// IANA time zone in which to resolve relative dates and times.
    zone: String,
    /// Optional literal substring of an account label or action.
    query: Option<String>,
    #[serde(default)]
    offset: usize,
}

struct Sources {
    book: Schedules,
    manager: Option<Arc<Manager>>,
}

#[async_trait]
impl Tool for Sources {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("sources","Check the time and find available report sources on this server. Copy a returned source into create.", schema_for!(SourceQuery).to_value())
            .with_recovery(ToolRecovery::RetryAfterCrash)
    }

    async fn call(&self, args: &Value) -> Result<Value, ToolError> {
        self.call_with_context(ToolContext::default(), args).await
    }
    async fn call_with_context(
        &self,
        context: ToolContext,
        args: &Value,
    ) -> Result<Value, ToolError> {
        let project = self.book.projects.scope(&context).map_err(failure_tool)?;
        let query = match SourceQuery::deserialize(args) {
            Ok(query) => query,
            Err(error) => return Ok(invalid(error)),
        };
        if query.zone.parse::<ChatTimeZone>().is_err() {
            return Ok(json!({"error":"Enter an IANA time zone such as Asia/Kolkata."}));
        }
        let (sources, warning) = self.book.sources(self.manager.as_deref()).await;
        let filter = query.query.unwrap_or_default().to_lowercase();
        let mut matching = sources
            .iter()
            .filter(|s| self.book.projects.allows(project, s))
            .filter(|s| s.label().to_lowercase().contains(&filter))
            .skip(query.offset);
        let page = matching
            .by_ref()
            .take(PAGE)
            .map(|s| json!({"source":s,"tools":s.tools()}))
            .collect::<Vec<_>>();
        Ok(json!({
            "local_now":local_time(now(),&query.zone),"zone":query.zone,"sources":page,
            "next_offset":matching.next().map(|_|query.offset+PAGE),"connection_warning":warning
        }))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    /// Include the prompt and latest occurrences only for this exact schedule.
    #[schemars(with = "Option<String>")]
    id: Option<ChatId>,
    #[serde(default)]
    offset: usize,
}

struct List(Schedules);

fn summary(s: &Schedule) -> Value {
    let zone = &s.spec.calendar.zone;
    json!({
        "id":s.spec.id,"title":s.spec.title,"status":s.status,
        "calendar":s.spec.calendar, "source":s.spec.source,"tools":s.spec.source.tools(),
        "next_local":s.next.filter(|_|s.status == Status::Active).map(|t|local_time(t,zone)),
        "in_progress":s.busy(),
    })
}

fn details(
    book: &Schedules,
    project: Option<ChatId>,
    id: ChatId,
    offset: usize,
) -> Result<Value, ApiError> {
    let entries = book.entries.lock().map_err(ApiError::internal)?;
    let s = entries
        .iter()
        .find(|s| s.spec.id == id && s.spec.project == project)
        .ok_or(ApiError(StatusCode::NOT_FOUND, "Unknown schedule."))?;
    let mut data = summary(s);
    data["prompt"] = json!(s.spec.prompt);
    let mut runs = s.history.iter().rev().skip(offset);
    data["runs"] = Value::Array(runs.by_ref().take(PAGE).map(|r|json!({
        "local_time":local_time(r.due,&s.spec.calendar.zone), "manual":r.manual.is_some(),
        "state":r.state, "chat_id":r.run_id.map(|_|r.chat), "run_id":r.run_id,"detail":r.detail
    })).collect());
    data["next_offset"] = json!(runs.next().map(|_| offset + PAGE));
    Ok(data)
}

#[async_trait]
impl Tool for List {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("list","List schedules on this server or inspect one by ID. Pass next_offset as offset to continue.",schema_for!(ListQuery).to_value())
            .with_recovery(ToolRecovery::RetryAfterCrash)
    }

    async fn call(&self, args: &Value) -> Result<Value, ToolError> {
        self.call_with_context(ToolContext::default(), args).await
    }
    async fn call_with_context(
        &self,
        context: ToolContext,
        args: &Value,
    ) -> Result<Value, ToolError> {
        let project = self.0.projects.scope(&context).map_err(failure_tool)?;
        let query = match ListQuery::deserialize(args) {
            Ok(query) => query,
            Err(error) => return Ok(invalid(error)),
        };
        if let Some(id) = query.id {
            return Ok(details(&self.0, project, id, query.offset).unwrap_or_else(failure));
        }
        let entries = self
            .0
            .entries
            .lock()
            .map_err(|_| ToolError::new("Could not read schedules."))?;
        let mut schedules = entries
            .iter()
            .rev()
            .filter(|s| s.spec.project == project)
            .skip(query.offset);
        let page = schedules
            .by_ref()
            .take(PAGE)
            .map(summary)
            .collect::<Vec<_>>();
        Ok(json!({"schedules":page,"next_offset":schedules.next().map(|_|query.offset+PAGE)}))
    }
}

struct Create {
    book: Schedules,
    writer: WorkspaceWriter,
    manager: Option<Arc<Manager>>,
}

#[async_trait]
impl Tool for Create {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("create","Create a private report on this server. Give the first future local date and time as YYYY-MM-DD HH:MM. Requires user approval.",schema_for!(CreateSchedule).to_value())
            .with_recovery(ToolRecovery::RetryAfterCrash)
    }

    async fn call(&self, args: &Value) -> Result<Value, ToolError> {
        self.call_with_context(ToolContext::default(), args).await
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        args: &Value,
    ) -> Result<Value, ToolError> {
        let request = match CreateSchedule::deserialize(args) {
            Ok(request) => request,
            Err(error) => return Ok(invalid(error)),
        };
        let id = request_id(&context)?;
        let project = self.book.projects.scope(&context).map_err(failure_tool)?;
        let spec = Spec {
            project,
            id,
            title: request.title,
            prompt: request.prompt,
            calendar: request.calendar,
            source: request.source,
        };
        if let Err(error) = self
            .book
            .save(&self.writer, self.manager.as_deref(), spec)
            .await
        {
            return Ok(failure(error));
        }
        Ok(details(&self.book, project, id, 0).unwrap_or_else(failure))
    }
}

struct Manage {
    book: Schedules,
    writer: WorkspaceWriter,
}

#[async_trait]
impl Tool for Manage {
    fn spec(&self) -> ToolSpec {
        // A paused schedule may have been manually resumed during a restart.
        // Never automatically replay a management command over newer intent.
        ToolSpec::new(
            "manage",
            "Run now, pause, resume, or permanently cancel future runs. Use the exact ID and title from list. Requires user approval.",
            schema_for!(ManageSchedule).to_value(),
        )
    }

    async fn call(&self, args: &Value) -> Result<Value, ToolError> {
        self.call_with_context(ToolContext::default(), args).await
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        args: &Value,
    ) -> Result<Value, ToolError> {
        let request = match ManageSchedule::deserialize(args) {
            Ok(request) => request,
            Err(error) => return Ok(invalid(error)),
        };
        let key = request_id(&context)?;
        let project = self.book.projects.scope(&context).map_err(failure_tool)?;
        // The spec is immutable. A stale or invented title cannot authorize
        // changes to a different schedule with a valid ID.
        if !self
            .book
            .entries
            .lock()
            .map_err(|_| ToolError::new("Could not read schedules."))?
            .iter()
            .any(|s| {
                s.spec.project == project
                    && s.spec.id == request.id
                    && s.spec.title == request.title
            })
        {
            return Ok(json!({"error":"No matching schedule ID and title. Check schedules.list."}));
        }
        let command = match request.action {
            Action::RunNow => Command::Run { request: key },
            Action::Pause => Command::Pause,
            Action::Resume => Command::Resume,
            Action::Cancel => Command::Cancel,
        };
        if let Err(error) = self.book.apply(&self.writer, request.id, command).await {
            return Ok(failure(error));
        }
        Ok(details(&self.book, project, request.id, 0).unwrap_or_else(failure))
    }
}
