//! Translate Google Docs document structure into read-only HTML.

use reqwest::Url;
use serde_json::Value;
use std::fmt::Write as _;

const STYLE: &str = r#"
html { color-scheme: light dark; }
body { margin: 0; font: 16px/1.55 system-ui, sans-serif; color: CanvasText; background: Canvas; }
main { max-width: 48rem; margin: 0 auto; padding: 2rem clamp(1rem, 5vw, 3rem) 4rem; overflow-wrap: anywhere; }
h1,h2,h3,h4,h5,h6 { line-height: 1.24; margin: 1.2em 0 .45em; }
.document-title { font-size: 1.8rem; margin: 0 0 1.5rem; }
.tab-title { color: GrayText; font-size: .9rem; }
p { white-space: pre-wrap; margin: .5em 0; }
ol,ul { padding-inline-start: 1.7rem; }
li p { margin: .15em 0; }
table { border-collapse: collapse; max-width: 100%; width: 100%; margin: 1em 0; }
td { border: 1px solid GrayText; vertical-align: top; padding: .35em .65em; }
img { max-width: 100%; height: auto; vertical-align: middle; }
a { color: LinkText; }
"#;

pub(super) fn document(title: &str, source: &Value) -> String {
    let mut html = String::from("<!doctype html><meta charset=\"utf-8\"><title>");
    escape(&mut html, title);
    html.push_str("</title><style>");
    html.push_str(STYLE);
    html.push_str("</style><main><h1 class=\"document-title\">");
    escape(&mut html, title);
    html.push_str("</h1>");
    let tabs = array(&source["tabs"]);
    if tabs.is_empty() {
        blocks(&mut html, source, &source["body"]["content"]);
    } else {
        for tab in tabs {
            render_tab(
                &mut html,
                tab,
                tabs.len() > 1 || !array(&tab["childTabs"]).is_empty(),
            );
        }
    }
    html.push_str("</main>");
    html
}

fn render_tab(html: &mut String, tab: &Value, show_title: bool) {
    html.push_str("<section>");
    if let Some(title) = tab["tabProperties"]["title"]
        .as_str()
        .filter(|_| show_title)
    {
        html.push_str("<h2 class=\"tab-title\">");
        escape(html, title);
        html.push_str("</h2>");
    }
    let document = &tab["documentTab"];
    blocks(html, document, &document["body"]["content"]);
    for child in array(&tab["childTabs"]) {
        render_tab(html, child, true);
    }
    html.push_str("</section>");
}

fn blocks(html: &mut String, document: &Value, content: &Value) {
    let mut list: Option<(&str, &str)> = None;
    for block in array(content) {
        let paragraph = &block["paragraph"];
        let bullet = &paragraph["bullet"];
        let level = bullet["nestingLevel"].as_u64().unwrap_or(0).min(8);
        let next = bullet["listId"].as_str().map(|id| {
            let style = &document["lists"][id]["listProperties"]["nestingLevels"][level as usize];
            let ordered = style["glyphType"]
                .as_str()
                .is_some_and(|kind| kind != "GLYPH_TYPE_UNSPECIFIED");
            (id, if ordered { "ol" } else { "ul" })
        });
        if list != next {
            if let Some((_, tag)) = list {
                let _ = write!(html, "</{tag}>");
            }
            if let Some((_, tag)) = next {
                let _ = write!(html, "<{tag}>");
            }
            list = next;
        }
        if !paragraph.is_null() {
            if list.is_some() {
                let _ = write!(html, "<li style=\"margin-inline-start:{}rem\">", level * 2);
            }
            render_paragraph(html, document, paragraph);
            if list.is_some() {
                html.push_str("</li>");
            }
        } else if let Some(table) = block.get("table") {
            html.push_str("<table><tbody>");
            for row in array(&table["tableRows"]) {
                html.push_str("<tr>");
                for cell in array(&row["tableCells"]) {
                    let size = &cell["tableCellStyle"];
                    let rows = size["rowSpan"].as_u64().unwrap_or(1).clamp(1, 100);
                    let columns = size["columnSpan"].as_u64().unwrap_or(1).clamp(1, 100);
                    let _ = write!(html, "<td rowspan=\"{rows}\" colspan=\"{columns}\">");
                    blocks(html, document, &cell["content"]);
                    html.push_str("</td>");
                }
                html.push_str("</tr>");
            }
            html.push_str("</tbody></table>");
        } else if let Some(toc) = block.get("tableOfContents") {
            blocks(html, document, &toc["content"]);
        }
    }
    if let Some((_, tag)) = list {
        let _ = write!(html, "</{tag}>");
    }
}

fn render_paragraph(html: &mut String, document: &Value, paragraph: &Value) {
    let tag = match paragraph["paragraphStyle"]["namedStyleType"].as_str() {
        Some("TITLE" | "HEADING_1") => "h1",
        Some("SUBTITLE" | "HEADING_2") => "h2",
        Some("HEADING_3") => "h3",
        Some("HEADING_4") => "h4",
        Some("HEADING_5") => "h5",
        Some("HEADING_6") => "h6",
        _ => "p",
    };
    let _ = write!(html, "<{tag}>");
    let elements = array(&paragraph["elements"]);
    for (index, element) in elements.iter().enumerate() {
        if let Some(text) = element["textRun"]["content"].as_str() {
            let text = if index + 1 == elements.len() {
                text.strip_suffix('\n').unwrap_or(text)
            } else {
                text
            };
            if text.is_empty() && elements.len() == 1 {
                html.push_str("<br>");
            } else {
                render_text(html, text, &element["textRun"]["textStyle"]);
            }
        } else if let Some(id) = element["inlineObjectElement"]["inlineObjectId"].as_str() {
            let image = &document["inlineObjects"][id]["inlineObjectProperties"]["embeddedObject"];
            if let Some(source) = image["imageProperties"]["contentUri"]
                .as_str()
                .and_then(|url| Url::parse(url).ok())
                .filter(|url| {
                    url.scheme() == "https"
                        && url.host_str().is_some_and(|host| {
                            host == "googleusercontent.com"
                                || host.ends_with(".googleusercontent.com")
                        })
                })
            {
                html.push_str("<img src=\"");
                escape(html, source.as_str());
                html.push_str("\" alt=\"");
                escape(
                    html,
                    image["description"]
                        .as_str()
                        .or_else(|| image["title"].as_str())
                        .unwrap_or(""),
                );
                html.push_str("\">");
            }
        }
    }
    let _ = write!(html, "</{tag}>");
}

fn render_text(html: &mut String, text: &str, style: &Value) {
    let link = style["link"]["url"]
        .as_str()
        .and_then(|url| Url::parse(url).ok())
        .filter(|url| matches!(url.scheme(), "https" | "http" | "mailto"));
    if let Some(url) = &link {
        html.push_str("<a href=\"");
        escape(html, url.as_str());
        html.push_str("\">");
    }
    let formatting = [
        ("bold", "strong"),
        ("italic", "em"),
        ("underline", "u"),
        ("strikethrough", "s"),
    ];
    for (property, tag) in formatting {
        if style[property] == true {
            let _ = write!(html, "<{tag}>");
        }
    }
    escape(html, text);
    for (property, tag) in formatting.into_iter().rev() {
        if style[property] == true {
            let _ = write!(html, "</{tag}>");
        }
    }
    if link.is_some() {
        html.push_str("</a>");
    }
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn escape(output: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            _ => output.push(ch),
        }
    }
}
