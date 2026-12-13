//! Render a connected Google Doc and recover its workspace reference from successful tool calls.

use serde::Serialize;
use serde_json::Value;
use wakefold::ToolCall;

mod render;

pub(crate) const READ_ACTION: &str = "googledocs.get_document_by_id";

#[derive(Serialize)]
pub(crate) struct Reference {
    account: String,
    document: String,
    sequence: u64,
    title: Option<String>,
}

pub(crate) struct Action {
    account: String,
    target: Target,
    unqualified: bool,
}

enum Target {
    Created,
    Copied,
    Existing(String),
}

impl Action {
    pub(crate) fn from_call(tool: &str, call: &ToolCall) -> Option<Self> {
        if tool != "openconnector.execute_action" {
            return None;
        }
        let arguments = call.arguments.get("arguments")?;
        let account = arguments["account"].as_str()?.to_owned();
        let action = arguments["action"].as_str()?;
        let (action, unqualified) = match action.split_once('.') {
            Some(("googledocs", action)) => (action, false),
            Some(_) => return None,
            None => (action, true),
        };
        let input = &arguments["input"];
        let target = match action {
            "create_document" | "create_document2" => Target::Created,
            "copy_document" => Target::Copied,
            "get_document_by_id" => Target::Existing(input["id"].as_str()?.to_owned()),
            "get_document_plaintext"
            | "export_document_as_pdf"
            | "search_documents"
            | "list_spreadsheet_charts" => return None,
            // Single-document write actions take a document_id. Keep the preview on the
            // same document even for mutations that return no document metadata.
            _ => Target::Existing(input["document_id"].as_str()?.to_owned()),
        };
        Some(Self {
            account,
            target,
            unqualified,
        })
    }

    pub(crate) fn complete(self, result: &Value, sequence: u64) -> Option<Reference> {
        let data = result_data(result)?;
        if self.unqualified && result["connection"]["service"] != "googledocs" {
            return None;
        }
        let document = match self.target {
            Target::Created => data["documentId"].as_str()?.to_owned(),
            Target::Copied => data["id"].as_str()?.to_owned(),
            Target::Existing(document) => {
                // Managed MCP replies signal success even for intentionally empty results.
                if result["ok"] != true
                    && result["success"] != true
                    && data["documentId"].as_str() != Some(&document)
                {
                    return None;
                }
                document
            }
        };
        valid_document_id(&document).then_some(Reference {
            account: self.account,
            document,
            sequence,
            title: data["title"]
                .as_str()
                .or_else(|| data["name"].as_str())
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned),
        })
    }
}

impl Reference {
    pub(crate) fn same_document(&self, other: &Self) -> bool {
        self.account == other.account && self.document == other.document
    }

    pub(crate) fn update(&mut self, mut next: Self) {
        next.title = next.title.or_else(|| self.title.take());
        *self = next;
    }
}

pub(crate) fn valid_document_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn result_data(result: &Value) -> Option<&Value> {
    if result["ok"] == false
        || result["success"] == false
        || result
            .get("error")
            .is_some_and(|error| !error.is_null() && *error != false)
    {
        return None;
    }
    Some(result.get("data").unwrap_or(result))
}

#[derive(Serialize)]
pub(crate) struct Preview {
    title: String,
    html: String,
}

pub(crate) fn document_preview(document_id: &str, result: &Value) -> Option<Preview> {
    let document = result_data(result)?;
    if document["documentId"].as_str()? != document_id {
        return None;
    }
    let title = document["title"]
        .as_str()
        .filter(|title| !title.is_empty())
        .unwrap_or("Google Docs");
    Some(Preview {
        title: title.to_owned(),
        html: render::document(title, document),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_the_requested_document_with_escaped_text_and_tabs() {
        let result = json!({"ok":true,"data":{
            "documentId":"doc-1", "title":"<Planning>",
            "tabs":[{
                "tabProperties":{"title":"Main"},
                "documentTab":{"body":{"content":[
                    {"paragraph":{"paragraphStyle":{"namedStyleType":"HEADING_2"},"elements":[
                        {"textRun":{"content":"First & second\n","textStyle":{"bold":true}}}
                    ]}},
                    {"table":{"tableRows":[{"tableCells":[{"content":[
                        {"paragraph":{"elements":[{"textRun":{"content":"<script>wrong()</script>\n",
                            "textStyle":{"link":{"url":"javascript:wrong()"}}}}]}}
                    ]}]}]}}
                ]}},
                "childTabs":[{"tabProperties":{"title":"Notes"},"documentTab":{"body":{"content":[
                    {"paragraph":{"elements":[{"textRun":{"content":"Follow-up\n"}}]}}
                ]}}}]
            }]
        }});
        assert!(document_preview("another-doc", &result).is_none());
        let preview = document_preview("doc-1", &result).unwrap();
        assert_eq!(preview.title, "<Planning>");
        assert!(preview.html.contains("&lt;Planning&gt;"));
        assert!(
            preview
                .html
                .contains("<h2><span style=\"font-weight:700;\">First &amp; second</span></h2>")
        );
        assert!(preview.html.contains("<table>"));
        assert!(
            preview
                .html
                .contains("&lt;script&gt;wrong()&lt;/script&gt;")
        );
        assert!(preview.html.contains("<p>Follow-up</p>"));
        assert!(!preview.html.contains("javascript:"));
    }

    #[test]
    fn preserves_named_and_direct_styles_and_the_document_page() {
        let result = json!({"documentId":"article","title":"File name", "tabs":[{"documentTab":{
            "documentStyle":{
                "pageSize":{"width":{"magnitude":612,"unit":"PT"},"height":{"magnitude":792,"unit":"PT"}},
                "marginLeft":{"magnitude":66,"unit":"PT"},
            },
            "namedStyles":{"styles":[
                {"namedStyleType":"NORMAL_TEXT","textStyle":{
                    "weightedFontFamily":{"fontFamily":"Arial"},
                    "fontSize":{"magnitude":11,"unit":"PT"},
                }},
                {"namedStyleType":"TITLE","textStyle":{"weightedFontFamily":{"fontFamily":"Georgia"}},
                  "paragraphStyle":{"spaceAbove":{"magnitude":16,"unit":"PT"}}
                }
            ]},
            "body":{"content":[
                {"paragraph":{
                    "paragraphStyle":{"namedStyleType":"TITLE","alignment":"CENTER","lineSpacing":125,
                        "spaceBelow":{"magnitude":5,"unit":"PT"},"keepWithNext":true},
                    "elements":[{"textRun":{"content":"Article headline\n","textStyle":{
                        "fontSize":{"magnitude":24,"unit":"PT"},"bold":true,
                        "foregroundColor":{"color":{"rgbColor":{"blue":0.35,"green":0.29,"red":0.04}}},
                    }}}]
                }},
                {"paragraph":{
                    "paragraphStyle":{"pageBreakBefore":true,"indentStart":{"magnitude":12,"unit":"PT"},
                        "indentFirstLine":{"magnitude":24,"unit":"PT"},
                        "shading":{"backgroundColor":{"color":{"rgbColor":{"red":1,"green":1}}}},
                        "borderLeft":{"width":{"magnitude":2,"unit":"PT"},"dashStyle":"DASH",
                            "padding":{"magnitude":8,"unit":"PT"},"color":{"color":{"rgbColor":{}}}}},
                    "elements":[{"textRun":{"content":"Body\n"}}]
                }}
            ]}
        }}]});
        let preview = document_preview("article", &result).unwrap().html;
        for fragment in [
            "--page-width:612pt;--page-height:792pt;--page-insets:72pt 72pt 72pt 66pt;",
            "<h1 class=\"title\" data-keep-with-next",
            "text-align:center;line-height:1.25;margin-block-start:16pt;margin-block-end:5pt;",
            "font-family:'Georgia',Arial,sans-serif;font-weight:700;font-size:24pt;color:#0a4a59;",
            "<p data-page-start",
            "margin-inline-start:12pt;text-indent:12pt;background-color:#ffff00;border-left:2pt dashed #000000;padding-left:8pt;",
        ] {
            assert!(preview.contains(fragment), "Missing {fragment} in preview");
        }
        assert_eq!(
            preview.matches("File name").count(),
            1,
            "The file title belongs in metadata"
        );
    }
}
