//! Extend the dashboard guide with live authoring and refresh tools.
use async_trait::async_trait;
use schemars::schema_for;
use sha2::{Digest, Sha256};
use wakefold::{ToolContext, ToolError, ToolSpec};

use super::*;
use crate::{config::RegisteredSkill, files};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    title: String,
    /// Exact source returned by dashboard.sources.
    source: Binding,
    /// Fixed read arguments, without account secrets.
    input: serde_json::Map<String, Value>,
    /// Agent-relative path of a standalone HTML page that fetches ./input.json.
    html_path: String,
    /// Agent-relative path of Python code reading JSON on stdin and printing one JSON object.
    script_path: String,
}

pub(crate) fn register(service: &Arc<Dashboards>) -> RegisteredSkill {
    RegisteredSkill {
        description:
            "Build a dashboard, create a live dashboard on Home from a connected read source, \
                      or refresh a live dashboard."
                .into(),
        tools: [Op::Sources, Op::List, Op::Create, Op::Refresh]
            .into_iter()
            .map(|op| Box::new(Handler(service.clone(), op)) as Box<dyn Tool>)
            .collect(),
    }
}

enum Op {
    Sources,
    List,
    Create,
    Refresh,
}
struct Handler(Arc<Dashboards>, Op);

impl Handler {
    async fn execute(&self, context: ToolContext, args: &Value) -> Result<Value> {
        let bad = ApiError(
            StatusCode::BAD_REQUEST,
            "Check the dashboard arguments against the tool schema.",
        );
        match self.1 {
            Op::Sources => Ok(self.0.sources().await),
            Op::List => Ok(json!({"dashboards":self.0.list().await?})),
            Op::Refresh => {
                let id = args["id"]
                    .as_str()
                    .and_then(|id| id.parse().ok())
                    .ok_or(bad)?;
                Ok(json!(self.0.refresh(id).await?))
            }
            Op::Create => {
                let spec = Create::deserialize(args).map_err(|_| bad)?;
                if spec.title.trim().is_empty()
                    || spec.title.chars().count() > 120
                    || serde_json::to_vec(&spec.input)
                        .map_err(ApiError::internal)?
                        .len()
                        > 64 * 1024
                {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Use a title up to 120 characters and read arguments up to 64 KiB.",
                    ));
                }
                let owner = context
                    .workspace()
                    .ok_or(ApiError(
                        StatusCode::BAD_REQUEST,
                        "A chat workspace is required.",
                    ))?
                    .clone();
                let chat = owner
                    .chat_root()
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.parse().ok())
                    .ok_or(MISSING)?;
                let key = context.tool_call_key().ok_or(MISSING)?;
                let mut bytes = [0_u8; 16];
                bytes.copy_from_slice(&Sha256::digest(key.as_bytes())[..16]);
                let id = ChatId::from_bytes(bytes);
                let (html, script) = tokio::task::spawn_blocking(
                    move || -> std::result::Result<_, crate::DaemonError> {
                        let dir = files::open_agent(&owner)?;
                        let private = crate::private_workspace::open(&owner)?;
                        let (_, _lock) = files::lock_workspace(&private)?;
                        Ok((
                            String::from_utf8(files::read(
                                &dir,
                                &spec.html_path,
                                crate::package::LIMIT,
                            )?)?,
                            String::from_utf8(files::read(&dir, &spec.script_path, 96 * 1024)?)?,
                        ))
                    },
                )
                .await
                .map_err(ApiError::internal)?
                .map_err(|_| {
                    ApiError(
                        StatusCode::BAD_REQUEST,
                        "Check the agent-relative HTML and Python paths, encoding and size.",
                    )
                })?;
                if !html.contains("input.json") || script.trim().is_empty() || script.contains('\0')
                {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Provide HTML that loads input.json and a nonempty Python script.",
                    ));
                }
                let source = match &spec.source {
                    Binding::Connection { account, action } => format!("{action} · {account}"),
                    Binding::Mcp { name, server, .. } => format!("{name} · {server}"),
                };
                let dashboard = Dashboard {
                    id,
                    chat,
                    title: spec.title,
                    source,
                    updated: 0,
                    revision: 1,
                    error: None,
                };
                let manifest = Manifest {
                    dashboard,
                    binding: spec.source,
                    input: Value::Object(spec.input),
                };
                Ok(json!(self.0.create(manifest, html, script).await?))
            }
        }
    }
}

#[async_trait]
impl Tool for Handler {
    fn spec(&self) -> ToolSpec {
        let empty = json!({"type":"object","additionalProperties":false});
        match self.1 {
            Op::Sources => ToolSpec::new(
                "sources",
                "List connected reads eligible for live dashboards.",
                empty,
            ),
            Op::List => ToolSpec::new(
                "list",
                "List live dashboards on this server, including IDs, sources and freshness.",
                empty,
            ),
            Op::Create => ToolSpec::new(
                "create",
                "Test a read and an offline Python transformation and save a live dashboard on Home. One-time approval covers this fixed source and script.",
                schema_for!(Create).to_value(),
            ),
            Op::Refresh => ToolSpec::new(
                "refresh",
                "Refresh one existing live dashboard by ID using its saved query and script.",
                json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}),
            ),
        }
    }

    async fn call(&self, args: &Value) -> std::result::Result<Value, ToolError> {
        self.call_with_context(ToolContext::default(), args).await
    }
    async fn call_with_context(
        &self,
        context: ToolContext,
        args: &Value,
    ) -> std::result::Result<Value, ToolError> {
        Ok(self
            .execute(context, args)
            .await
            .unwrap_or_else(|e| json!({"error":e.1})))
    }
}
