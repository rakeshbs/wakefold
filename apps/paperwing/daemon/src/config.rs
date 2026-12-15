//! On-disk daemon configuration and the host tool catalog.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod catalog;
pub(crate) mod management;
#[cfg(test)]
mod tests;
use serde::{Deserialize, Serialize};
use wakefold::{Provider, RunOptions, SendMessage, SharedSkill, TimerWait, Tool, WaitForMessage};

use crate::DaemonError;
use crate::mcp::{McpServer, ServerConfig};
use crate::openconnector;
#[cfg(feature = "sandbox")]
use crate::sandbox::{self, Sandbox, SandboxedCommand};
use catalog::Catalog;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    #[serde(skip)]
    directory: PathBuf,
    #[serde(skip)]
    path: PathBuf,
    #[serde(default)]
    allow_mcp_configuration: bool,
    pub(crate) state_directory: PathBuf,
    #[serde(default)]
    attachment_limits: wakefold_chat_ui::AttachmentLimits,
    #[serde(default = "default_bind")]
    pub(crate) bind: SocketAddr,
    pub(crate) remote: Option<crate::remote::RemoteConfig>,
    #[serde(default = "default_concurrency")]
    max_concurrent: NonZeroUsize,
    // Accept configurations saved when background checkpointing was optional.
    #[serde(default, rename = "background_checkpoints")]
    _legacy_background_checkpoints: bool,
    #[serde(default)]
    skills: BTreeMap<String, SkillConfig>,
    #[serde(default)]
    mcp_servers: BTreeMap<String, ServerConfig>,
    #[serde(default = "openconnector::installed_config")]
    openconnector: Option<openconnector::Config>,
    /// Ask the default model for a short title for each new chat.
    #[serde(default = "enabled")]
    chat_titles: bool,
    #[cfg(feature = "sandbox")]
    #[serde(default = "sandbox::desktop_default")]
    sandbox: Option<sandbox::Config>,
    defaults: wakefold::AgentSettings,
}

impl Config {
    pub(crate) fn load(path: &Path) -> Result<Self, DaemonError> {
        let path = path.canonicalize()?;
        let mut config: Self = serde_json::from_slice(&std::fs::read(&path)?)?;
        config.validate_skill_names()?;
        config.directory = path
            .parent()
            .expect("the canonical configuration file has a parent")
            .to_owned();
        if config.state_directory.is_relative() {
            config.state_directory = config.directory.join(config.state_directory);
        }
        config.path = path;
        Ok(config)
    }

    fn validate_skill_names(&self) -> Result<(), DaemonError> {
        for (name, skill) in &self.skills {
            if !valid_name(name) {
                return Err(format!("invalid skill name {name:?}").into());
            }
            let mut names = BTreeSet::new();
            for tool in &skill.tools {
                let local = tool.local_name();
                if !valid_name(local) {
                    return Err(format!("invalid local tool name {local:?} in skill {name}").into());
                }
                if !names.insert(local) {
                    return Err(format!("duplicate tool {name}.{local}").into());
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn default_bind() -> SocketAddr {
    (Ipv4Addr::LOCALHOST, 8700).into()
}

fn enabled() -> bool {
    true
}

fn default_concurrency() -> NonZeroUsize {
    NonZeroUsize::new(4).expect("default concurrency is nonzero")
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SkillConfig {
    description: String,
    tools: Vec<ToolConfig>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ToolConfig {
    TimerWait,
    SendMessage,
    WaitForMessage,
    Mcp {
        server: String,
        tool: String,
        name: Option<String>,
    },
    #[cfg(feature = "sandbox")]
    SandboxCommand {
        name: String,
        description: String,
        command: String,
        #[serde(default)]
        args: Vec<String>,
        parameters: serde_json::Value,
    },
}

impl ToolConfig {
    fn local_name(&self) -> &str {
        match self {
            Self::TimerWait => "wait",
            Self::SendMessage => "send",
            Self::WaitForMessage => "receive",
            Self::Mcp { tool, name, .. } => name.as_deref().unwrap_or(tool),
            #[cfg(feature = "sandbox")]
            Self::SandboxCommand { name, .. } => name,
        }
    }
}

pub(crate) struct RegisteredSkill {
    pub(crate) description: String,
    pub(crate) tools: Vec<Box<dyn Tool>>,
}

pub(crate) struct SharedProfile {
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) grants: BTreeMap<String, wakefold::ToolGrant>,
    pub(crate) options: RunOptions,
    pub(crate) root_skills: Arc<[SharedSkill]>,
    pub(crate) child_skills: Arc<[SharedSkill]>,
}

pub(crate) struct Runtime {
    #[cfg(feature = "sandbox")]
    pub(crate) live: Option<Arc<crate::api::live::Dashboards>>,
    pub(crate) schedules: crate::api::schedules::Schedules,
    pub(crate) attachment_limits: wakefold_chat_ui::AttachmentLimits,
    pub(crate) chat_models: BTreeMap<&'static str, Arc<dyn Provider>>,
    pub(crate) remote: Option<crate::remote::Remote>,
    pub(crate) state_directory: PathBuf,
    pub(crate) bind: SocketAddr,
    pub(crate) max_concurrent: NonZeroUsize,
    pub(crate) defaults: wakefold::AgentSettings,
    pub(crate) profiles: BTreeMap<wakefold::AgentSettings, SharedProfile>,
    pub(crate) mcp_servers: BTreeMap<String, McpServer>,
    openconnector: Option<openconnector::Companion>,
    pub(crate) connections: Option<Arc<crate::api::connections::Manager>>,
    pub(crate) chat_titles: bool,
    #[cfg(feature = "sandbox")]
    pub(crate) sandbox: Option<Arc<Sandbox>>,
    pub(crate) management: std::sync::Arc<management::McpManagement>,
    pub(crate) writer: wakefold::WorkspaceWriter,
    pub(crate) execution: wakefold::WorkspaceExecution,
}

async fn register_configured_skills(
    skills: &mut BTreeMap<String, RegisteredSkill>,
    configured: BTreeMap<String, SkillConfig>,
    definitions: &BTreeMap<String, ServerConfig>,
    directory: &Path,
    #[cfg(feature = "sandbox")] sandbox: Option<&Arc<Sandbox>>,
) -> Result<BTreeMap<String, McpServer>, DaemonError> {
    let mut mcp_servers = BTreeMap::new();
    for (name, skill) in configured {
        let mut tools: Vec<Box<dyn Tool>> = Vec::new();
        for tool in skill.tools {
            tools.push(match tool {
                ToolConfig::TimerWait => Box::new(TimerWait),
                ToolConfig::SendMessage => Box::new(SendMessage),
                ToolConfig::WaitForMessage => Box::new(WaitForMessage),
                ToolConfig::Mcp {
                    server,
                    tool,
                    name: local_name,
                } => {
                    let connection = match mcp_servers.entry(server.clone()) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => {
                            let definition = definitions.get(&server).ok_or_else(|| {
                                format!("skill {name} references unknown MCP server {server}")
                            })?;
                            let connection =
                                McpServer::start(&server, definition, directory).await?;
                            entry.insert(connection)
                        }
                    };
                    connection.tool(&server, tool, local_name)?
                }
                #[cfg(feature = "sandbox")]
                ToolConfig::SandboxCommand {
                    name,
                    description,
                    command,
                    args,
                    parameters,
                } => {
                    let sandbox = sandbox
                        .cloned()
                        .ok_or("sandbox_command requires sandbox settings")?;
                    Box::new(SandboxedCommand::new(
                        name,
                        description,
                        command,
                        args,
                        parameters,
                        sandbox,
                    )?)
                }
            });
        }
        if skills
            .insert(
                name.clone(),
                RegisteredSkill {
                    description: skill.description,
                    tools,
                },
            )
            .is_some()
        {
            return Err(format!("duplicate skill {name}").into());
        }
    }
    Ok(mcp_servers)
}

impl Runtime {
    pub(crate) async fn build(
        mut config: Config,
        skills: BTreeMap<String, RegisteredSkill>,
        provider: impl FnMut(&str) -> Result<Box<dyn Provider>, DaemonError>,
    ) -> Result<Self, DaemonError> {
        if config.remote.is_none() && !config.bind.ip().is_loopback() {
            return Err("daemon bind address must be loopback".into());
        }
        let remote = config
            .remote
            .take()
            .map(|settings| settings.load(&config.directory))
            .transpose()?;
        // Own the state directory before starting the configured server processes.
        let execution = wakefold::WorkspaceExecution::acquire(&config.state_directory)?;
        crate::private_workspace::migrate(&config.state_directory)?;

        let openconnector = match config.openconnector.take() {
            Some(settings) => {
                settings
                    .start(&config.directory, &config.state_directory)
                    .await?
            }
            None => None,
        };
        let connections = openconnector
            .as_ref()
            .filter(|_| remote.is_none())
            .and_then(|companion| {
                match companion.manager(&config.directory, &config.state_directory) {
                    Ok(manager) => Some(Arc::new(manager)),
                    Err(error) => {
                        tracing::warn!(%error, "could not enable local Connections management");
                        None
                    }
                }
            });
        // Keep the lock while stopping the companion if runtime construction fails.
        match Self::build_locked(
            config,
            remote,
            skills,
            provider,
            execution.clone(),
            connections,
        )
        .await
        {
            Ok(mut runtime) => {
                runtime.openconnector = openconnector;
                Ok(runtime)
            }
            Err(error) => {
                if let Some(companion) = openconnector {
                    companion.stop().await;
                }
                Err(error)
            }
        }
    }

    async fn build_locked(
        config: Config,
        remote: Option<crate::remote::Remote>,
        mut skills: BTreeMap<String, RegisteredSkill>,
        mut provider: impl FnMut(&str) -> Result<Box<dyn Provider>, DaemonError>,
        execution: wakefold::WorkspaceExecution,
        connections: Option<Arc<crate::api::connections::Manager>>,
    ) -> Result<Self, DaemonError> {
        let mut management = management::McpManagement::new(&config);
        let configured: BTreeSet<_> = config.skills.keys().cloned().collect();
        let mut sources = BTreeSet::new();
        #[cfg(feature = "sandbox")]
        let mut bindings = Vec::new();
        for (name, skill) in &skills {
            for tool in &skill.tools {
                sources.insert(format!("{name}.{}", tool.spec().name));
            }
        }
        for (name, skill) in &config.skills {
            for tool in &skill.tools {
                if matches!(tool, ToolConfig::Mcp { .. }) {
                    sources.insert(format!("{name}.{}", tool.local_name()));
                    #[cfg(feature = "sandbox")]
                    if let ToolConfig::Mcp {
                        server,
                        tool: remote,
                        ..
                    } = tool
                    {
                        bindings.push((
                            format!("{name}.{}", tool.local_name()),
                            server.clone(),
                            remote.clone(),
                        ));
                    }
                }
            }
        }
        let schedules = crate::api::schedules::Schedules::open(&config.state_directory, sources)?;
        let publish = crate::package::Publish {
            #[cfg(feature = "sandbox")]
            read_peers: config
                .sandbox
                .as_ref()
                .map(|settings| settings.read_peers.clone())
                .unwrap_or_default(),
            #[cfg(not(feature = "sandbox"))]
            read_peers: BTreeMap::new(),
        };
        #[cfg(feature = "sandbox")]
        let sandbox = match config.sandbox {
            Some(settings) => Some(Arc::new(
                Sandbox::new(settings, &config.state_directory).await?,
            )),
            None => None,
        };
        let mcp_servers = register_configured_skills(
            &mut skills,
            config.skills,
            &config.mcp_servers,
            &config.directory,
            #[cfg(feature = "sandbox")]
            sandbox.as_ref(),
        )
        .await?;
        if skills.contains_key("project") {
            return Err("The project skill name is reserved for Paperwing project memory.".into());
        }
        for (name, skill) in &mut skills {
            schedules.projects.guard(name, skill, &schedules.tools);
        }
        let mut defaults = config.defaults;
        #[cfg(feature = "sandbox")]
        let live = if let Some(sandbox) = &sandbox {
            let allowed = |name: &str| {
                defaults.tool_grants.get(name) != Some(&wakefold::ToolGrant::RequireApproval)
            };
            let manager = connections.clone().filter(|_| {
                allowed("openconnector.execute_action") && !skills.contains_key("openconnector")
            });
            let mut service = crate::api::live::Dashboards::new(
                &config.state_directory,
                sandbox.clone(),
                manager,
                schedules.projects.clone(),
            );
            for (name, server, remote) in bindings {
                let connection = &mcp_servers[&server];
                if allowed(&name) && connection.read_only(&remote) {
                    let reader = connection.tool(&server, remote.clone(), Some("read".into()))?;
                    service.add_read(name, server, remote, reader);
                }
            }
            Some(Arc::new(service))
        } else {
            None
        };
        // The workspace lock is held. Chat tools, HTTP and the calendar clock
        // must serialize schedule changes on this same registered writer.
        let writer = wakefold::WorkspaceWriter::open(&config.state_directory)?;
        let schedule_skill = crate::api::schedules::skill::skill(
            schedules.clone(),
            writer.clone(),
            connections.clone(),
        );
        let catalog = Catalog::build(
            skills,
            &mut defaults,
            publish,
            connections.as_ref(),
            (schedule_skill, schedules.projects.clone()),
            #[cfg(feature = "sandbox")]
            live.as_ref(),
            #[cfg(feature = "sandbox")]
            sandbox.as_ref(),
        )?;
        management.capture_catalog(&mcp_servers, catalog.reserved_names(&configured));

        let saved = wakefold::WorkspaceStore::open_read_only(&config.state_directory)?
            .active_agent_settings()?;
        let mut profiles = BTreeMap::new();
        for settings in saved.into_iter().chain(std::iter::once(defaults.clone())) {
            if let Entry::Vacant(entry) = profiles.entry(settings) {
                let settings = entry.key();
                let provider = Arc::from(provider(&settings.model)?);
                let profile = catalog.profile(settings, &defaults, provider);
                entry.insert(profile);
            }
        }
        Ok(Self {
            chat_models: BTreeMap::new(),
            #[cfg(feature = "sandbox")]
            live,
            schedules,
            attachment_limits: config.attachment_limits,
            management: Arc::new(management),
            remote,
            state_directory: config.state_directory,
            bind: config.bind,
            max_concurrent: config.max_concurrent,
            defaults,
            profiles,
            mcp_servers,
            openconnector: None,
            connections,
            chat_titles: config.chat_titles,
            #[cfg(feature = "sandbox")]
            sandbox,
            writer,
            execution,
        })
    }

    pub(crate) async fn close_tools(&mut self) {
        for (name, server) in &mut self.mcp_servers {
            server.close(name).await;
        }
        if let Some(companion) = self.openconnector.take() {
            companion.stop().await;
        }
    }
}
