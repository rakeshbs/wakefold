//! Fixed-template PDF authoring. Model-provided strings are report data.
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;

use async_trait::async_trait;
use cap_fs_ext::DirExt as _;
use cap_std::fs::{Dir, OpenOptions};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use typst_as_lib::TypstEngine;
use wakefold::{Tool, ToolContext, ToolError, ToolRecovery, ToolSpec};

use crate::{DaemonError, config::RegisteredSkill, files};

const TEMPLATE: &str = include_str!("pdf/report.typ");
const RECEIPT: &str = "render.json";
const OUTPUT: &str = "report.pdf";
const MAX_SOURCE: usize = 2 * 1024 * 1024;
const MAX_IMAGE: usize = 8 * 1024 * 1024;

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Report {
    title: String,
    sections: Vec<Section>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Section {
    /// A stable, unique name to use for future edits.
    id: String,
    heading: String,
    #[serde(default)]
    new_page: bool,
    blocks: Vec<Block>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Block {
    Paragraph {
        text: String,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    BarChart {
        caption: String,
        items: Vec<Bar>,
    },
    Image {
        /// A PNG or JPEG file relative to this agent's workspace folder.
        path: String,
        caption: String,
    },
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Bar {
    label: String,
    value: f64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderPdf {
    /// A report JSON file inside the calling agent's workspace.
    source_path: String,
}

struct PdfTool;

pub(crate) const GUIDE: crate::config::AuthoringGuide = crate::config::AuthoringGuide {
    description: "Create and revise PDF documents from editable source using Python or another offline compiler.",
    instructions: include_str!("../skills/pdf/SKILL.md"),
    legacy_tool: "pdf.render",
};

pub(crate) fn skill() -> RegisteredSkill {
    RegisteredSkill {
        description: "Render a PDF report from workspace JSON with text, tables, charts and images"
            .into(),
        tools: vec![Box::new(PdfTool)],
    }
}

#[async_trait]
impl Tool for PdfTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "render",
            format!(
                "Render a report JSON file to PDF. Load artifacts and use write_file to create the source, then read_file and edit_file to revise it. Render again after edits and publish the returned path using artifacts.publish. Report JSON schema: {}",
                schema_for!(Report).to_value(),
            ),
            schema_for!(RenderPdf).to_value(),
        )
        .with_recovery(ToolRecovery::RetryAfterCrash)
    }

    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        Err(ToolError::new("PDF authoring requires an agent workspace"))
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        args: &Value,
    ) -> Result<Value, ToolError> {
        let workspace = context
            .workspace()
            .cloned()
            .ok_or_else(|| ToolError::new("Missing agent workspace"))?;
        let key = context
            .tool_call_key()
            .ok_or_else(|| ToolError::new("Missing durable tool call ID"))?
            .to_owned();
        let args = args.clone();
        let result = tokio::task::spawn_blocking(move || {
            let args: RenderPdf = serde_json::from_value(args)?;
            render(
                &files::open_agent(&workspace)?,
                &crate::private_workspace::open(&workspace)?,
                &crate::private_workspace::relative(workspace.agent_id()),
                &key,
                &args.source_path,
            )
        })
        .await
        .map_err(|e| ToolError::new(e.to_string()))?;
        Ok(result.unwrap_or_else(|error| json!({"error": error.to_string()})))
    }
}

fn validate_sections(sections: &[Section]) -> Result<(), DaemonError> {
    let mut ids = BTreeSet::new();
    for section in sections {
        if section.id.trim().is_empty()
            || section.heading.trim().is_empty()
            || !ids.insert(&section.id)
        {
            return Err("Each section needs a unique ID and a heading".into());
        }
        if section.blocks.is_empty() {
            return Err(format!("Section {} needs content", section.id).into());
        }
        for block in &section.blocks {
            match block {
                Block::Table { headers, rows }
                    if headers.is_empty()
                        || headers.len() > 10
                        || rows.iter().any(|r| r.len() != headers.len()) =>
                {
                    return Err("Tables need 1 to 10 columns and matching row widths".into());
                }
                Block::BarChart { items, .. }
                    if items.is_empty()
                        || items.len() > 50
                        || items.iter().any(|i| i.value < 0.0 || !i.value.is_finite()) =>
                {
                    return Err("Bar charts need 1 to 50 finite, nonnegative values".into());
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn render(
    source: &Dir,
    dir: &Dir,
    relative: &Path,
    key: &str,
    source_path: &str,
) -> Result<Value, DaemonError> {
    if !files::valid_key(key) {
        return Err("Invalid PDF render ID".into());
    }
    let bundle = format!(".wakefold-pdf-{key}");
    // The output and its receipt become visible in a single rename.
    if dir.try_exists(&bundle)? {
        return Ok(serde_json::from_slice(
            &dir.open_dir_nofollow(&bundle)?.read(RECEIPT)?,
        )?);
    }
    let mut report: Report =
        serde_json::from_slice(&files::read(source, source_path, MAX_SOURCE)?)?;
    if report.title.trim().is_empty() || report.sections.is_empty() {
        return Err("A report needs a title and at least one section".into());
    }
    validate_sections(&report.sections)?;
    let mut assets = Vec::new();
    let mut total_bytes = 0;
    for block in report.sections.iter_mut().flat_map(|s| &mut s.blocks) {
        if let Block::Image { path, .. } = block {
            let data = files::read(source, path, MAX_IMAGE)?;
            total_bytes += data.len();
            if total_bytes > 24 * 1024 * 1024 {
                return Err("Report images exceed 24 MiB".into());
            }
            let ext = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
                "png"
            } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
                "jpg"
            } else {
                return Err("Report images must be PNG or JPEG".into());
            };
            let size = imagesize::blob_size(&data)?;
            if size.width.saturating_mul(size.height) > 20_000_000 {
                return Err("Report image exceeds 20 megapixels".into());
            }
            let name = format!("image-{}.{ext}", assets.len() + 1);
            *path = name;
            assets.push((path.clone(), data));
        }
    }
    let bytes = serde_json::to_vec_pretty(&report)?;
    if bytes.len() > MAX_SOURCE {
        return Err("Report source exceeds 2 MiB".into());
    }
    assets.push(("report.json".to_owned(), bytes));
    let engine = TypstEngine::builder()
        .main_file(TEMPLATE)
        .fonts(typst_assets::fonts())
        .with_static_file_resolver(
            assets
                .iter()
                .map(|(name, bytes)| (name.as_str(), bytes.as_slice())),
        )
        .build();
    let document = engine
        .compile()
        .output
        .map_err(|e| format!("Report layout failed: {e:?}"))?;
    let pdf = typst_pdf::pdf(&document, &Default::default())
        .map_err(|e| format!("PDF export failed: {e:?}"))?;
    let result = json!({
        "source_path": source_path,
        "title": report.title,
        "path": relative.join(&bundle).join(OUTPUT),
    });
    let staging = format!("{bundle}.pending");
    if dir.try_exists(&staging)? {
        dir.remove_dir_all(&staging)?;
    }
    dir.create_dir(&staging)?;
    let stage = dir.open_dir_nofollow(&staging)?;
    for (name, bytes) in [(OUTPUT, pdf), (RECEIPT, serde_json::to_vec(&result)?)] {
        let mut file = stage.open_with(name, OpenOptions::new().write(true).create_new(true))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    drop(stage);
    dir.rename(staging, dir, bundle)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retried_reports_reuse_the_saved_pdf_and_edits_keep_their_figures() -> Result<(), DaemonError>
    {
        const FIRST: &str = "wakefold-00000000000000000000000000000001";
        const NEXT: &str = "wakefold-00000000000000000000000000000002";
        let workspace = tempfile::tempdir()?;
        let agent = Path::new("agents/1");
        let root = workspace.path().join(agent);
        std::fs::create_dir_all(&root)?;
        let dir = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
        let figure = include_bytes!("../tests/fixtures/figure.png");
        dir.write("figure.png", figure)?;
        let args = json!({"title":"Monthly visits","sections":[{"id":"counts","heading":"Visits","blocks":[
            {"type":"image","path":"figure.png","caption":"Sample floor plan"},
            {"type":"table","headers":["Day","Visits"],"rows":(1..=100).map(|n| vec![n.to_string(),(n*3).to_string()]).collect::<Vec<_>>()}
        ]}]});
        let source = "report.json";
        let original = serde_json::to_vec_pretty(&args)?;
        dir.write(source, &original)?;
        let first = render(&dir, &dir, agent, FIRST, source)?;
        let path = workspace.path().join(first["path"].as_str().unwrap());
        let bytes = std::fs::read(&path)?;
        assert_eq!(dir.read(source)?, original);
        dir.remove_file("figure.png")?;
        assert_eq!(first, render(&dir, &dir, agent, FIRST, source)?);
        assert!(render(&dir, &dir, agent, NEXT, source).is_err());

        dir.write("figure.png", figure)?;
        let mut revised = args;
        revised["title"] = json!("Corrected attendance");
        dir.write(source, serde_json::to_vec_pretty(&revised)?)?;
        let revision = render(&dir, &dir, agent, NEXT, source)?;
        assert_ne!(revision["path"], first["path"]);
        let next_path = workspace.path().join(revision["path"].as_str().unwrap());
        assert_ne!(std::fs::read(next_path)?, bytes);
        assert_eq!(std::fs::read(path)?, bytes);
        Ok(())
    }
}
