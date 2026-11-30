//! On-disk daemon configuration and the host tool catalog.

use std::collections::{BTreeMap, btree_map::Entry};
use std::fs::{self, File};
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

pub(crate) mod management;
use serde::{Deserialize, Serialize};
use wakefold::{Provider, RunOptions, SendMessage, TimerWait, Tool, ToolGrant, WaitForMessage};

use crate::DaemonError;
use crate::mcp::{McpServer, ServerConfig};
#[cfg(feature = "sandbox")]
use crate::sandbox::{self, Sandbox, SandboxedCommand};
#[cfg(feature = "sandbox")]
use std::sync::Arc;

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
    #[serde(default)]
    skills: BTreeMap<String, SkillConfig>,
    #[serde(default)]
    mcp_servers: BTreeMap<String, ServerConfig>,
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

pub(crate) struct RegisteredSkill {
    pub(crate) description: String,
    pub(crate) tools: Vec<Box<dyn Tool>>,
}

pub(crate) struct AuthoringGuide {
    pub(crate) description: &'static str,
    pub(crate) instructions: &'static str,
    pub(crate) legacy_tool: &'static str,
}

pub(crate) struct SharedProfile {
    pub(crate) provider: Box<dyn Provider>,
    pub(crate) options: RunOptions,
}

pub(crate) struct Runtime {
    pub(crate) remote: Option<crate::remote::Remote>,
    pub(crate) state_directory: PathBuf,
    pub(crate) bind: SocketAddr,
    pub(crate) max_concurrent: NonZeroUsize,
    pub(crate) skills: BTreeMap<String, RegisteredSkill>,
    pub(crate) defaults: wakefold::AgentSettings,
    pub(crate) guides: BTreeMap<&'static str, AuthoringGuide>,
    pub(crate) profiles: BTreeMap<wakefold::AgentSettings, SharedProfile>,
    pub(crate) mcp_servers: BTreeMap<String, McpServer>,
    pub(crate) chat_titles: bool,
    #[cfg(feature = "sandbox")]
    pub(crate) sandbox: Option<Arc<Sandbox>>,
    pub(crate) management: std::sync::Arc<management::McpManagement>,
    _state_lock: File,
}

impl Runtime {
    pub(crate) async fn build(
        config: Config,
        mut skills: BTreeMap<String, RegisteredSkill>,
        mut provider: impl FnMut(&str) -> Result<Box<dyn Provider>, DaemonError>,
    ) -> Result<Self, DaemonError> {
        if config.remote.is_none() && !config.bind.ip().is_loopback() {
            return Err("daemon bind address must be loopback".into());
        }
        let mut management =
            management::McpManagement::new(&config, skills.keys().cloned().collect());
        let remote = config
            .remote
            .map(|r| r.load(&config.directory))
            .transpose()?;
        // Own the state directory before starting the configured server processes.
        fs::create_dir_all(&config.state_directory)?;
        let state_lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(config.state_directory.join("daemon.lock"))?;
        state_lock
            .try_lock()
            .map_err(|error| format!("could not lock Wakefold state directory: {error}"))?;
        crate::private_workspace::migrate(&config.state_directory)?;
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
        let built_in_pdf = !skills.contains_key("pdf");
        let built_in_dashboard = !skills.contains_key("dashboard");
        skills.entry("pdf".into()).or_insert_with(crate::pdf::skill);
        skills
            .entry("dashboard".into())
            .or_insert_with(crate::dashboard::skill);
        skills
            .entry("artifacts".into())
            .or_insert_with(|| crate::files::skill(publish));
        #[cfg(feature = "sandbox")]
        if let Some(sandbox) = &sandbox {
            skills
                .entry("workspace".into())
                .or_insert_with(|| sandbox::skill(sandbox.clone()));
        }
        let mut defaults = config.defaults;
        // Keep explicit approval requirements when a built-in render tool replaces older tools.
        for (built_in, old, render) in [
            (built_in_pdf, ["pdf.create", "pdf.update"], "pdf.render"),
            (
                built_in_dashboard,
                ["dashboard.view", "dashboard.input"],
                "dashboard.render",
            ),
        ] {
            if built_in {
                for name in old {
                    if defaults.tool_grants.remove(name) == Some(ToolGrant::RequireApproval) {
                        defaults
                            .tool_grants
                            .insert(render.into(), ToolGrant::RequireApproval);
                    }
                }
            }
        }
        let saved =
            wakefold::WorkspaceStore::open(&config.state_directory)?.active_agent_settings()?;
        for (name, description, tools) in [
            (
                "agents",
                "Spawn independent subagents",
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
        // A saved catalog may still reference a renderer. Only those profiles
        // receive its handler. Explicit renderer approvals keep the gated path.
        let mut guides = BTreeMap::new();
        if built_in_dashboard {
            guides.insert("dashboard", crate::dashboard::GUIDE);
        }
        if built_in_pdf {
            guides.insert("pdf", crate::pdf::GUIDE);
        }
        defaults.tool_grants = grants.clone();
        for (name, guide) in &guides {
            let needs_command = *name == "pdf" && !grants.contains_key("workspace.run_command");
            if !needs_command && grants.get(guide.legacy_tool) == Some(&ToolGrant::Allow) {
                defaults.tool_grants.remove(guide.legacy_tool);
                defaults
                    .catalog
                    .insert((*name).into(), guide.description.into());
            }
        }
        let mut profiles = BTreeMap::new();
        for settings in saved.into_iter().chain(std::iter::once(defaults.clone())) {
            if let Entry::Vacant(entry) = profiles.entry(settings) {
                let settings = entry.key();
                // Apply current run limits to saved roots and their children too.
                let mut options = RunOptions::new(defaults.max_model_turns.get())
                    .with_token_budget(defaults.token_budget)
                    .with_tool_grants(settings.tool_grants.iter().filter_map(|(name, saved)| {
                        let current = grants.get(name)?;
                        let grant = if *current == ToolGrant::RequireApproval {
                            *current
                        } else {
                            *saved
                        };
                        Some((name.as_str(), grant))
                    }));
                if let Some(limit) = settings.context_byte_budget {
                    options = options.with_context_byte_budget(limit.get());
                }
                let provider = provider(&settings.model)?;
                entry.insert(SharedProfile { provider, options });
            }
        }
        management.capture_tools(&mcp_servers);
        Ok(Self {
            management: std::sync::Arc::new(management),
            remote,
            state_directory: config.state_directory,
            bind: config.bind,
            max_concurrent: config.max_concurrent,
            skills,
            defaults,
            guides,
            profiles,
            mcp_servers,
            chat_titles: config.chat_titles,
            #[cfg(feature = "sandbox")]
            sandbox,
            _state_lock: state_lock,
        })
    }
}
