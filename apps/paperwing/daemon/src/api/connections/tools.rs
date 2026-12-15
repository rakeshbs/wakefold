//! Persist account action grants and dispatch authorized operations through OpenConnector MCP.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;

use async_trait::async_trait;
use base64::Engine as _;
use tokio::sync::Mutex;
use wakefold::{ChatId, Tool, ToolContext, ToolError, ToolSpec, WorkspaceStore};
use wakefold_chat_ui::schedules::Source;

use super::*;
use crate::api::projects::Projects;

fn project_for(
    projects: Option<&Projects>,
    context: &ToolContext,
) -> Result<Option<wakefold_chat_ui::projects::Project>, ToolError> {
    let Some(projects) = projects else {
        return Ok(None);
    };
    projects
        .scope(context)
        .and_then(|id| id.map(|id| projects.get(id)).transpose())
        .map_err(tool_error)
}

pub(crate) const SKILL: &str = "openconnector";
const LIST: &str = "list_actions";
const EXECUTE: &str = "execute_action";
// OpenConnector accepts at most 128 exact action rules per runtime token.
const ACTIONS_PER_TOKEN: usize = 128;
const ARTIFACT_LIMIT: u64 = 16 * 1024 * 1024;

pub(super) struct Grants {
    path: PathBuf,
    records: Mutex<BTreeMap<String, AccountGrants>>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Grant {
    id: String,
    token: String,
    actions: BTreeSet<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct AccountGrants {
    #[serde(flatten)]
    first: Grant,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    additional: Vec<Grant>,
}

impl AccountGrants {
    fn tokens(&self) -> impl Iterator<Item = &Grant> {
        std::iter::once(&self.first).chain(&self.additional)
    }

    fn actions(&self) -> BTreeSet<&str> {
        self.tokens()
            .flat_map(|grant| grant.actions.iter().map(String::as_str))
            .collect()
    }

    fn token_for(&self, action: &str) -> Option<&str> {
        self.tokens()
            .find(|grant| grant.actions.contains(action))
            .map(|grant| grant.token.as_str())
    }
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

    fn save_account(
        &self,
        records: &mut BTreeMap<String, AccountGrants>,
        account: &str,
        tokens: &[Grant],
    ) -> Result<(), DaemonError> {
        let mut next = records.clone();
        if let Some((first, additional)) = tokens.split_first() {
            next.insert(
                account.to_owned(),
                AccountGrants {
                    first: first.clone(),
                    additional: additional.to_vec(),
                },
            );
        } else {
            next.remove(account);
        }
        let directory = self.path.parent().ok_or("missing grant directory")?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut temp, &next)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|error| error.error)?;
        *records = next;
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

struct ActionAccess {
    account: Account,
    action: String,
    token: String,
}

impl Manager {
    async fn action_access(
        &self,
        account_id: &str,
        mut action: String,
    ) -> Result<ActionAccess, ApiError> {
        let account = self.account(account_id).await?;
        if !action.contains('.') {
            action = format!("{}.{action}", account.service);
        }
        let token = self
            .grants
            .records
            .lock()
            .await
            .get(&account.id)
            .and_then(|record| record.token_for(&action))
            .map(str::to_owned)
            .ok_or(ApiError(
                StatusCode::FORBIDDEN,
                "This account action has not been granted in Paperwing Connections.",
            ))?;
        if account.status != "active" {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Reconnect this account in Paperwing Connections.",
            ));
        }
        if account.auth_type == "oauth2" {
            self.verify_local_account(&account).await?;
        }
        Ok(ActionAccess {
            account,
            action,
            token,
        })
    }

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
        if !actions.is_empty() {
            if account.auth_type == "oauth2" {
                self.verify_local_account(account).await?;
            }
            let available = self
                .available_actions(&account.service)
                .await?
                .into_iter()
                .map(|action| action.id)
                .collect();
            if !actions.is_subset(&available) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Select actions from this provider’s catalog.",
                ));
            }
        }
        let mut grants = self.grants.records.lock().await;
        let mut tokens: Vec<_> = grants
            .get(&account.id)
            .into_iter()
            .flat_map(AccountGrants::tokens)
            .cloned()
            .collect();
        let selected: Vec<_> = actions.into_iter().collect();
        // Persist each confirmed policy so a retry can resume after a partial save.
        for (index, chunk) in selected.chunks(ACTIONS_PER_TOKEN).enumerate() {
            let previous = tokens.get(index);
            let grant = self.save_token(&account.id, chunk, previous).await?;
            let created = previous.is_none_or(|old| old.id != grant.id);
            if index == tokens.len() {
                tokens.push(grant);
            } else {
                tokens[index] = grant;
            }
            if let Err(error) = self.grants.save_account(&mut grants, &account.id, &tokens) {
                if created {
                    let _ = self.delete_token(&tokens[index].id).await;
                } else if let Some(old) =
                    grants.get(&account.id).and_then(|g| g.tokens().nth(index))
                {
                    let _ = self.update_token(&old.id, &account.id, &old.actions).await;
                }
                return Err(ApiError::internal(error));
            }
        }
        let required = selected.len().div_ceil(ACTIONS_PER_TOKEN);
        for index in (required..tokens.len()).rev() {
            self.delete_token(&tokens[index].id).await?;
            tokens.pop();
            self.grants
                .save_account(&mut grants, &account.id, &tokens)
                .map_err(ApiError::internal)?;
        }
        Ok(())
    }

    async fn update_token(
        &self,
        id: &str,
        account: &str,
        actions: &BTreeSet<String>,
    ) -> Result<Value, ApiError> {
        let path = format!("/api/runtime-tokens/{}", segment(id)?);
        self.request(Method::PUT, &path, Some(token_policy(account, actions)))
            .await
    }

    async fn save_token(
        &self,
        account: &str,
        chunk: &[String],
        current: Option<&Grant>,
    ) -> Result<Grant, ApiError> {
        let actions = chunk.iter().cloned().collect();
        if let Some(current) = current {
            match self.update_token(&current.id, account, &actions).await {
                Ok(_) => {
                    return Ok(Grant {
                        actions,
                        ..current.clone()
                    });
                }
                Err(ApiError(StatusCode::NOT_FOUND, _)) => {}
                Err(error) => return Err(error),
            }
        }
        let mut policy = token_policy(account, &actions);
        policy["name"] = json!("Paperwing Connections");
        let result: TokenCreated = self
            .request(Method::POST, "/api/runtime-tokens", Some(policy))
            .await?;
        Ok(Grant {
            id: result.record.id,
            token: result.token,
            actions,
        })
    }

    async fn delete_token(&self, id: &str) -> Result<(), ApiError> {
        let path = format!("/api/runtime-tokens/{}", segment(id)?);
        match self.request::<Value>(Method::DELETE, &path, None).await {
            Ok(_) | Err(ApiError(StatusCode::NOT_FOUND, _)) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

fn token_policy(account: &str, actions: &BTreeSet<String>) -> Value {
    json!({
        "allowedActions": actions, "allowedConnections": [account],
        "blockedActions": [], "allowedProxies": []
    })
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
    let allowed = grants.get(&id).map(AccountGrants::actions);
    Ok(Json(json!({
        "actions": actions.into_iter().map(|action| json!({"id": action.id, "name": action.name, "description": action.description})).collect::<Vec<_>>(),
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

pub(crate) fn skill(
    manager: Arc<Manager>,
    projects: Option<Projects>,
) -> crate::config::RegisteredSkill {
    crate::config::RegisteredSkill {
        description: "Discover and use MCP services granted in Paperwing Connections.".into(),
        tools: vec![
            Box::new(ListActions(manager.clone(), None, projects.clone())),
            Box::new(Execute(manager, None, projects)),
        ],
    }
}

pub(crate) fn tool_names() -> [&'static str; 2] {
    ["openconnector.list_actions", "openconnector.execute_action"]
}

impl Manager {
    // Only the same account names and granted actions exposed by list_actions.
    pub(in crate::api) async fn report_sources(&self) -> Result<Vec<Source>, ApiError> {
        self.project_sources(true).await
    }

    pub(in crate::api) async fn project_sources(
        &self,
        reads_only: bool,
    ) -> Result<Vec<Source>, ApiError> {
        let mut sources = Vec::new();
        let records = self.grants.records.lock().await.clone();
        if records.is_empty() {
            return Ok(sources);
        }
        for account in self.accounts().await? {
            if account.scope.is_some() || account.status != "active" {
                continue;
            }
            if let Some(record) = records.get(&account.id) {
                sources.extend(
                    record
                        .actions()
                        .into_iter()
                        .filter(|action| {
                            action.split_once('.').is_some_and(|(service, name)| {
                                service == account.service
                                    && (!reads_only
                                        || ["get_", "list_", "search_", "read_", "fetch_", "find_"]
                                            .iter()
                                            .any(|verb| name.starts_with(verb)))
                            })
                        })
                        .map(|action| Source::Connection {
                            account: account.id.clone(),
                            action: action.to_owned(),
                            label: account.display_name.clone(),
                        }),
                );
            }
        }
        Ok(sources)
    }

    #[cfg(feature = "sandbox")]
    pub(in crate::api) async fn dashboard_read(
        self: &Arc<Self>,
        account: &str,
        action: &str,
        input: &Value,
    ) -> Result<Value, ToolError> {
        let reads = self.report_sources().await.map_err(tool_error)?;
        let allowed = reads.into_iter().filter(Source::known_read).any(|source| {
            matches!(source, Source::Connection { account: id, action: name, .. }
                if id == account && name == action)
        });
        if !allowed {
            return Err(ToolError::new("Dashboard source unavailable."));
        }
        Execute(
            self.clone(),
            Some(Scope {
                account: account.into(),
                action: action.into(),
            }),
            None,
        )
        .call(&json!({"account":account,"action":action,"input":input}))
        .await
    }
}

#[derive(Clone)]
struct Scope {
    account: String,
    action: String,
}

pub(crate) fn report_skill(
    manager: Arc<Manager>,
    projects: Projects,
    account: String,
    action: String,
) -> wakefold::SharedSkill {
    let scope = Scope { account, action };
    wakefold::SharedSkill::new(
        SKILL,
        "List and use only the selected report action.",
        vec![
            Box::new(ListActions(
                manager.clone(),
                Some(scope.clone()),
                Some(projects.clone()),
            )),
            Box::new(Execute(manager, Some(scope), Some(projects))),
        ],
    )
}

struct ListActions(Arc<Manager>, Option<Scope>, Option<Projects>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionFilter {
    service: Option<String>,
}

#[async_trait]
impl Tool for ListActions {
    fn catalog_hint(&self) -> Option<String> {
        if self.1.is_some() {
            return None;
        }
        let mut hint = String::from(
            "For questions about MCP access or tasks involving a granted service, load openconnector and call list_actions to check available actions before answering or choosing web search.",
        );
        // A grant may be changing. Discovery can still use list_actions without holding up the run.
        if let Ok(records) = self.0.grants.records.try_lock() {
            let services: BTreeSet<_> = records
                .values()
                .flat_map(AccountGrants::tokens)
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
        self.call_with_context(ToolContext::default(), arguments)
            .await
    }
    async fn call_with_context(
        &self,
        context: ToolContext,
        arguments: &Value,
    ) -> Result<Value, ToolError> {
        let project = project_for(self.2.as_ref(), &context)?;
        let manager = &self.0;
        let Ok(ActionFilter { service }) = ActionFilter::deserialize(arguments) else {
            return Ok(json!({"error":"Provide an optional service name as a string."}));
        };
        let service = service.as_deref();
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
            if self.1.as_ref().is_some_and(|s| s.account != account.id) {
                continue;
            }
            let Some(record) = records.get(&account.id) else {
                continue;
            };
            if account.scope.is_some()
                || account.status != "active"
                || service.is_some_and(|s| !s.eq_ignore_ascii_case(&account.service))
            {
                continue;
            }
            if project.as_ref().is_some_and(|p| {
                !record
                    .actions()
                    .iter()
                    .any(|a| p.permits_action(&account.id, a))
            }) {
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
            let allowed = record.actions();
            let actions = catalog[&account.service]
                .iter()
                .filter(|action| allowed.contains(action.id.as_str()))
                .filter(|action| {
                    project
                        .as_ref()
                        .is_none_or(|p| p.permits_action(&account.id, &action.id))
                })
                .filter(|action| self.1.as_ref().is_none_or(|s| s.action == action.id))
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

struct Execute(Arc<Manager>, Option<Scope>, Option<Projects>);

pub(super) async fn google_doc_preview(
    State(state): State<AppState>,
    RoutePath((id, document)): RoutePath<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<crate::google_docs::Preview>, ApiError> {
    use crate::google_docs::{self, READ_ACTION};

    let manager = manager(&state, &headers)?;
    if !google_docs::valid_document_id(&document) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid Google document ID.",
        ));
    }
    let access = manager
        .action_access(&id, READ_ACTION.to_owned())
        .await
        .map_err(|error| {
            if error.0 == StatusCode::FORBIDDEN {
                ApiError(
                    error.0,
                    "Enable Get Document By Id for this Google Docs account in Connections.",
                )
            } else {
                error
            }
        })?;
    let result = crate::mcp::call_openconnector(
        &manager.origin,
        access.token,
        json!({"actionId": access.action, "connectionName": access.account.alias,
               "input": {"id": document, "include_tabs_content": true}}),
    )
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::BAD_GATEWAY,
            "Could not read this document from Google Docs.",
        )
    })?;
    google_docs::document_preview(&document, &result)
        .map(Json)
        .ok_or(ApiError(
            StatusCode::BAD_GATEWAY,
            "Google Docs did not return this document.",
        ))
}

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
            "Execute an action on a granted account using its provider schema. Use the action ID from list_actions, such as googledocs.create_document. A short ID is resolved within the selected account's service. For gmail.send_email, use artifact_attachments to attach published revisions from this conversation without copying file contents into the chat.",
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
        let Ok(mut execution) = Execution::deserialize(arguments) else {
            return Ok(
                json!({"error":"Enter the account, action and input from the Connections tool catalog."}),
            );
        };
        if self
            .1
            .as_ref()
            .is_some_and(|s| s.account != execution.account || s.action != execution.action)
        {
            return Err(ToolError::new(
                "This action is outside the scheduled report.",
            ));
        }
        if project_for(self.2.as_ref(), &context)?
            .is_some_and(|p| !p.permits_action(&execution.account, &execution.action))
        {
            return Err(tool_error(crate::api::projects::DENIED));
        }
        let manager = &self.0;
        let access = manager
            .action_access(&execution.account, execution.action)
            .await
            .map_err(tool_error)?;
        if !execution.artifact_attachments.is_empty() {
            if access.action != "gmail.send_email" || execution.artifact_attachments.len() > 10 {
                return Ok(
                    json!({"error":"Published artifact attachments are available for Gmail sending, up to ten per message."}),
                );
            }
            let Some(input) = execution
                .input
                .entry("attachments")
                .or_insert_with(|| json!([]))
                .as_array_mut()
            else {
                return Ok(json!({"error":"Gmail attachments must be an array."}));
            };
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
            input.extend(attachments);
        }
        let params = json!({ "actionId": access.action, "connectionName": access.account.alias, "input": execution.input });
        crate::mcp::call_openconnector(&manager.origin, access.token, params).await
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
    let store = WorkspaceStore::open_read_only(&state)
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

    #[tokio::test]
    async fn bulk_grant_resumes_after_a_token_request_fails() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let selected = (0..=ACTIONS_PER_TOKEN)
            .map(|index| format!("sample.tool_{index:03}"))
            .collect::<BTreeSet<_>>();
        let catalog = json!({"actions": selected.iter().map(|id| json!({
            "id": id, "name": id, "description": "", "inputSchema": {}
        })).collect::<Vec<_>>()});
        async fn create_token(
            State(creates): State<Arc<AtomicUsize>>,
            Json(policy): Json<Value>,
        ) -> (StatusCode, Json<Value>) {
            assert_eq!(policy["allowedConnections"], json!(["work"]));
            assert!(policy["allowedActions"].as_array().unwrap().len() <= ACTIONS_PER_TOKEN);
            let attempt = creates.fetch_add(1, Ordering::SeqCst);
            if attempt == 1 {
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
            }
            let result = json!({
                "record": {"id": format!("id{attempt}")},
                "token": format!("token{attempt}")
            });
            (StatusCode::OK, Json(result))
        }
        let routes = Router::new()
            .route("/api/providers/sample", get(async move || Json(catalog)))
            .route("/api/runtime-tokens", post(create_token))
            .route(
                "/api/runtime-tokens/{id}",
                put(async || Json(json!({}))).delete(async || StatusCode::NO_CONTENT),
            )
            .with_state(Arc::new(AtomicUsize::new(0)));
        let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = socket.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(socket, routes).await.unwrap() });
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("openconnector")).unwrap();
        let account: Account = serde_json::from_value(json!({
            "id":"work","service":"sample","alias":"work","authType":"api_key","status":"active","displayName":""
        })).unwrap();
        let open = || Manager::new(root, root, port, "admin".into()).unwrap();
        assert!(
            open()
                .set_actions(&account, selected.clone())
                .await
                .is_err()
        );
        let manager = open();
        assert_eq!(
            manager.grants.records.lock().await["work"].actions().len(),
            ACTIONS_PER_TOKEN
        );
        manager
            .set_actions(&account, selected.clone())
            .await
            .unwrap();
        let reopened = open();
        {
            let records = reopened.grants.records.lock().await;
            let saved = &records["work"];
            assert_eq!(
                saved.actions(),
                selected.iter().map(String::as_str).collect()
            );
            assert_eq!(saved.token_for(selected.first().unwrap()), Some("token0"));
            assert_eq!(saved.token_for(selected.last().unwrap()), Some("token2"));
            assert_eq!(saved.token_for("other.tool"), None);
        }
        reopened
            .set_actions(&account, BTreeSet::new())
            .await
            .unwrap();
        assert!(open().grants.records.lock().await.is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn google_docs_resolves_granted_short_actions_and_reads_fresh_previews() {
        use axum::response::{IntoResponse, Response};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;
        use wakefold::CancellationToken;

        async fn mcp(
            State(reads): State<Arc<AtomicUsize>>,
            headers: HeaderMap,
            Json(request): Json<Value>,
        ) -> Response {
            assert_eq!(headers[header::AUTHORIZATION], "Bearer account-read-token");
            let id = &request["id"];
            let result = match request["method"].as_str() {
                Some("server/discover") => {
                    return Json(json!({"jsonrpc":"2.0", "id":id,"error":{
                        "code":-32601, "message":"Method not found",
                    }}))
                    .into_response();
                }
                Some("initialize") => json!({
                    "protocolVersion": request["params"]["protocolVersion"],
                    "capabilities": {"tools":{}},
                    "serverInfo": {"name":"docs-fixture","version":"1"},
                }),
                Some("notifications/initialized") => return StatusCode::ACCEPTED.into_response(),
                Some("tools/call") => {
                    assert_eq!(request["params"]["name"], "execute_action");
                    let arguments = &request["params"]["arguments"];
                    if arguments["actionId"] == "googledocs.create_document" {
                        assert_eq!(arguments["connectionName"], "work");
                        assert_eq!(arguments["input"], json!({"title":"Notes"}));
                        return Json(json!({"jsonrpc":"2.0","id":id,"result":{
                            "content":[], "structuredContent":{"ok":true,
                                "data":{"documentId":"doc-1","title":"Notes"},
                                "connection":{"service":"googledocs"},
                            },
                        }}))
                        .into_response();
                    }
                    assert_eq!(
                        arguments,
                        &json!({
                            "actionId":"googledocs.get_document_by_id", "connectionName":"work",
                            "input":{"id":"doc-1","include_tabs_content":true},
                        })
                    );
                    let revision = reads.fetch_add(1, Ordering::SeqCst) + 1;
                    json!({"content":[], "structuredContent":{"ok":true,"data":{
                        "documentId":"doc-1", "title":"Notes", "body":{"content":[
                            {"paragraph":{"elements":[{"textRun":{"content":format!("Draft {revision}\n")}}]}}
                        ]}
                    }}})
                }
                other => panic!("unexpected MCP request: {other:?}"),
            };
            Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
        }

        let reads = Arc::new(AtomicUsize::new(0));
        let connector = Router::new()
            .route("/mcp", post(mcp))
            .route("/v1/connections", get(async || Json(json!({
                "data":[{"id":"account","alias":"work","service":"googledocs","authType":"oauth2",
                    "status":"active","displayName":"Work"}],
            }))))
            .route("/v1/connections/by-id/account", get(async || Json(json!({
                "data":{"id":"account","alias":"work","service":"googledocs","authType":"oauth2",
                        "status":"active","displayName":"Work"},
            }))))
            .route("/api/oauth/sources/googledocs", get(async || Json(json!({"mode":"local"}))))
            .route("/api/connections", get(async || Json(json!([{"id":"account","oauthSource":"local"}]))))
            .with_state(reads.clone());
        let connector_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let connector_port = connector_listener.local_addr().unwrap().port();
        let connector_task =
            tokio::spawn(async move { axum::serve(connector_listener, connector).await.unwrap() });
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("daemon.json");
        fs::write(
            &config,
            json!({
                "state_directory":"state", "openconnector":null, "chat_titles":false,
                "defaults":{"model":"fixture","max_model_turns":3,"token_budget":100},
            })
            .to_string(),
        )
        .unwrap();
        let mut runtime = crate::config::Runtime::build(
            crate::config::Config::load(&config).unwrap(),
            BTreeMap::new(),
            |_| Ok(Box::new(InspectCatalog)),
        )
        .await
        .unwrap();
        let state = directory.path().join("state");
        let manager = Arc::new(
            Manager::new(directory.path(), &state, connector_port, "admin".into()).unwrap(),
        );
        runtime.connections = Some(manager.clone());
        let app = crate::api::router(&runtime, CancellationToken::new(), None, Default::default())
            .unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!(
            "http://{}/connections/accounts/account/google-docs/doc-1",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::new();
        assert_eq!(
            client.get(&url).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let preview = || client.get(&url).bearer_auth(&manager.desktop_token).send();
        assert_eq!(preview().await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        manager.grants.records.lock().await.insert(
            "account".into(),
            AccountGrants {
                first: Grant {
                    id: "grant".into(),
                    token: "account-read-token".into(),
                    actions: BTreeSet::from([
                        crate::google_docs::READ_ACTION.to_owned(),
                        "googledocs.create_document".to_owned(),
                    ]),
                },
                additional: vec![],
            },
        );
        for revision in 1..=2 {
            let doc: Value = preview()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(doc["title"], "Notes");
            assert!(
                doc["html"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("<p>Draft {revision}</p>"))
            );
        }
        let execute = Execute(manager.clone(), None, None);
        assert!(execute.call(&json!({})).await.unwrap()["error"].is_string());
        assert!(
            ListActions(manager.clone(), None, None)
                .call(&json!({"service":1}))
                .await
                .unwrap()["error"]
                .is_string()
        );
        let args = |action: &str| {
            json!({
                "account":"account", "action":action, "input":{"title":"Notes"},
            })
        };
        let report = Execute(
            manager.clone(),
            Some(Scope {
                account: "account".into(),
                action: crate::google_docs::READ_ACTION.into(),
            }),
            None,
        );
        let sources = manager.report_sources().await.unwrap();
        assert_eq!(
            sources,
            [Source::Connection {
                account: "account".into(),
                action: crate::google_docs::READ_ACTION.into(),
                label: "Work".into()
            }]
        );
        assert!(sources[0].known_read());
        assert!(
            report
                .call(&args("googledocs.create_document"))
                .await
                .is_err()
        );
        let mut other = args(crate::google_docs::READ_ACTION);
        other["account"] = json!("other");
        assert!(
            report
                .call(&other)
                .await
                .unwrap_err()
                .to_string()
                .contains("outside")
        );
        let created = execute.call(&args("create_document")).await.unwrap();
        assert_eq!(created["data"]["documentId"], "doc-1");
        for action in ["update_document_batch", "arxiv.create_document"] {
            assert_eq!(
                execute.call(&args(action)).await.unwrap_err().to_string(),
                "This account action has not been granted in Paperwing Connections."
            );
        }
        manager.grants.records.lock().await.clear();
        assert!(manager.report_sources().await.unwrap().is_empty());
        assert!(
            report
                .call(&args(crate::google_docs::READ_ACTION))
                .await
                .unwrap_err()
                .to_string()
                .contains("not been granted")
        );
        server.abort();
        connector_task.abort();
    }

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
        let registered = skill(manager.clone(), None);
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
