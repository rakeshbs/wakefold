//! Local OpenConnector account management for the desktop Connections screen.
mod oauth;
pub(crate) mod tools;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::{Path as RoutePath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::map_response;
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use super::{ApiError, AppState};
use crate::DaemonError;

const GOOGLE_SERVICES: &[&str] = &["gmail", "googledrive", "googledocs", "googlesheets"];
const GMAIL_SEND: &str = "https://www.googleapis.com/auth/gmail.send";

pub(crate) struct Manager {
    origin: String,
    admin_token: String,
    desktop_token: String,
    http: Client,
    registration_http: Client,
    public_clients: oauth::PublicClients,
    oauth_edit: tokio::sync::Mutex<()>,
    state: std::path::PathBuf,
    grants: tools::Grants,
}

impl Manager {
    pub(crate) fn new(
        config: &Path,
        state: &Path,
        port: u16,
        admin_token: String,
    ) -> Result<Self, DaemonError> {
        Ok(Self {
            origin: format!("http://127.0.0.1:{port}"),
            admin_token,
            desktop_token: desktop_token(config)?,
            state: state.to_owned(),
            grants: tools::Grants::open(state.join("openconnector").join("paperwing-grants.json"))?,
            public_clients: oauth::PublicClients::load(config).unwrap_or_else(|error| {
                tracing::warn!(%error, "could not load public OAuth presets");
                Default::default()
            }),
            oauth_edit: Default::default(),
            http: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(12))
                .build()?,
            registration_http: Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(12))
                .build()?,
        })
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, ApiError> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.origin))
            .bearer_auth(&self.admin_token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|_| unavailable())?;
        let status = response.status();
        if status == StatusCode::NO_CONTENT {
            return serde_json::from_value(Value::Null).map_err(|_| unavailable());
        }
        let payload: Value = response.json().await.map_err(|_| unavailable())?;
        if !status.is_success() {
            let message = match payload["errorCode"].as_str() {
                Some("oauth_client_config_required") => {
                    "Configure the provider’s OAuth client first."
                }
                Some("connection_request_not_found") => {
                    "This sign-in request is no longer available."
                }
                _ if status == StatusCode::NOT_FOUND => {
                    "OpenConnector could not find this provider or account."
                }
                _ if status.is_client_error() => {
                    "OpenConnector rejected the request. Check the provider settings and credentials."
                }
                _ => return Err(unavailable()),
            };
            return Err(ApiError(status, message));
        }
        let value = if path.starts_with("/v1/") {
            payload.get("data").cloned().ok_or_else(unavailable)?
        } else {
            payload
        };
        serde_json::from_value(value).map_err(|_| unavailable())
    }

    async fn account(&self, id: &str) -> Result<Account, ApiError> {
        let account = self
            .request(
                Method::GET,
                &format!("/v1/connections/by-id/{}", segment(id)?),
                None,
            )
            .await;
        let account: Account = match account {
            Ok(account) => account,
            Err(ApiError(StatusCode::NOT_FOUND, _)) => self
                .accounts()
                .await?
                .into_iter()
                .find(|account| account.id == id && account.auth_type == "no_auth")
                .ok_or(ApiError(
                    StatusCode::NOT_FOUND,
                    "This connection is no longer available.",
                ))?,
            Err(error) => return Err(error),
        };
        if account.scope.is_some() {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "This connection is outside the local profile.",
            ));
        }
        Ok(account)
    }

    async fn accounts(&self) -> Result<Vec<Account>, ApiError> {
        let (mut accounts, virtual_connections): (Vec<Account>, Vec<Value>) = tokio::try_join!(
            self.request(Method::GET, "/v1/connections", None),
            self.request(Method::GET, "/api/connections", None),
        )?;
        accounts.retain(|account| account.scope.is_none());
        accounts.extend(virtual_connections.into_iter().filter_map(|entry| {
            if entry["virtual"] != true || entry["authType"] != "no_auth" {
                return None;
            }
            Some(Account {
                id: entry["id"].as_str()?.into(),
                service: entry["service"].as_str()?.into(),
                alias: "default".into(),
                auth_type: "no_auth".into(),
                status: "active".into(),
                display_name: String::new(),
                scope: None,
            })
        }));
        Ok(accounts)
    }

    async fn require_local_oauth(&self, service: &str) -> Result<(), ApiError> {
        let source: Value = self
            .request(
                Method::GET,
                &format!("/api/oauth/sources/{}", segment(service)?),
                None,
            )
            .await?;
        if source["mode"] != "local" {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Set the provider’s OAuth source to Local in OpenConnector.",
            ));
        }
        Ok(())
    }
}

fn desktop_token(config: &Path) -> Result<String, DaemonError> {
    let path = config.join("connections.key");
    match fs::read_to_string(&path) {
        Ok(token) => return validate_token(token),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let token = crate::openconnector::random_secret()?;
    let mut staging = tempfile::NamedTempFile::new_in(config)?;
    staging.write_all(token.as_bytes())?;
    staging.as_file().sync_all()?;
    match staging.persist_noclobber(&path) {
        Ok(_) => Ok(token),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            validate_token(fs::read_to_string(path)?)
        }
        Err(error) => Err(error.error.into()),
    }
}

fn validate_token(token: String) -> Result<String, DaemonError> {
    if token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Ok(token);
    }
    Err("invalid local Connections access key".into())
}

fn segment(id: &str) -> Result<String, ApiError> {
    if id.is_empty() || id.len() > 256 || id == "." || id == ".." || id.contains(['/', '\\']) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid connection identifier.",
        ));
    }
    Ok(percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC).to_string())
}

fn unavailable() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "The local OpenConnector is unavailable.",
    )
}

fn manager(state: &AppState, headers: &HeaderMap) -> Result<Arc<Manager>, ApiError> {
    let manager = state.connections.as_ref().ok_or_else(unavailable)?;
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if !supplied
        .is_some_and(|token| bool::from(manager.desktop_token.as_bytes().ct_eq(token.as_bytes())))
    {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "A desktop Connections access key is required.",
        ));
    }
    Ok(manager.clone())
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/connections", get(inventory))
        .route("/connections/providers/{service}", get(setup))
        .route(
            "/connections/providers/{service}/oauth-client",
            put(save_client),
        )
        .route(
            "/connections/providers/{service}/credentials",
            post(save_credentials),
        )
        .route("/connections/requests", post(start_oauth))
        .route("/connections/requests/{id}", get(request_status))
        .route("/connections/accounts/{id}", delete(disconnect))
        .route(
            "/connections/accounts/{id}/actions",
            get(tools::actions).put(tools::save_actions),
        )
        .route(
            "/connections/accounts/{id}/google-docs/{document}",
            get(tools::google_doc_preview),
        )
        .layer(map_response(|mut response: Response| async move {
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                "no-store".parse().expect("static header"),
            );
            response
        }))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    service: String,
    display_name: String,
    auth_types: Vec<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(
        default,
        rename(deserialize = "actions", serialize = "tools"),
        deserialize_with = "preview_provider_tools"
    )]
    tools: Option<ToolPreview>,
    #[serde(default, skip_serializing)]
    homepage_url: Option<String>,
    #[serde(default, skip_serializing)]
    auth: Vec<Value>,
    #[serde(default, skip_serializing)]
    setup: Vec<Value>,
    #[serde(skip_deserializing)]
    connection_mode: ConnectionMode,
}

#[derive(Serialize)]
struct ToolPreview {
    count: usize,
    examples: Vec<String>,
}

fn preview_provider_tools<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<ToolPreview>, D::Error> {
    #[derive(Deserialize)]
    struct ToolName {
        name: Option<String>,
    }
    Ok(
        Option::<Vec<ToolName>>::deserialize(input)?.map(|tools| ToolPreview {
            count: tools.len(),
            examples: tools
                .into_iter()
                .filter_map(|tool| tool.name)
                .filter(|name| !name.trim().is_empty())
                .take(2)
                .collect(),
        }),
    )
}

#[derive(Default, Serialize)]
#[serde(rename_all = "snake_case")]
enum ConnectionMode {
    Enable,
    Connect,
    AddCredentials,
    #[serde(rename = "setup_oauth")]
    SetupOAuth,
    #[default]
    Details,
}

impl Provider {
    fn with_setup(mut self, details: &Value) -> Self {
        self.setup = details["auth"].as_array().cloned().unwrap_or_default();
        self
    }

    fn mode(&self, config: Option<&Value>, presets: &oauth::PublicClients) -> ConnectionMode {
        if self.auth_types.iter().any(|kind| kind == "no_auth") {
            return ConnectionMode::Enable;
        }
        let oauth = self.auth_types.iter().any(|kind| kind == "oauth2");
        if oauth
            && config.is_some_and(oauth::local_source)
            && (config.is_some_and(|value| value["configured"] == true) || presets.available(self))
        {
            return ConnectionMode::Connect;
        }
        if GOOGLE_SERVICES.contains(&self.service.as_str()) {
            return ConnectionMode::SetupOAuth;
        }
        if self
            .auth_types
            .iter()
            .any(|kind| matches!(kind.as_str(), "api_key" | "custom_credential"))
        {
            ConnectionMode::AddCredentials
        } else if oauth {
            ConnectionMode::SetupOAuth
        } else {
            ConnectionMode::Details
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    id: String,
    service: String,
    alias: String,
    auth_type: String,
    status: String,
    display_name: String,
    #[serde(default, skip_serializing)]
    scope: Option<String>,
}

async fn inventory(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let manager = manager(&state, &headers)?;
    let (mut providers, accounts, configs): (Vec<Provider>, Vec<Account>, Vec<Value>) = tokio::try_join!(
        manager.request(Method::GET, "/api/providers", None),
        manager.accounts(),
        manager.request(Method::GET, "/api/oauth/configs", None),
    )?;
    let configs: BTreeMap<_, _> = configs
        .iter()
        .filter_map(|row| Some((row["service"].as_str()?, row)))
        .collect();
    for provider in &mut providers {
        provider.connection_mode = provider.mode(
            configs.get(provider.service.as_str()).copied(),
            &manager.public_clients,
        );
    }
    providers.sort_unstable_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
    });
    Ok(Json(
        json!({ "providers": providers, "accounts": accounts }),
    ))
}

async fn setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    RoutePath(service): RoutePath<String>,
) -> Result<Json<Value>, ApiError> {
    let manager = manager(&state, &headers)?;
    let (details, provider) =
        tokio::try_join!(manager.provider_setup(&service), manager.provider(&service))?;
    let provider = provider.with_setup(&details);
    let mut client = details["oauthClient"].clone();
    if let Some(client) = client.as_object_mut() {
        let source: Value = manager
            .request(
                Method::GET,
                &format!("/api/oauth/sources/{}", segment(&service)?),
                None,
            )
            .await?;
        let local = source["mode"] == "local";
        client.insert("local".into(), json!(local));
        client.insert(
            "automatic".into(),
            json!(local && manager.public_clients.available(&provider)),
        );
    }
    Ok(Json(
        json!({ "auth": details["auth"], "oauthClient": client, "homepageUrl": provider.homepage_url }),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClientSetup {
    client_id: String,
    client_secret: Option<String>,
    #[serde(default)]
    extra: BTreeMap<String, String>,
    #[serde(default)]
    secret_extra: BTreeMap<String, String>,
    #[serde(default)]
    share_google: bool,
}

async fn save_client(
    State(state): State<AppState>,
    headers: HeaderMap,
    RoutePath(service): RoutePath<String>,
    Json(client): Json<ClientSetup>,
) -> Result<StatusCode, ApiError> {
    let manager = manager(&state, &headers)?;
    if client.client_id.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Enter an OAuth client ID.",
        ));
    }
    let _edit = manager.oauth_edit.lock().await;
    let mut services = vec![service.as_str()];
    if client.share_google
        && GOOGLE_SERVICES.contains(&service.as_str())
        && client
            .client_secret
            .as_deref()
            .is_some_and(|secret| !secret.is_empty())
    {
        for &other in GOOGLE_SERVICES.iter().filter(|&&other| other != service) {
            let current: Value = manager
                .request(Method::GET, &format!("/v1/providers/{other}/setup"), None)
                .await?;
            if current["oauthClient"]["configured"] == false {
                services.push(other);
            }
        }
    }
    for &service in &services {
        manager.require_local_oauth(service).await?;
    }
    for service in services {
        let mut body = json!({
            "clientId": client.client_id,
            "extra": client.extra,
            "secretExtra": client.secret_extra
        });
        if let Some(secret) = client
            .client_secret
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            body["clientSecret"] = json!(secret);
        }
        if service == "gmail" {
            body["requestedScopes"] = json!([GMAIL_SEND]);
        }
        let _: Value = manager
            .request(
                Method::PUT,
                &format!("/api/oauth/configs/{}", segment(service)?),
                Some(body),
            )
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CredentialKind {
    ApiKey,
    CustomCredential,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialSetup {
    kind: CredentialKind,
    values: BTreeMap<String, String>,
    account: Option<String>,
}

async fn save_credentials(
    State(state): State<AppState>,
    headers: HeaderMap,
    RoutePath(service): RoutePath<String>,
    Json(mut form): Json<CredentialSetup>,
) -> Result<StatusCode, ApiError> {
    let manager = manager(&state, &headers)?;
    let (kind, auth_type) = match form.kind {
        CredentialKind::ApiKey => ("api-key", "api_key"),
        CredentialKind::CustomCredential => ("custom-credential", "custom_credential"),
    };
    let parent = if let Some(id) = form.account.as_deref() {
        let account = manager.account(id).await?;
        if account.service != service || account.auth_type != auth_type {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "The account does not match this credential type.",
            ));
        }
        format!("/v1/connections/by-id/{}", segment(id)?)
    } else {
        format!("/v1/connections/{}", segment(&service)?)
    };
    let setup = manager.provider_setup(&service).await?;
    validate_credential_values(&setup, auth_type, &form.values)?;
    let body = match form.kind {
        CredentialKind::ApiKey => {
            let key = form
                .values
                .remove("apiKey")
                .filter(|value| !value.trim().is_empty())
                .ok_or(ApiError(StatusCode::BAD_REQUEST, "Enter an API key."))?;
            json!({ "apiKey": key, "extra": form.values })
        }
        CredentialKind::CustomCredential => json!({ "values": form.values }),
    };
    let _: Value = manager
        .request(
            Method::POST,
            &format!("{parent}/connect/{kind}"),
            Some(body),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn validate_credential_values(
    setup: &Value,
    auth_type: &str,
    values: &BTreeMap<String, String>,
) -> Result<(), ApiError> {
    let matches = setup["auth"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|option| option["type"] == auth_type);
    for option in matches {
        let Some(fields) = option["fields"].as_array() else {
            continue;
        };
        let declared = values
            .keys()
            .all(|key| fields.iter().any(|field| field["key"] == key.as_str()));
        let valid = fields.iter().all(|field| {
            let value = field["key"]
                .as_str()
                .and_then(|key| values.get(key))
                .filter(|value| !value.trim().is_empty());
            match value {
                Some(value) => {
                    field["inputType"] != "json" || serde_json::from_str::<Value>(value).is_ok()
                }
                None => {
                    field["required"] != true
                        || field["defaultValue"]
                            .as_str()
                            .is_some_and(|value| !value.trim().is_empty())
                }
            }
        });
        if declared && valid {
            return Ok(());
        }
    }
    Err(ApiError(
        StatusCode::BAD_REQUEST,
        "Enter the required credential fields and check the format of JSON values.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_includes_tool_count_and_examples_without_the_full_schemas() {
        let mut source = json!({"service":"example","displayName":"Example","authTypes":[],
            "actions":[{"name":"search_records","inputSchema":{}},{"name":"get_record"},{"name":"add_record"}]});
        let provider: Provider = serde_json::from_value(source.clone()).unwrap();
        let card = serde_json::to_value(provider).unwrap();
        assert_eq!(
            card["tools"],
            json!({"count":3,"examples":["search_records","get_record"]})
        );
        assert!(card.get("actions").is_none());
        source.as_object_mut().unwrap().remove("actions");
        assert!(
            serde_json::from_value::<Provider>(source)
                .unwrap()
                .tools
                .is_none()
        );
    }

    #[test]
    fn credential_validation_uses_provider_requirements_and_types() {
        let setup = json!({"auth":[{"type":"custom_credential", "fields":[
            {"key":"key", "inputType":"password", "required":true},
            {"key":"tenant", "inputType":"text", "required":true, "defaultValue":"common"},
            {"key":"scope", "inputType":"json", "required":false}
        ]}]});
        let mut values = BTreeMap::from([("key".into(), "fixture".into())]);
        assert!(validate_credential_values(&setup, "custom_credential", &values).is_ok());
        values.insert("scope".into(), "[{}]".into());
        assert!(validate_credential_values(&setup, "custom_credential", &values).is_ok());
        values.insert("scope".into(), "invalid JSON".into());
        assert!(validate_credential_values(&setup, "custom_credential", &values).is_err());
        assert!(validate_credential_values(&setup, "custom_credential", &BTreeMap::new()).is_err());
        assert!(validate_credential_values(&setup, "api_key", &values).is_err());
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OAuthRequest {
    service: String,
    account: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Authorization {
    authorization_url: String,
    connection_request_id: String,
}

async fn start_oauth(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<OAuthRequest>,
) -> Result<Json<Authorization>, ApiError> {
    let manager = manager(&state, &headers)?;
    let _edit = manager.oauth_edit.lock().await;
    manager.require_local_oauth(&request.service).await?;
    let mut callback = None;
    let path = if let Some(id) = request.account {
        let account = manager.account(&id).await?;
        if account.service != request.service || account.auth_type != "oauth2" {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "The account does not match this OAuth provider.",
            ));
        }
        // A connection keeps its original source when it reconnects. Only let local
        // OpenConnector serve the authentication UI for already connected accounts.
        manager.verify_local_account(&account).await?;
        format!("/v1/connections/by-id/{}/connect", segment(&id)?)
    } else {
        callback = manager.provision_public_client(&request.service).await?;
        format!("/v1/connections/{}/connect", segment(&request.service)?)
    };
    let authorization: Authorization = manager
        .request(Method::POST, &path, Some(json!({})))
        .await?;
    let url = Url::parse(&authorization.authorization_url)
        .ok()
        .filter(|url| {
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
        });
    let url = url.ok_or(ApiError(
        StatusCode::BAD_GATEWAY,
        "OpenConnector returned an invalid sign-in URL.",
    ))?;
    if let Some(callback) = callback {
        oauth::verify_authorization(&url, &callback)?;
    }
    Ok(Json(authorization))
}

impl Manager {
    async fn verify_local_account(&self, account: &Account) -> Result<(), ApiError> {
        self.require_local_oauth(&account.service).await?;
        let summaries: Vec<Value> = self.request(Method::GET, "/api/connections", None).await?;
        let summary = summaries
            .iter()
            .find(|value| value["id"] == account.id)
            .ok_or(ApiError(
                StatusCode::NOT_FOUND,
                "This connection is no longer available.",
            ))?;
        let source = &summary["oauthSource"];
        if !source.is_null() && source != "local" && source["mode"] != "local" {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "This account uses a hosted OAuth source.",
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
struct RequestStatus {
    status: String,
}

async fn request_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<String>,
) -> Result<Json<RequestStatus>, ApiError> {
    let manager = manager(&state, &headers)?;
    Ok(Json(
        manager
            .request(
                Method::GET,
                &format!("/v1/connection-requests/{}", segment(&id)?),
                None,
            )
            .await?,
    ))
}

async fn disconnect(
    State(state): State<AppState>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<String>,
) -> Result<StatusCode, ApiError> {
    let manager = manager(&state, &headers)?;
    let account = manager.account(&id).await?;
    if account.auth_type == "no_auth" {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Revoke the action grant for this service instead.",
        ));
    }
    manager.set_actions(&account, Default::default()).await?;
    let _: Value = manager
        .request(
            Method::DELETE,
            &format!("/api/connections/{}", segment(&account.service)?),
            Some(json!({"connectionName": account.alias})),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
