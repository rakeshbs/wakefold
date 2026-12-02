//! Host-supplied skills and the tools activated during one run.

use std::collections::{BTreeMap, HashSet};
use std::fmt::{self, Write};

use serde_json::json;

use crate::{
    AgentId, JsonValue, ModelToolSpec, RunError, RunEvent, RunOptions, Tool, ToolCall, ToolContext,
    ToolError, ToolOutput, ToolRecovery, ToolResult, ToolSpec, WaitOn,
};

/// A named group of tools the agent can load together.
///
/// The loader shows the model the skill's name and short description at startup.
/// Tool names are local to their skill. Skill and local tool names may contain
/// ASCII letters, digits, underscores, and hyphens.
#[derive(Clone, Copy)]
pub struct Skill<'a> {
    name: &'a str,
    description: &'a str,
    tools: &'a [&'a dyn Tool],
    instructions: Option<&'a str>,
}

impl<'a> Skill<'a> {
    /// Name used to load this skill.
    pub fn name(&self) -> &str {
        self.name
    }

    /// Make these tools available to runs configured with this skill.
    pub fn new(name: &'a str, description: &'a str, tools: &'a [&'a dyn Tool]) -> Self {
        Self {
            name,
            description,
            tools,
            instructions: None,
        }
    }

    /// Load these workflow instructions on demand without granting any tools.
    pub fn guide(name: &'a str, description: &'a str, instructions: &'a str) -> Self {
        Self {
            name,
            description,
            tools: &[],
            instructions: Some(instructions),
        }
    }
}

impl fmt::Debug for Skill<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Skill")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("tool_count", &self.tools.len())
            .finish()
    }
}

pub(crate) const LOADER: &str = "load_skill";
const LOADER_RECOVERY: ToolRecovery = ToolRecovery::RetryAfterCrash;
pub(crate) const DISPATCHER: &str = "call_tool";

pub(crate) enum ToolExecution {
    /// Start a child and return its ID.
    SpawnAgent(String),
    /// Check for a matching message without waiting.
    CheckMailbox {
        from_agent_id: Option<AgentId>,
        completion_only: bool,
    },
    Completed(Vec<RunEvent>),
    PublishArtifact(crate::ArtifactPublication),
    Waiting(WaitOn),
    SendMessage {
        to_agent_id: AgentId,
        payload: JsonValue,
    },
}

struct AvailableSkill<'a> {
    tools: Vec<(ToolSpec, &'a dyn Tool)>,
    instructions: Option<&'a str>,
}

pub(crate) struct RunSkills<'a> {
    available: BTreeMap<&'a str, AvailableSkill<'a>>,
    loaded: Vec<String>,
    pub(crate) built_in_tool_specs: Vec<ModelToolSpec>,
    handlers: BTreeMap<String, (ToolRecovery, &'a dyn Tool)>,
}

impl<'a> RunSkills<'a> {
    pub(crate) fn new(skills: &[Skill<'a>], options: &RunOptions) -> Result<Self, RunError> {
        let mut available = BTreeMap::new();
        let mut description = String::from(
            "Load a skill by name to receive its instructions or tool definitions. Use call_tool with a returned name as tool_name and the tool arguments on subsequent turns. Available skills:",
        );
        for skill in skills {
            validate_name(skill.name)?;
            let mut tools = Vec::with_capacity(skill.tools.len());
            let mut names = HashSet::new();
            for &tool in skill.tools {
                let mut spec = tool.spec();
                validate_name(&spec.name)?;
                spec.name = format!("{}.{}", skill.name, spec.name);
                if !names.insert(spec.name.clone()) {
                    return Err(RunError::DuplicateToolName { name: spec.name });
                }
                tools.push((spec, tool));
            }
            if skill.instructions.is_some()
                || !options.has_tool_allowlist()
                || tools
                    .iter()
                    .any(|(spec, _)| options.tool_grant(&spec.name).is_some())
            {
                write!(description, "\n{}: {}", skill.name, skill.description)
                    .expect("writing a skill description into a String succeeds");
                for (spec, tool) in &tools {
                    if options.tool_grant(&spec.name).is_some()
                        && let Some(hint) = tool.catalog_hint()
                    {
                        description.push(' ');
                        description.push_str(&hint);
                    }
                }
            }
            if available
                .insert(
                    skill.name,
                    AvailableSkill {
                        tools,
                        instructions: skill.instructions,
                    },
                )
                .is_some()
            {
                return Err(RunError::DuplicateSkillName {
                    name: skill.name.to_owned(),
                });
            }
        }
        let loader = ModelToolSpec {
            name: LOADER.into(),
            description,
            argument_schema: json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"],
                "additionalProperties": false
            }),
            recovery: Some(LOADER_RECOVERY),
        };
        let dispatcher = ModelToolSpec {
            name: DISPATCHER.into(),
            description: "Execute a tool from a loaded skill. Supply its qualified name as tool_name and arguments matching the schema returned by load_skill.".into(),
            argument_schema: json!({
                "type": "object",
                "properties": {
                    "tool_name": {"type": "string"},
                    "arguments": {}
                },
                "required": ["tool_name", "arguments"],
                "additionalProperties": false
            }),
            recovery: None,
        };
        Ok(Self {
            available,
            loaded: Vec::new(),
            built_in_tool_specs: vec![loader, dispatcher],
            handlers: BTreeMap::new(),
        })
    }

    pub(crate) fn loaded(&self) -> &[String] {
        &self.loaded
    }

    pub(crate) fn validate_call(
        &self,
        call: &ToolCall,
        loaded_at_request: usize,
    ) -> Result<(), ToolError> {
        if call.name == LOADER {
            return Ok(());
        }
        let (name, _) = self.dispatch_arguments(call)?;
        let skill_visible = name.split_once('.').is_some_and(|(skill, _)| {
            self.loaded
                .iter()
                .take(loaded_at_request)
                .any(|loaded| loaded == skill)
        });
        if !skill_visible || !self.handlers.contains_key(name) {
            return Err(ToolError::new(format!(
                "Tool {name} was unavailable for this turn. Load the skill first, then use a tool name from its returned definitions."
            )));
        }
        Ok(())
    }

    fn definitions(&self, name: &str, options: &RunOptions) -> Result<JsonValue, ToolError> {
        let skill = self
            .available
            .get(name)
            .ok_or_else(|| ToolError::new(format!("skill {name} is unavailable to this agent")))?;
        if let Some(instructions) = skill.instructions {
            return Ok(json!({"loaded": name, "instructions": instructions, "tools": []}));
        }
        let granted = skill
            .tools
            .iter()
            .map(|(spec, _)| spec)
            .filter(|spec| options.tool_grant(&spec.name).is_some())
            .collect::<Vec<_>>();
        if options.has_tool_allowlist() && granted.is_empty() {
            return Err(ToolError::new(format!(
                "skill {name} is unavailable to this agent"
            )));
        }
        Ok(json!({ "loaded": name, "tools": granted }))
    }

    pub(crate) fn recovery(&self, call: &ToolCall) -> Result<ToolRecovery, ToolError> {
        if call.name == LOADER {
            return Ok(LOADER_RECOVERY);
        }
        let (name, _) = self.dispatch_arguments(call)?;
        self.handlers
            .get(name)
            .map(|(recovery, _)| *recovery)
            .ok_or_else(|| ToolError::new(format!("tool {name} is unavailable to this agent")))
    }

    pub(crate) fn target_name<'call>(&self, call: &'call ToolCall) -> &'call str {
        self.dispatch_arguments(call)
            .map_or(&call.name, |(name, _)| name)
    }

    pub(crate) fn dispatch_arguments<'call>(
        &self,
        call: &'call ToolCall,
    ) -> Result<(&'call str, &'call JsonValue), ToolError> {
        if call.name != DISPATCHER {
            return Err(ToolError::new(
                "Use load_skill or call_tool to request a tool.",
            ));
        }
        let fields = call.arguments.as_object().ok_or_else(|| {
            ToolError::new("call_tool expects an object with tool_name and arguments fields.")
        })?;
        // Existing journals may contain dispatcher calls made before the field was renamed.
        let name = fields
            .get("tool_name")
            .or_else(|| fields.get("name"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                ToolError::new("Set tool_name to the qualified tool name, such as web.search.")
            })?;
        let arguments = fields
            .get("arguments")
            .ok_or_else(|| ToolError::new("Put the tool's inputs inside the arguments field."))?;
        if fields.len() != 2 {
            return Err(ToolError::new(
                "Provide only tool_name and arguments. Move tool inputs inside arguments.",
            ));
        }
        Ok((name, arguments))
    }

    pub(crate) async fn call(
        &self,
        call: &ToolCall,
        context: ToolContext,
        options: &RunOptions,
    ) -> Result<ToolExecution, ToolError> {
        let mut events = Vec::new();
        let value = if call.name == LOADER {
            let name = load_name(&call.arguments).map_err(ToolError::before_execution)?;
            let definitions = self
                .definitions(name, options)
                .map_err(ToolError::before_execution)?;
            if !self.is_loaded(name) {
                events.push(RunEvent::SkillLoaded(name.to_owned()));
            }
            definitions
        } else {
            let (name, arguments) = self.dispatch_arguments(call)?;
            let (_, handler) = self.handlers.get(name).ok_or_else(|| {
                ToolError::new(format!("tool {name} is unavailable to this agent"))
            })?;
            match handler.call_with_output(context, arguments).await? {
                ToolOutput::Value(value) => value,
                ToolOutput::SpawnAgent(task) => return Ok(ToolExecution::SpawnAgent(task)),
                ToolOutput::CheckMailbox {
                    from_agent_id,
                    completion_only,
                } => {
                    return Ok(ToolExecution::CheckMailbox {
                        from_agent_id,
                        completion_only,
                    });
                }
                ToolOutput::PublishArtifact(publication) => {
                    return Ok(ToolExecution::PublishArtifact(publication));
                }
                ToolOutput::Wait(WaitOn::ToolApproval { .. }) => {
                    return Err(ToolError::new(
                        "tool approval must be requested by a grant before dispatch",
                    ));
                }
                ToolOutput::Wait(on) => return Ok(ToolExecution::Waiting(on)),
                ToolOutput::SendMessage {
                    to_agent_id,
                    payload,
                } => {
                    return Ok(ToolExecution::SendMessage {
                        to_agent_id,
                        payload,
                    });
                }
            }
        };
        events.push(RunEvent::ToolCallCompleted(ToolResult::new(
            call.id.clone(),
            value,
        )));
        Ok(ToolExecution::Completed(events))
    }

    pub(crate) fn is_loaded(&self, name: &str) -> bool {
        self.loaded.iter().any(|loaded| loaded == name)
    }

    pub(crate) fn activate(&mut self, name: &str) -> Result<(), RunError> {
        if self.is_loaded(name) {
            return Ok(());
        }
        let skill = self
            .available
            .get(name)
            .ok_or_else(|| RunError::MissingSkillOnResume {
                name: name.to_owned(),
            })?;
        for (spec, tool) in &skill.tools {
            self.handlers
                .insert(spec.name.clone(), (spec.recovery, *tool));
        }
        self.loaded.push(name.to_owned());
        Ok(())
    }
}

fn load_name(arguments: &JsonValue) -> Result<&str, ToolError> {
    arguments
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("name"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| ToolError::new("expected an object with a single string field `name`"))
}

fn validate_name(name: &str) -> Result<(), RunError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(RunError::InvalidName {
            name: name.to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guide_loads_under_an_empty_tool_allowlist() {
        let options = RunOptions::new(3).with_tool_grants([]);
        let guide = Skill::guide("reports", "Write reports", "Create a source file.");
        let mut skills = RunSkills::new(&[guide], &options).unwrap();
        assert!(
            skills.built_in_tool_specs[0]
                .description
                .contains("reports: Write reports")
        );
        assert_eq!(
            skills.definitions("reports", &options).unwrap(),
            json!({"loaded":"reports","instructions":"Create a source file.","tools":[]})
        );
        skills.activate("reports").unwrap();
        assert!(skills.handlers.is_empty());
    }
}
