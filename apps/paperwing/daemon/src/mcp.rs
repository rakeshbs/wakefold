//! MCP tools backed by stdio or Streamable HTTP servers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, Implementation,
    ProtocolVersion, Tool as RemoteTool,
};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{ClientLifecycleMode, ClientServiceExt, Peer, RoleClient, ServiceExt};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::time::timeout;
use wakefold::{JsonValue, Tool, ToolError, ToolSpec};

use crate::DaemonError;

const START_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(7);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum ServerConfig {
    Stdio(StdioConfig),
    Http(HttpConfig),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct StdioConfig {
    command: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    inherit_env: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct HttpConfig {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bearer_token_env: Option<String>,
}

impl StdioConfig {
    fn command(&self, name: &str, directory: &Path) -> Result<Command, DaemonError> {
        if self.command.as_os_str().is_empty()
            || self.inherit_env.iter().any(|key| !valid_env_name(key))
        {
            return Err("Enter a server executable and valid environment variable names".into());
        }
        let command = if self.command.is_relative() && self.command.components().count() > 1 {
            directory.join(&self.command)
        } else {
            self.command.clone()
        };
        let mut command = Command::new(command);
        command
            .args(&self.args)
            .current_dir(directory)
            .env_clear()
            .kill_on_drop(true);
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        for variable in &self.inherit_env {
            let value = std::env::var_os(variable).ok_or_else(|| {
                format!("MCP server {name} requires environment variable {variable}")
            })?;
            command.env(variable, value);
        }
        Ok(command)
    }
}

fn valid_env_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}

impl HttpConfig {
    async fn connect(
        &self,
        client: ClientConfig,
    ) -> Result<RunningService<RoleClient, ClientConfig>, DaemonError> {
        let url = reqwest::Url::parse(&self.url)?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err("Enter an HTTP or HTTPS MCP URL without credentials or a fragment".into());
        }
        let loopback = url.host_str() == Some("localhost")
            || url
                .host_str()
                .and_then(|host| {
                    host.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .ok()
                })
                .is_some_and(|address| address.is_loopback());
        let mut config = StreamableHttpClientTransportConfig::with_uri(url.as_str());
        if let Some(variable) = &self.bearer_token_env {
            if !valid_env_name(variable) {
                return Err("Enter a valid bearer token environment variable name".into());
            }
            if url.scheme() != "https" && !loopback {
                return Err("Bearer authentication requires HTTPS or a loopback MCP URL".into());
            }
            let token = std::env::var(variable)
                .ok()
                .filter(|token| {
                    !token.trim().is_empty()
                        && reqwest::header::HeaderValue::from_str(token).is_ok()
                })
                .ok_or_else(|| format!("MCP bearer token is missing or invalid in {variable}"))?;
            config = config.auth_header(token);
        }
        let mut http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        if loopback {
            http = http.no_proxy();
        }
        connect_http(client, http.build()?, config).await
    }
}

async fn connect_http(
    client: ClientConfig,
    http: reqwest::Client,
    config: StreamableHttpClientTransportConfig,
) -> Result<RunningService<RoleClient, ClientConfig>, DaemonError> {
    let transport = StreamableHttpClientTransport::with_client(http, config);
    Ok(client
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Auto {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                legacy_version: Some(ProtocolVersion::V_2025_11_25),
            },
        )
        .await?)
}

pub(crate) async fn call_openconnector(
    origin: &str,
    bearer: String,
    arguments: JsonValue,
) -> Result<JsonValue, ToolError> {
    let client = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("paperwing", env!("CARGO_PKG_VERSION")),
    );
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ToolError::new("Could not initialize the local MCP client."))?;
    let config =
        StreamableHttpClientTransportConfig::with_uri(format!("{origin}/mcp")).auth_header(bearer);
    let mut service = timeout(START_TIMEOUT, connect_http(client, http, config))
        .await
        .map_err(|_| ToolError::new("OpenConnector MCP initialization timed out."))?
        .map_err(|_| {
            ToolError::new("Could not initialize OpenConnector MCP. Check the account grant.")
        })?;
    let result = call_mcp(service.peer(), "execute_action", &arguments).await;
    let _ = service.close_with_timeout(STOP_TIMEOUT).await;
    let result = result?;
    Ok(result.get("structuredContent").cloned().unwrap_or(result))
}

pub(crate) struct McpServer {
    service: RunningService<RoleClient, ClientConfig>,
    tools: BTreeMap<String, RemoteTool>,
}

impl McpServer {
    pub(crate) async fn start(
        name: &str,
        config: &ServerConfig,
        directory: &Path,
    ) -> Result<Self, DaemonError> {
        let client = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("wakefold", env!("CARGO_PKG_VERSION")),
        );
        let connect = async {
            let service = match config {
                ServerConfig::Stdio(config) => {
                    let transport = TokioChildProcess::new(config.command(name, directory)?)?;
                    client.serve(transport).await?
                }
                ServerConfig::Http(config) => config.connect(client).await?,
            };
            let discovered = service.list_all_tools().await?;
            let mut tools = BTreeMap::new();
            for tool in discovered {
                let remote_name = tool.name.to_string();
                if tools.insert(remote_name.clone(), tool).is_some() {
                    return Err(format!("server advertised {remote_name} more than once").into());
                }
            }
            Ok::<_, DaemonError>(Self { service, tools })
        };
        let server = timeout(START_TIMEOUT, connect)
            .await
            .map_err(|_| format!("MCP server {name} timed out during discovery"))?
            .map_err(|error| format!("could not initialize MCP server {name}: {error}"))?;
        tracing::info!(
            mcp_server = name,
            tool_count = server.tools.len(),
            "MCP tools discovered"
        );
        Ok(server)
    }

    #[cfg(feature = "sandbox")]
    pub(crate) fn read_only(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .and_then(|tool| tool.annotations.as_ref())
            .and_then(|a| a.read_only_hint)
            == Some(true)
    }

    pub(crate) fn discovered(&self) -> Vec<JsonValue> {
        self.tools.values().map(|tool| serde_json::json!({"name":tool.name, "description":tool.description, "parameters":tool.input_schema})).collect()
    }

    pub(crate) fn tool(
        &self,
        server_name: &str,
        remote_name: String,
        local_name: Option<String>,
    ) -> Result<Box<dyn Tool>, DaemonError> {
        let definition = self
            .tools
            .get(&remote_name)
            .ok_or_else(|| format!("MCP server {server_name} has no tool {remote_name}"))?;
        let local_name = local_name.unwrap_or_else(|| remote_name.clone());
        if !crate::config::valid_name(&local_name) {
            return Err(format!("MCP tool {remote_name} needs a Wakefold name using ASCII letters, numbers, underscores, or hyphens").into());
        }
        // Remote recovery hints cannot make a call safe to replay after a crash.
        let spec = ToolSpec::new(
            local_name,
            definition.description.as_deref().unwrap_or_default(),
            JsonValue::Object(definition.input_schema.as_ref().clone()),
        );
        Ok(Box::new(McpTool {
            client: self.service.peer().clone(),
            remote_name,
            spec,
        }))
    }

    pub(crate) async fn close(&mut self, name: &str) {
        if let Err(error) = self.service.close_with_timeout(STOP_TIMEOUT).await {
            tracing::warn!(mcp_server = name, %error, "MCP server shutdown failed");
        }
    }
}

struct McpTool {
    client: Peer<RoleClient>,
    remote_name: String,
    spec: ToolSpec,
}

#[cfg(test)]
mod tests;

#[async_trait]
impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn call(&self, arguments: &JsonValue) -> Result<JsonValue, ToolError> {
        call_mcp(&self.client, &self.remote_name, arguments).await
    }
}

async fn call_mcp(
    client: &Peer<RoleClient>,
    remote_name: &str,
    arguments: &JsonValue,
) -> Result<JsonValue, ToolError> {
    let Some(arguments) = arguments.as_object() else {
        return Ok(serde_json::json!({"error":"MCP arguments must be a JSON object"}));
    };
    let request =
        CallToolRequestParams::new(remote_name.to_owned()).with_arguments(arguments.clone());
    let response = timeout(CALL_TIMEOUT, client.call_tool_once(request))
        .await
        .map_err(|source| ToolError::with_source("MCP tool call timed out", source))?
        .map_err(|source| ToolError::with_source("MCP tool call failed", source))?;
    let CallToolResponse::Complete(mut result) = response else {
        return Err(ToolError::new(
            "MCP tool returned a task or requested additional input",
        ));
    };
    result.meta = None;
    serde_json::to_value(result)
        .map_err(|source| ToolError::with_source("could not serialize the MCP tool result", source))
}
