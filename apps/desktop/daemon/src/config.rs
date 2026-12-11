//! On-disk daemon configuration and the host tool catalog.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) mod management;
#[cfg(test)]
mod tests;
use serde::{Deserialize, Serialize};
use wakefold::{Provider, RunOptions, SendMessage, TimerWait, Tool, ToolGrant, WaitForMessage};

use crate::DaemonError;
use crate::chat_ui::{OPENUI_LEGACY_TOOL, OPENUI_SKILL, OPENUI_TOOL};
use crate::download;
use crate::mcp::{McpServer, ServerConfig};
use crate::openconnector;
#[cfg(feature = "sandbox")]
use crate::sandbox::{self, Sandbox, SandboxedCommand};

const PAPERWING_INSTRUCTIONS: &str = "\nBefore using tools, give a short public progress update about what you are \
     doing. Use commentary for progress and keep private reasoning private.\n\
     Run a script for calculations and data transformations, including filtering rows by \
     field value, applying conditional field updates, and aggregating data. Base your answer \
     on the script's output. Use a short inline script for quick calculations.\n\
     Process the full dataset from a workspace file. Read existing source files directly \
     and save datasets supplied inline to a file before analyzing them. To understand the \
     format, inspect the schema or header first and preview only a small subset of the \
     records when useful. Limit both the record count and total output size. Keep the full \
     dataset and detailed results in workspace files. Bring only schemas, bounded previews, \
     summary statistics, and file paths into model context. Save scripts for large datasets \
     or multi-step calculations in the workspace.\n\
     If script execution is unavailable, tell the user which calculation or transformation \
     could not be run.";

const GUIDES: &[(&str, &str, &str)] = &[
    (
        "webapp",
        "Create and iterate on browser apps with multi-file source, live previews, and downloadable revisions.",
        include_str!("../skills/webapp/SKILL.md"),
    ),
    (
        "dashboard",
        "Build and revise an interactive HTML dashboard with separate JSON data and a live preview.",
        include_str!("../skills/dashboard/SKILL.md"),
    ),
    (
        "pdf",
        "Create and revise PDF documents from editable source using Python or another offline compiler.",
        include_str!("../skills/pdf/SKILL.md"),
    ),
];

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
    pub(crate) options: RunOptions,
}

pub(crate) struct Runtime {
    pub(crate) chat_models: BTreeMap<&'static str, Arc<dyn Provider>>,
    pub(crate) remote: Option<crate::remote::Remote>,
    pub(crate) state_directory: PathBuf,
    pub(crate) bind: SocketAddr,
    pub(crate) max_concurrent: NonZeroUsize,
    pub(crate) skills: BTreeMap<String, wakefold::SharedSkill>,
    pub(crate) defaults: wakefold::AgentSettings,
    pub(crate) guides: BTreeMap<&'static str, &'static str>,
    pub(crate) profiles: BTreeMap<wakefold::AgentSettings, SharedProfile>,
    pub(crate) mcp_servers: BTreeMap<String, McpServer>,
    openconnector: Option<openconnector::Companion>,
    pub(crate) connections: Option<Arc<crate::api::connections::Manager>>,
    pub(crate) managed_openconnector: bool,
    pub(crate) built_in_openui: bool,
    pub(crate) built_in_workspace: bool,
    pub(crate) chat_titles: bool,
    #[cfg(feature = "sandbox")]
    pub(crate) sandbox: Option<Arc<Sandbox>>,
    pub(crate) management: std::sync::Arc<management::McpManagement>,
    pub(crate) writer: wakefold::WorkspaceWriter,
    pub(crate) execution: wakefold::WorkspaceExecution,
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
        use crate::api::connections::tools;
        let mut management = management::McpManagement::new(&config);
        let configured: BTreeSet<_> = config.skills.keys().cloned().collect();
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
        let mut mcp_servers = BTreeMap::new();
        for (name, skill) in config.skills {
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
                                let definition =
                                    config.mcp_servers.get(&server).ok_or_else(|| {
                                        format!(
                                            "skill {name} references unknown MCP server {server}"
                                        )
                                    })?;
                                let connection =
                                    McpServer::start(&server, definition, &config.directory)
                                        .await?;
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
                            .clone()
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
        skills
            .entry("ui".into())
            .or_insert_with(crate::chat_ui::skill);
        skills
            .entry("artifacts".into())
            .or_insert_with(|| crate::files::skill(publish));
        let built_in_openui = if let Entry::Vacant(slot) = skills.entry(OPENUI_SKILL.into()) {
            slot.insert(crate::chat_ui::openui_skill());
            true
        } else {
            false
        };
        let managed_openconnector = if let (Some(manager), Entry::Vacant(slot)) =
            (connections.as_ref(), skills.entry(tools::SKILL.into()))
        {
            slot.insert(tools::skill(manager.clone()));
            true
        } else {
            false
        };
        let built_in_workspace = if let Entry::Vacant(slot) = skills.entry(download::SKILL.into()) {
            let skill = download::skill()?;
            #[cfg(feature = "sandbox")]
            let skill = if let Some(sandbox) = &sandbox {
                let mut skill = skill;
                let commands = sandbox::skill(sandbox.clone());
                skill.description.push_str(". ");
                skill.description.push_str(&commands.description);
                skill.tools.extend(commands.tools);
                skill
            } else {
                skill
            };
            slot.insert(skill);
            true
        } else {
            false
        };
        let mut defaults = config.defaults;
        defaults.instructions.push_str(PAPERWING_INSTRUCTIONS);
        // Initialize and migrate only after acquiring daemon.lock. All runtime
        // writers, including the scheduler, share this registered owner.
        let writer = wakefold::WorkspaceWriter::open(&config.state_directory)?;
        let saved = wakefold::WorkspaceStore::open_read_only(&config.state_directory)?
            .active_agent_settings()?;
        for (name, description, tools) in [
            (
                "agents",
                "Delegate self-contained work to child agents when parallel work would save time \
                 or an independent check would improve the result. Briefly tell the user what \
                 you’re delegating and proceed. Handle small edits and tightly coupled steps directly.",
                vec![Box::new(wakefold::SpawnAgent) as Box<dyn Tool>],
            ),
            (
                "mailbox",
                "Send messages, check replies, or wait for child outcomes",
                vec![
                    Box::new(SendMessage) as Box<dyn Tool>,
                    Box::new(WaitForMessage),
                ],
            ),
        ] {
            if skills
                .insert(
                    name.into(),
                    RegisteredSkill {
                        description: description.into(),
                        tools,
                    },
                )
                .is_some()
            {
                return Err(format!("{name} is a built-in dynamic agent skill").into());
            }
        }
        defaults.catalog = skills
            .iter()
            .map(|(name, s)| (name.clone(), s.description.clone()))
            .collect();
        if built_in_openui
            && let Some(previous) = defaults.tool_grants.get(OPENUI_LEGACY_TOOL).copied()
        {
            defaults
                .tool_grants
                .entry(OPENUI_TOOL.into())
                .or_insert(previous);
        }
        let mut grants = BTreeMap::new();
        for (name, skill) in &skills {
            for tool in &skill.tools {
                let qualified = format!("{name}.{}", tool.spec().name);
                let grant = defaults
                    .tool_grants
                    .remove(&qualified)
                    .unwrap_or(ToolGrant::Allow);
                if grants.insert(qualified.clone(), grant).is_some() {
                    return Err(format!("duplicate tool {qualified}").into());
                }
            }
        }
        if let Some(unknown) = defaults.tool_grants.keys().next() {
            return Err(format!("unknown tool {unknown}").into());
        }
        defaults.tool_grants = grants;
        let mut guides = BTreeMap::new();
        for &(name, description, instructions) in GUIDES {
            if name == "pdf" && !defaults.tool_grants.contains_key("workspace.run_command") {
                continue;
            }
            if let Entry::Vacant(entry) = defaults.catalog.entry(name.to_owned()) {
                entry.insert(description.into());
                guides.insert(name, instructions);
            }
        }
        let mut profiles = BTreeMap::new();
        for settings in saved.into_iter().chain(std::iter::once(defaults.clone())) {
            if let Entry::Vacant(entry) = profiles.entry(settings) {
                let settings = entry.key();
                // Apply current run limits to saved roots and their children too.
                let mut options = RunOptions::new(defaults.max_model_turns.get())
                    .with_token_budget(defaults.token_budget)
                    .with_tool_grants(
                        settings
                            .tool_grants
                            .iter()
                            .filter_map(|(name, saved)| {
                                let current = defaults.tool_grants.get(name)?;
                                let grant = if *current == ToolGrant::RequireApproval {
                                    *current
                                } else {
                                    *saved
                                };
                                Some((name.as_str(), grant))
                            })
                            .chain(tools::tool_names().into_iter().filter_map(|name| {
                                if managed_openconnector && !settings.tool_grants.contains_key(name)
                                {
                                    defaults.tool_grants.get(name).map(|grant| (name, *grant))
                                } else {
                                    None
                                }
                            }))
                            .chain(
                                defaults
                                    .tool_grants
                                    .get(download::TOOL)
                                    .filter(|_| {
                                        built_in_workspace
                                            && !settings.tool_grants.contains_key(download::TOOL)
                                    })
                                    .map(|grant| (download::TOOL, *grant)),
                            )
                            .chain(
                                defaults
                                    .tool_grants
                                    .get(OPENUI_TOOL)
                                    .filter(|_| {
                                        built_in_openui
                                            && !settings.tool_grants.contains_key(OPENUI_TOOL)
                                    })
                                    .map(|current| {
                                        let grant = if *current == ToolGrant::RequireApproval {
                                            *current
                                        } else {
                                            settings
                                                .tool_grants
                                                .get(OPENUI_LEGACY_TOOL)
                                                .copied()
                                                .unwrap_or(*current)
                                        };
                                        (OPENUI_TOOL, grant)
                                    }),
                            ),
                    );
                if let Some(limit) = settings.context_byte_budget {
                    options = options.with_context_byte_budget(limit.get());
                }
                let provider = Arc::from(provider(&settings.model)?);
                entry.insert(SharedProfile { provider, options });
            }
        }
        // Protect implicit tools and guides, including guides disabled by missing prerequisites.
        let reserved = skills
            .keys()
            .map(String::as_str)
            .chain(GUIDES.iter().map(|(name, ..)| *name))
            .filter(|name| !configured.contains(*name))
            .map(str::to_owned)
            .collect();
        management.capture_catalog(&mcp_servers, reserved);
        Ok(Self {
            chat_models: BTreeMap::new(),
            management: Arc::new(management),
            remote,
            state_directory: config.state_directory,
            bind: config.bind,
            max_concurrent: config.max_concurrent,
            skills: skills
                .into_iter()
                .map(|(name, skill)| {
                    let shared = wakefold::SharedSkill::new(&name, &skill.description, skill.tools);
                    (name, shared)
                })
                .collect(),
            defaults,
            guides,
            profiles,
            mcp_servers,
            openconnector: None,
            connections,
            managed_openconnector,
            built_in_openui,
            built_in_workspace,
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
