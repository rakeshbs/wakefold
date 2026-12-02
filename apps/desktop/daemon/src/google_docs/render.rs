//! Translate Google Docs document structure into read-only HTML.

use reqwest::Url;
use serde_json::Value;
use std::fmt::Write as _;

mod style;

pub(super) fn document(title: &str, source: &Value) -> String {
    let mut html = String::from("<!doctype html><meta charset=\"utf-8\"><title>");
    escape(&mut html, title);
    html.push_str("</title><style>");
    html.push_str(include_str!("render/preview.css"));
    html.push_str("</style><main>");
    let tabs = array(&source["tabs"]);
    if tabs.is_empty() {
        render_sheet(&mut html, source, None);
    } else {
        for tab in tabs {
            render_tab(
                &mut html,
                tab,
                tabs.len() > 1 || !array(&tab["childTabs"]).is_empty(),
            );
        }
    }
    html.push_str("</main><script>");
    html.push_str(include_str!("render/preview.js"));
    html.push_str("</script>");
    html
}

fn render_tab(html: &mut String, tab: &Value, show_title: bool) {
    let title = tab["tabProperties"]["title"]
        .as_str()
        .filter(|_| show_title);
    render_sheet(html, &tab["documentTab"], title);
    for child in array(&tab["childTabs"]) {
        render_tab(html, child, true);
    }
}

fn render_sheet(html: &mut String, document: &Value, tab_title: Option<&str>) {
    let page = &document["documentStyle"];
    let paged = page["documentFormat"]["documentMode"] != "PAGELESS";
    let mut css = String::new();
    if paged {
        let width = style::points(&page["pageSize"]["width"])
            .filter(|v| *v > 0.)
            .unwrap_or(612.);
        let height = style::points(&page["pageSize"]["height"])
            .filter(|v| *v > 0.)
            .unwrap_or(792.);
        let margin = |side| style::points(&page[side]).unwrap_or(72.);
        let _ = write!(
            css,
            "--page-width:{width}pt;--page-height:{height}pt;--page-insets:{}pt {}pt {}pt {}pt;",
            margin("marginTop").clamp(0., height / 2.),
            margin("marginRight").clamp(0., width / 2.),
            margin("marginBottom").clamp(0., height / 2.),
            margin("marginLeft").clamp(0., width / 2.)
        );
    }
    if let Some(color) = style::color(&page["background"]) {
        let _ = write!(css, "--page-color:{color};");
    }
    html.push_str(if paged {
        "<section class=\"docs paged\""
    } else {
        "<section class=\"docs pageless\""
    });
    style::attr(html, &css);
    html.push('>');
    if let Some(title) = tab_title {
        html.push_str("<h2 class=\"tab-title\">");
        escape(html, title);
        html.push_str("</h2>");
    }
    html.push_str("<div class=\"sheet\"><div class=\"sheet-content\">");
    blocks(html, document, &document["body"]["content"]);
    html.push_str("</div></div>");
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
            render_paragraph(html, document, paragraph, list.is_some());
            if list.is_some() {
                html.push_str("</li>");
            }
        } else if let Some(table) = block.get("table") {
            html.push_str("<table>");
            if let Some(columns) = table["columnProperties"]
                .as_array()
                .filter(|c| !c.is_empty())
            {
                html.push_str("<colgroup>");
                for column in columns {
                    html.push_str("<col");
                    if let Some(width) = style::points(&column["width"]).filter(|value| *value > 0.)
                    {
                        let _ = write!(html, " style=\"width:{width}pt\"");
                    }
                    html.push('>');
                }
                html.push_str("</colgroup>");
            }
            html.push_str("<tbody>");
            for row in array(&table["tableRows"]) {
                html.push_str("<tr>");
                for cell in array(&row["tableCells"]) {
                    let size = &cell["tableCellStyle"];
                    let rows = size["rowSpan"].as_u64().unwrap_or(1).clamp(1, 100);
                    let columns = size["columnSpan"].as_u64().unwrap_or(1).clamp(1, 100);
                    let _ = write!(html, "<td rowspan=\"{rows}\" colspan=\"{columns}\"");
                    let mut css = String::new();
                    style::cell(&mut css, size);
                    style::attr(html, &css);
                    html.push('>');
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

fn render_paragraph(html: &mut String, document: &Value, paragraph: &Value, in_list: bool) {
    let explicit = &paragraph["paragraphStyle"];
    let name = explicit["namedStyleType"].as_str().unwrap_or("NORMAL_TEXT");
    let named = style::named(document, name);
    let normal = style::named(document, "NORMAL_TEXT");
    let paragraph_styles = [
        explicit,
        &named["paragraphStyle"],
        &normal["paragraphStyle"],
    ];
    let text_styles = [&named["textStyle"], &normal["textStyle"]];
    let tag = match name {
        "TITLE" | "HEADING_1" => "h1",
        "SUBTITLE" | "HEADING_2" => "h2",
        "HEADING_3" => "h3",
        "HEADING_4" => "h4",
        "HEADING_5" => "h5",
        "HEADING_6" => "h6",
        _ => "p",
    };
    let elements = array(&paragraph["elements"]);
    let _ = write!(html, "<{tag}");
    match name {
        "TITLE" => html.push_str(" class=\"title\""),
        "SUBTITLE" => html.push_str(" class=\"subtitle\""),
        _ => {}
    }
    if explicit["direction"] == "RIGHT_TO_LEFT" {
        html.push_str(" dir=\"rtl\"");
    }
    if style::field(&paragraph_styles, "keepWithNext") == true {
        html.push_str(" data-keep-with-next");
    }
    if style::field(&paragraph_styles, "pageBreakBefore") == true {
        html.push_str(" data-page-start");
    }
    if elements
        .iter()
        .any(|element| element.get("pageBreak").is_some())
    {
        html.push_str(" data-page-end");
    }
    let mut css = String::new();
    style::paragraph(&mut css, &paragraph_styles, in_list);
    style::typography(&mut css, &text_styles);
    style::attr(html, &css);
    html.push('>');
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
                render_text(
                    html,
                    text,
                    [
                        &element["textRun"]["textStyle"],
                        text_styles[0],
                        text_styles[1],
                    ],
                );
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
                html.push('"');
                let mut css = String::new();
                let width = style::points(&image["size"]["width"]).filter(|value| *value > 0.);
                let height = style::points(&image["size"]["height"]).filter(|value| *value > 0.);
                if let Some(width) = width {
                    let _ = write!(css, "width:{width}pt;");
                    if let Some(height) = height {
                        let _ = write!(css, "aspect-ratio:{width}/{height};");
                    }
                }
                style::attr(html, &css);
                html.push('>');
            }
        }
    }
    let _ = write!(html, "</{tag}>");
}

fn render_text(html: &mut String, text: &str, layers: [&Value; 3]) {
    let link = layers[0]["link"]["url"]
        .as_str()
        .and_then(|url| Url::parse(url).ok())
        .filter(|url| matches!(url.scheme(), "https" | "http" | "mailto"));
    if let Some(url) = &link {
        html.push_str("<a href=\"");
        escape(html, url.as_str());
        html.push_str("\">");
    }
    let mut css = String::new();
    style::typography(&mut css, &layers);
    style::decoration(&mut css, &layers);
    if !css.is_empty() {
        html.push_str("<span");
        style::attr(html, &css);
        html.push('>');
    }
    escape(html, text);
    if !css.is_empty() {
        html.push_str("</span>");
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
