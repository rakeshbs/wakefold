//! Fixed-template PDF authoring. Model-provided strings are report data.
use std::collections::BTreeSet;
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use cap_std::fs::Dir;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use typst_as_lib::TypstEngine;
use wakefold::{Tool, ToolContext, ToolError, ToolRecovery, ToolSpec};

use crate::{DaemonError, config::RegisteredSkill};

const TEMPLATE: &str = include_str!("pdf/report.typ");
const SOURCE: &str = "source.json";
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
struct Edit {
    /// Source ID returned by pdf.create or pdf.update for this agent.
    source_id: String,
    title: Option<String>,
    /// Replace matching sections and append new IDs in the supplied order.
    sections: Vec<Section>,
}

#[derive(Clone, Copy)]
enum PdfTool {
    Create,
    Update,
}

pub(crate) fn skill() -> RegisteredSkill {
    RegisteredSkill {
        description: "Create and revise PDF reports with text, tables, charts and images".into(),
        tools: vec![Box::new(PdfTool::Create), Box::new(PdfTool::Update)],
    }
}

#[async_trait]
impl Tool for PdfTool {
    fn spec(&self) -> ToolSpec {
        let (name, description, schema) = match self {
            Self::Create => (
                "create",
                "Create a PDF report in your workspace. Returns a path for artifacts.publish and a source_id for later edits.",
                schema_for!(Report),
            ),
            Self::Update => (
                "update",
                "Create an edited PDF from a source_id in your workspace. Replace complete sections by ID or append new ones. Publish with the previous artifact_id to add a revision.",
                schema_for!(Edit),
            ),
        };
        ToolSpec::new(name, description, schema.to_value())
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
            .ok_or_else(|| ToolError::new("Missing agent workspace"))?;
        let relative = workspace.agent_relative_directory();
        let root = workspace.chat_root().join(&relative);
        let key = context
            .tool_call_key()
            .ok_or_else(|| ToolError::new("Missing durable tool call ID"))?
            .to_owned();
        let operation = *self;
        let args = args.clone();
        tokio::task::spawn_blocking(move || operation.write(&root, &relative, &key, args))
            .await
            .map_err(|e| ToolError::new(e.to_string()))?
            .map_err(|e| ToolError::new(e.to_string()))
    }
}

fn valid_id(key: &str) -> bool {
    key.strip_prefix("wakefold-")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn read_file(dir: &Dir, path: &Path, limit: usize) -> Result<Vec<u8>, DaemonError> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("Expected a file path relative to the agent folder".into());
    }
    if !dir.metadata(path)?.is_file() {
        return Err("Expected a regular file".into());
    }
    let file = dir.open(path)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(format!("{} exceeds the size limit", path.display()).into());
    }
    Ok(bytes)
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

impl PdfTool {
    fn write(
        &self,
        root: &Path,
        relative: &Path,
        key: &str,
        args: Value,
    ) -> Result<Value, DaemonError> {
        if !valid_id(key) {
            return Err("Invalid PDF source ID".into());
        }
        let dir = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
        let bundle = format!("pdf-{key}");
        let result = |report: &Report| {
            json!({
                "source_id": key, "title": report.title, "sections": report.sections.iter().map(|s| &s.id).collect::<Vec<_>>(),
                "path": relative.join(&bundle).join(OUTPUT),
            })
        };
        // A complete directory appears in one rename. A retried call returns the original result.
        if dir.try_exists(&bundle)? {
            let saved = read_file(&dir, &Path::new(&bundle).join(SOURCE), MAX_SOURCE)?;
            return Ok(result(&serde_json::from_slice(&saved)?));
        }
        let mut report: Report = match self {
            Self::Create => serde_json::from_value(args)?,
            Self::Update => {
                let edit: Edit = serde_json::from_value(args)?;
                if !valid_id(&edit.source_id) {
                    return Err("Invalid PDF source ID".into());
                }
                let source = PathBuf::from(format!("pdf-{}", edit.source_id)).join(SOURCE);
                let mut report: Report =
                    serde_json::from_slice(&read_file(&dir, &source, MAX_SOURCE)?)?;
                if let Some(title) = edit.title {
                    report.title = title;
                }
                validate_sections(&edit.sections)?;
                for new in edit.sections {
                    if let Some(old) = report.sections.iter_mut().find(|s| s.id == new.id) {
                        *old = new;
                    } else {
                        report.sections.push(new);
                    }
                }
                report
            }
        };
        if report.title.trim().is_empty() || report.sections.is_empty() {
            return Err("A report needs a title and at least one section".into());
        }
        validate_sections(&report.sections)?;
        let staging = tempfile::tempdir_in(root)?;
        let stage = Dir::open_ambient_dir(staging.path(), cap_std::ambient_authority())?;
        let mut assets = Vec::new();
        let mut total_bytes = 0;
        for block in report.sections.iter_mut().flat_map(|s| &mut s.blocks) {
            if let Block::Image { path, .. } = block {
                let data = read_file(&dir, Path::new(path), MAX_IMAGE)?;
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
                stage.write(&name, &data)?;
                *path = format!("{bundle}/{name}");
                assets.push((path.clone(), data));
            }
        }
        let bytes = serde_json::to_vec_pretty(&report)?;
        if bytes.len() > MAX_SOURCE {
            return Err("Report source exceeds 2 MiB".into());
        }
        stage.write(SOURCE, &bytes)?;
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
        stage.write(OUTPUT, pdf)?;
        drop(stage);
        fs::rename(staging.path(), root.join(&bundle))?;
        Ok(result(&report))
    }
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
        fs::create_dir_all(&root)?;
        let image = root.join("figure.png");
        fs::write(&image, include_bytes!("../tests/fixtures/figure.png"))?;
        let args = json!({"title":"Monthly visits","sections":[{"id":"counts","heading":"Visits","blocks":[
            {"type":"image","path":"figure.png","caption":"Sample floor plan"},
            {"type":"table","headers":["Day","Visits"],"rows":(1..=100).map(|n| vec![n.to_string(),(n*3).to_string()]).collect::<Vec<_>>()}
        ]}]});
        let first = PdfTool::Create.write(&root, agent, FIRST, args.clone())?;
        let path = workspace.path().join(first["path"].as_str().unwrap());
        let bytes = fs::read(&path)?;
        fs::remove_file(image)?;
        assert_eq!(first, PdfTool::Create.write(&root, agent, FIRST, args)?);
        assert_eq!(bytes, fs::read(&path)?);
        let edit = json!({"source_id":FIRST,"title":"Corrected attendance","sections":[]});
        let revision = PdfTool::Update.write(&root, agent, NEXT, edit)?;
        assert_ne!(revision["path"], first["path"]);
        let next_path = workspace.path().join(revision["path"].as_str().unwrap());
        assert!(next_path.is_file());
        assert_eq!(
            fs::read(next_path.with_file_name("image-1.png"))?,
            include_bytes!("../tests/fixtures/figure.png")
        );
        assert_eq!(bytes, fs::read(path)?);
        Ok(())
    }
}
