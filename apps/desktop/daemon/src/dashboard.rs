//! Generate a dashboard view and version its input independently.

mod store;

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wakefold::{Tool, ToolContext, ToolError, ToolRecovery, ToolSpec};

use crate::{DaemonError, config::RegisteredSkill};

pub(crate) use store::{DraftSummary, list_drafts, load_draft};

const VIEWER: &str = include_str!("dashboard/viewer.html");
const STATE_SLOT: &str = "__WAKEFOLD_DASHBOARD_STATE__";
const INPUT_VERSION: u32 = 1;
const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;

type Rows = Vec<BTreeMap<String, Value>>;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum FieldKind {
    Number,
    Text,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
struct View {
    title: String,
    /// The required column names and types. Choose these when opening the draft.
    fields: BTreeMap<String, FieldKind>,
    /// Complete list of panels. It can start empty and grow as the draft is rendered.
    #[serde(default)]
    panels: Vec<Panel>,
    /// Optional category selector applied to all panels.
    filter: Option<Filter>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Filter {
    label: String,
    field: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Panel {
    Metric {
        id: String,
        label: String,
        aggregate: Aggregate,
        /// Numeric field for sum or average. Omit for a row count.
        value: Option<String>,
    },
    Bar {
        id: String,
        label: String,
        category: String,
        value: String,
    },
    Line {
        id: String,
        label: String,
        category: String,
        value: String,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Aggregate {
    Sum,
    Average,
    Count,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderDashboard {
    /// Omit to open a draft. Use the returned ID to update that draft.
    dashboard_id: Option<String>,
    /// Layout JSON file relative to your agent workspace.
    view_path: String,
    /// Data JSON file relative to your agent workspace. Omit to keep the draft's current input.
    input_path: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    /// Set to 1.
    schema_version: u32,
    /// Records keyed by field name. Include every field declared by the view.
    rows: Rows,
}

impl View {
    fn validate(&self) -> Result<(), DaemonError> {
        if !valid_label(&self.title) || !(1..=32).contains(&self.fields.len()) {
            return Err("Provide a title and between 1 and 32 input fields".into());
        }
        if !self.fields.keys().all(|field| valid_name(field)) || self.panels.len() > 16 {
            return Err("Use short field identifiers and at most 16 panels".into());
        }
        if let Some(filter) = &self.filter
            && (!valid_label(&filter.label)
                || self.fields.get(&filter.field) != Some(&FieldKind::Text))
        {
            return Err("The filter needs a label and a text field".into());
        }
        let mut ids = BTreeSet::new();
        for panel in &self.panels {
            let (id, label) = match panel {
                Panel::Metric {
                    id,
                    label,
                    aggregate,
                    value,
                } => {
                    match (aggregate, value) {
                        (Aggregate::Count, None) => {}
                        (Aggregate::Sum | Aggregate::Average, Some(value))
                            if self.fields.get(value) == Some(&FieldKind::Number) => {}
                        _ => return Err(format!("Invalid metric field for {label}").into()),
                    }
                    (id, label)
                }
                Panel::Bar {
                    id,
                    label,
                    category,
                    value,
                }
                | Panel::Line {
                    id,
                    label,
                    category,
                    value,
                } => {
                    if self.fields.get(category) != Some(&FieldKind::Text)
                        || self.fields.get(value) != Some(&FieldKind::Number)
                    {
                        return Err(format!(
                            "Chart {label} needs a text category and a numeric value"
                        )
                        .into());
                    }
                    (id, label)
                }
            };
            if !valid_name(id) || !valid_label(label) || !ids.insert(id) {
                return Err("Every panel needs a unique identifier and a label".into());
            }
        }
        Ok(())
    }

    fn validate_rows(&self, rows: &Rows) -> Result<(), DaemonError> {
        for (index, row) in rows.iter().enumerate() {
            for (name, kind) in &self.fields {
                let valid = match kind {
                    FieldKind::Number => row
                        .get(name)
                        .and_then(Value::as_f64)
                        .is_some_and(f64::is_finite),
                    FieldKind::Text => row
                        .get(name)
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty()),
                };
                if !valid {
                    return Err(
                        format!("Row {} has a missing or invalid {name} value", index + 1).into(),
                    );
                }
            }
        }
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.chars().count() <= 120
}

fn render(view: &View, id: &str) -> String {
    let state = json!({"dashboard_id": id, "view": view, "live": false});
    VIEWER.replacen(STATE_SLOT, &state.to_string().replace('<', "\\u003c"), 1)
}

/// An editable copy of the bundled viewer for the command sandbox.
#[cfg(feature = "sandbox")]
pub(crate) fn starter_html() -> String {
    let state = json!({
        "dashboard_id":"starter", "live":false,
        "view":{"title":"Overview","fields":{"category":"text","value":"number"},
                "filter":{"label":"Category","field":"category"},
                "panels":[{"type":"metric","id":"total","label":"Total","aggregate":"sum","value":"value"},
                          {"type":"bar","id":"breakdown","label":"By category","category":"category","value":"value"}]}
    });
    VIEWER.replacen(STATE_SLOT, &format!("{state:#}"), 1)
}

struct DashboardTool;

pub(crate) const GUIDE: crate::config::AuthoringGuide = crate::config::AuthoringGuide {
    description: "Build and revise an interactive HTML dashboard with separate JSON data and a live preview.",
    instructions: include_str!("../skills/dashboard/SKILL.md"),
    legacy_tool: "dashboard.render",
};

pub(crate) fn skill() -> RegisteredSkill {
    RegisteredSkill {
        description: "Build a live dashboard with a separate input.json. For custom HTML, write both files and use artifacts.preview then artifacts.publish with input_path"
            .into(),
        tools: vec![Box::new(DashboardTool)],
    }
}

#[async_trait]
impl Tool for DashboardTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "render",
            format!(
                "Render a dashboard from separate view and input JSON files created with artifacts.write_file and revised with artifacts.edit_file. Open a live draft with its title and fields before collecting data. Reuse dashboard_id and render again as panels and data arrive. Publish one dashboard with artifacts.publish using both returned path and input_path in the same call. View JSON schema: {}. Input JSON schema: {}.",
                schema_for!(View).to_value(),
                schema_for!(Input).to_value(),
            ),
            schema_for!(RenderDashboard).to_value(),
        )
        .with_recovery(ToolRecovery::RetryAfterCrash)
    }

    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        Err(ToolError::new(
            "Dashboard authoring requires an agent workspace",
        ))
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        arguments: &Value,
    ) -> Result<Value, ToolError> {
        let workspace = context
            .workspace()
            .cloned()
            .ok_or_else(|| ToolError::new("Missing dashboard workspace"))?;
        let key = context
            .tool_call_key()
            .ok_or_else(|| ToolError::new("Missing durable tool call ID"))?
            .to_owned();
        let arguments = arguments.clone();
        let result = tokio::task::spawn_blocking(move || {
            store::save(&workspace, &key, serde_json::from_value(arguments)?)
        })
        .await
        .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(result.unwrap_or_else(|error| json!({"error": error.to_string()})))
    }
}
