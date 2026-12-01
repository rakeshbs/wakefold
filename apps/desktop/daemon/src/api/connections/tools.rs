//! Persist account action grants and dispatch authorized operations through OpenConnector MCP.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;

use async_trait::async_trait;
use base64::Engine as _;
use tokio::sync::Mutex;
use wakefold::{ChatId, Tool, ToolContext, ToolError, ToolSpec, WorkspaceStore};

use super::*;

pub(crate) const SKILL: &str = "openconnector";
const LIST: &str = "list_actions";
const EXECUTE: &str = "execute_action";
const ARTIFACT_LIMIT: u64 = 16 * 1024 * 1024;

pub(super) struct Grants {
    path: PathBuf,
    records: Mutex<BTreeMap<String, Grant>>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Grant {
    id: String,
    token: String,
    actions: BTreeSet<String>,
}

impl Grants {
    pub(super) fn open(path: PathBuf) -> Result<Self, DaemonError> {
        let records = match fs::File::open(&path) {
            Ok(file) => {
                serde_json::from_reader(file).map_err(|_| "invalid Paperwing connection grants")?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            records: Mutex::new(records),
        })
    }

    fn save(&self, records: &BTreeMap<String, Grant>) -> Result<(), DaemonError> {
        let directory = self.path.parent().ok_or("missing grant directory")?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut temp, records)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Action {
    id: String,
    name: String,
    description: String,
    input_schema: Value,
}

#[derive(Deserialize)]
struct ProviderActions {
    actions: Vec<Action>,
}

impl Manager {
    async fn available_actions(&self, service: &str) -> Result<Vec<Action>, ApiError> {
        let provider: ProviderActions = self
            .request(
                Method::GET,
                &format!("/api/providers/{}", segment(service)?),
                None,
            )
            .await?;
        Ok(provider.actions)
    }

    pub(super) async fn set_actions(
        &self,
        account: &Account,
        actions: BTreeSet<String>,
    ) -> Result<(), ApiError> {
        if actions.len() > 128 {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Grant at most 128 actions for one account.",
            ));
        }
        if !actions.is_empty() {
            if account.auth_type == "oauth2" {
                self.verify_local_account(account).await?;
            }
            let available = self.available_actions(&account.service).await?;
            if actions
                .iter()
                .any(|id| !available.iter().any(|action| &action.id == id))
            {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Select actions from this provider’s catalog.",
                ));
            }
        }
        let mut grants = self.grants.records.lock().await;
        let mut next = grants.clone();
        let current = grants.get(&account.id);
        let mut created = None;
        if actions.is_empty() {
            if let Some(current) = current {
                self.delete_token(&current.id).await?;
            }
            next.remove(&account.id);
        } else {
            let policy = json!({
                "allowedActions": actions, "allowedConnections": [account.id],
                "blockedActions": [], "allowedProxies": []
            });
            let mut updated = None;
            if let Some(current) = current {
                let path = format!("/api/runtime-tokens/{}", segment(&current.id)?);
                match self
                    .request::<Value>(Method::PUT, &path, Some(policy.clone()))
                    .await
                {
                    Ok(_) => {
                        updated = Some(Grant {
                            actions: actions.clone(),
                            ..current.clone()
                        })
                    }
                    Err(ApiError(StatusCode::NOT_FOUND, _)) => {}
                    Err(error) => return Err(error),
                }
            }
            let grant = if let Some(updated) = updated {
                updated
            } else {
                let mut payload = policy;
                payload["name"] = json!("Paperwing Connections");
                let result: TokenCreated = self
                    .request(Method::POST, "/api/runtime-tokens", Some(payload))
                    .await?;
                created = Some(result.record.id.clone());
                Grant {
                    id: result.record.id,
                    token: result.token,
                    actions,
                }
            };
            next.insert(account.id.clone(), grant);
        }
        if let Err(error) = self.grants.save(&next) {
            if let Some(id) = created {
                let _ = self.delete_token(&id).await;
            }
            return Err(ApiError::internal(error));
        }
        *grants = next;
        Ok(())
    }

    async fn delete_token(&self, id: &str) -> Result<(), ApiError> {
        let path = format!("/api/runtime-tokens/{}", segment(id)?);
        match self.request::<Value>(Method::DELETE, &path, None).await {
            Ok(_) | Err(ApiError(StatusCode::NOT_FOUND, _)) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

#[derive(Deserialize)]
struct TokenCreated {
    token: String,
    record: TokenRecord,
}

#[derive(Deserialize)]
struct TokenRecord {
    id: String,
}

pub(super) async fn actions(
    State(state): State<AppState>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<String>,
) -> Result<Json<Value>, ApiError> {
    let manager = manager(&state, &headers)?;
    let account = manager.account(&id).await?;
    let actions = manager.available_actions(&account.service).await?;
    let grants = manager.grants.records.lock().await;
    let allowed = grants.get(&id).map(|grant| &grant.actions);
    Ok(Json(json!({
        "actions": actions.into_iter().map(|action| json!({"id": action.id, "name": action.name})).collect::<Vec<_>>(),
        "allowed": allowed
    })))
}

#[derive(Deserialize)]
pub(super) struct ActionSelection {
    allowed: BTreeSet<String>,
}

pub(super) async fn save_actions(
    State(state): State<AppState>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<String>,
    Json(selection): Json<ActionSelection>,
) -> Result<StatusCode, ApiError> {
    let manager = manager(&state, &headers)?;
    let account = manager.account(&id).await?;
    manager.set_actions(&account, selection.allowed).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn skill(manager: Arc<Manager>) -> crate::config::RegisteredSkill {
    crate::config::RegisteredSkill {
        description: "Discover and use MCP services granted in Paperwing Connections.".into(),
        tools: vec![
            Box::new(ListActions(manager.clone())),
            Box::new(Execute(manager)),
        ],
    }
}

pub(crate) fn tool_names() -> [&'static str; 2] {
    ["openconnector.list_actions", "openconnector.execute_action"]
}

struct ListActions(Arc<Manager>);

#[async_trait]
impl Tool for ListActions {
    fn catalog_hint(&self) -> Option<String> {
        let mut hint = String::from(
            "For questions about MCP access or tasks involving a granted service, load openconnector and call list_actions to check available actions before answering or choosing web search.",
        );
        // A grant may be changing. Discovery can still use list_actions without holding up the run.
        if let Ok(records) = self.0.grants.records.try_lock() {
            let services: BTreeSet<_> = records
                .values()
                .flat_map(|grant| &grant.actions)
                .filter_map(|action| action.split_once('.').map(|(service, _)| service))
                .filter(|name| {
                    !name.is_empty()
                        && name.len() <= 80
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                })
                .collect();
            if !services.is_empty() {
                hint.push_str(" Services with saved action grants: ");
                let more = services.len() > 40;
                hint.push_str(&services.into_iter().take(40).collect::<Vec<_>>().join(", "));
                if more {
                    hint.push_str(" and others");
                }
                hint.push('.');
            }
        }
        Some(hint)
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            LIST,
            "List connected accounts and actions granted in Paperwing. Filter by provider service to see each action’s input schema.",
            json!({
                "type": "object",
                "properties": { "service": {"type": "string"} },
                "additionalProperties": false
            }),
        )
    }

    async fn call(&self, arguments: &Value) -> Result<Value, ToolError> {
        let manager = &self.0;
        let service = arguments["service"].as_str();
        let records = manager.grants.records.lock().await.clone();
        if records.is_empty() {
            return Ok(
                json!({"accounts": [], "message": "Grant account actions in Paperwing Connections first."}),
            );
        }
        let accounts = manager.accounts().await.map_err(tool_error)?;
        let mut catalog = BTreeMap::new();
        let mut result = Vec::new();
        for account in accounts {
            let Some(record) = records.get(&account.id) else {
                continue;
            };
            if account.scope.is_some()
                || account.status != "active"
                || service.is_some_and(|s| !s.eq_ignore_ascii_case(&account.service))
            {
                continue;
            }
            if !catalog.contains_key(&account.service) {
                catalog.insert(
                    account.service.clone(),
                    manager
                        .available_actions(&account.service)
                        .await
                        .map_err(tool_error)?,
                );
            }
            let actions = catalog[&account.service]
                .iter()
                .filter(|action| record.actions.contains(&action.id))
                .map(|action| {
                    if service.is_some() {
                        json!(action)
                    } else {
                        json!({"id": action.id, "name": action.name})
                    }
                })
                .collect::<Vec<_>>();
            result.push(json!({ "id": account.id, "service": account.service, "name": account.display_name, "actions": actions }));
        }
        Ok(json!({ "accounts": result }))
    }
}

struct Execute(Arc<Manager>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Execution {
    account: String,
    action: String,
    input: serde_json::Map<String, Value>,
    #[serde(default)]
    artifact_attachments: Vec<ArtifactAttachment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactAttachment {
    artifact_id: i64,
    revision: u64,
}

#[async_trait]
impl Tool for Execute {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            EXECUTE,
            "Execute an action on a granted account using its provider schema. For gmail.send_email, use artifact_attachments to attach published revisions from this conversation without copying file contents into the chat.",
            json!({
                "type": "object",
                "properties": {
                    "account": {"type":"string"},
                    "action": {"type":"string"},
                    "input": {"type":"object"},
                    "artifact_attachments": {
                        "type":"array",
                        "items":{"type":"object","properties":{"artifact_id":{"type":"integer"},"revision":{"type":"integer"}},
                        "required":["artifact_id","revision"],"additionalProperties":false}
                    }
                },
                "required":["account","action","input"],
                "additionalProperties":false
            }),
        )
    }

    async fn call(&self, arguments: &Value) -> Result<Value, ToolError> {
        self.call_with_context(ToolContext::default(), arguments)
            .await
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        arguments: &Value,
    ) -> Result<Value, ToolError> {
        let mut execution: Execution = serde_json::from_value(arguments.clone()).map_err(|_| {
            ToolError::new("Enter the account, action and input from the Connections tool catalog.")
        })?;
        let manager = &self.0;
        let account = manager
            .account(&execution.account)
            .await
            .map_err(tool_error)?;
        let grant = manager
            .grants
            .records
            .lock()
            .await
            .get(&account.id)
            .filter(|grant| grant.actions.contains(&execution.action))
            .cloned()
            .ok_or_else(|| {
                ToolError::new("This account action has not been granted in Paperwing Connections.")
            })?;
        if account.status != "active" {
            return Err(ToolError::new(
                "Reconnect this account in Paperwing Connections.",
            ));
        }
        if account.auth_type == "oauth2" {
            manager
                .verify_local_account(&account)
                .await
                .map_err(tool_error)?;
        }
        if !execution.artifact_attachments.is_empty() {
            if execution.action != "gmail.send_email" || execution.artifact_attachments.len() > 10 {
                return Err(ToolError::new(
                    "Published artifact attachments are available for Gmail sending, up to ten per message.",
                ));
            }
            let workspace = context
                .workspace()
                .ok_or_else(|| ToolError::new("This tool run has no conversation workspace."))?;
            let path = workspace.chat_root().to_owned();
            let state = manager.state.clone();
            let references = std::mem::take(&mut execution.artifact_attachments);
            let attachments =
                tokio::task::spawn_blocking(move || artifact_attachments(state, path, references))
                    .await
                    .map_err(|_| ToolError::new("Could not load the published attachment."))??;
            let input = execution
                .input
                .entry("attachments")
                .or_insert_with(|| json!([]));
            input
                .as_array_mut()
                .ok_or_else(|| ToolError::new("Gmail attachments must be an array."))?
                .extend(attachments);
        }
        let params = json!({ "actionId": execution.action, "connectionName": account.alias, "input": execution.input });
        crate::mcp::call_openconnector(&manager.origin, grant.token, params).await
    }
}

fn tool_error(error: ApiError) -> ToolError {
    ToolError::new(error.1)
}

fn artifact_attachments(
    state: PathBuf,
    chat_root: PathBuf,
    references: Vec<ArtifactAttachment>,
) -> Result<Vec<Value>, ToolError> {
    let chat: ChatId = chat_root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|_| chat_root.parent() == Some(state.join("workspaces").as_path()))
        .and_then(|name| serde_json::from_value(json!(name)).ok())
        .ok_or_else(|| ToolError::new("Could not identify the current conversation."))?;
    let store = WorkspaceStore::open(&state)
        .map_err(|_| ToolError::new("Could not open the artifact store."))?;
    let mut total = 0u64;
    references
        .into_iter()
        .map(|reference| {
            let (metadata, file) = store
                .open_artifact(chat, reference.artifact_id, reference.revision)
                .map_err(|_| ToolError::new("Could not open the published artifact."))?
                .ok_or_else(|| {
                    ToolError::new("That artifact revision is unavailable in this conversation.")
                })?;
            total = total.saturating_add(metadata.size_bytes);
            if total > ARTIFACT_LIMIT {
                return Err(ToolError::new(
                    "Published attachments are limited to 16 MiB in total.",
                ));
            }
            let mut bytes = Vec::new();
            file.take(metadata.size_bytes + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| ToolError::new("Could not read the published artifact."))?;
            if bytes.len() as u64 != metadata.size_bytes {
                return Err(ToolError::new("The published artifact size has changed."));
            }
            Ok(json!({
                "filename": metadata.filename, "mimeType": metadata.media_type,
                "contentBase64": base64::engine::general_purpose::STANDARD.encode(bytes)
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wakefold::{
        ModelRequest, ModelResponse, Provider, ProviderError, RunOptions, Skill, ToolGrant,
    };

    struct InspectCatalog;

    #[async_trait]
    impl Provider for InspectCatalog {
        async fn complete_response(
            &self,
            request: ModelRequest<'_>,
        ) -> Result<ModelResponse, ProviderError> {
            let loader = request
                .tools
                .iter()
                .find(|tool| tool.name == "load_skill")
                .unwrap();
            Ok(ModelResponse::Final(loader.description.clone()))
        }
    }

    #[tokio::test]
    async fn loader_shows_current_granted_services_before_any_tool_call() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path();
        fs::create_dir(state.join("openconnector")).unwrap();
        fs::write(
            state.join("openconnector/paperwing-grants.json"),
            json!({
                "private-account-id": {"id":"private-id", "token":"private-token",
                    "actions":["arxiv.search_papers", "arxiv.list_recent_papers"]}
            })
            .to_string(),
        )
        .unwrap();
        let manager = Arc::new(Manager::new(state, state, 3000, "admin".into()).unwrap());
        let registered = skill(manager.clone());
        let handlers: Vec<_> = registered.tools.iter().map(Box::as_ref).collect();
        let skills = [Skill::new(SKILL, "Old saved skill description", &handlers)];
        let catalog = |options| {
            wakefold::run_with_options("Find papers on arXiv", &InspectCatalog, &skills, options)
        };
        let visible = catalog(RunOptions::new(1)).await.unwrap().answer;
        assert!(visible.contains("arxiv"));
        assert_eq!(visible.matches("arxiv").count(), 1);
        assert!(!visible.contains("private-"));
        let restricted = RunOptions::new(1)
            .with_tool_grants([("openconnector.execute_action", ToolGrant::Allow)]);
        assert!(!catalog(restricted).await.unwrap().answer.contains("arxiv"));
        manager.grants.records.lock().await.clear();
        assert!(
            !catalog(RunOptions::new(1))
                .await
                .unwrap()
                .answer
                .contains("arxiv")
        );
    }
}
