//! Resolve Google Docs style overrides and write the corresponding CSS.

use super::escape;
use serde_json::Value;
use std::fmt::Write as _;

pub(super) fn named<'a>(document: &'a Value, name: &str) -> &'a Value {
    super::array(&document["namedStyles"]["styles"])
        .iter()
        .find(|style| style["namedStyleType"] == name)
        .unwrap_or(&Value::Null)
}

pub(super) fn field<'a>(layers: &[&'a Value], key: &str) -> &'a Value {
    layers
        .iter()
        .find_map(|layer| layer.get(key).filter(|value| !value.is_null()))
        .unwrap_or(&Value::Null)
}

pub(super) fn points(value: &Value) -> Option<f64> {
    (value["unit"] == "PT")
        .then(|| value["magnitude"].as_f64().unwrap_or(0.))
        .filter(|value| value.is_finite())
}

fn length(css: &mut String, property: &str, value: &Value) {
    if let Some(points) = points(value) {
        let _ = write!(css, "{property}:{points}pt;");
    }
}

pub(super) fn color(value: &Value) -> Option<String> {
    let rgb = value["color"]["rgbColor"].as_object()?;
    let component = |name| {
        (rgb.get(name)
            .and_then(Value::as_f64)
            .unwrap_or(0.)
            .clamp(0., 1.)
            * 255.)
            .round() as u8
    };
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        component("red"),
        component("green"),
        component("blue")
    ))
}

pub(super) fn attr(html: &mut String, css: &str) {
    if !css.is_empty() {
        html.push_str(" style=\"");
        escape(html, css);
        html.push('"');
    }
}

pub(super) fn typography(css: &mut String, layers: &[&Value]) {
    let family = field(layers, "weightedFontFamily");
    if let Some(name) = family["fontFamily"].as_str().filter(|name| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
    }) {
        let _ = write!(css, "font-family:'{name}',Arial,sans-serif;");
    }
    let weight = family["weight"]
        .as_u64()
        .map(|weight| weight.clamp(100, 900));
    let bold = field(layers, "bold").as_bool();
    if weight.is_some() || bold.is_some() {
        let weight = weight.unwrap_or(400);
        let weight = if bold == Some(true) {
            match weight {
                100..=399 => 400,
                400..=699 => 700,
                _ => weight,
            }
        } else {
            weight
        };
        let _ = write!(css, "font-weight:{weight};");
    }
    if let Some(italic) = field(layers, "italic").as_bool() {
        let _ = write!(
            css,
            "font-style:{};",
            if italic { "italic" } else { "normal" }
        );
    }
    length(css, "font-size", field(layers, "fontSize"));
    if let Some(value) = color(field(layers, "foregroundColor")) {
        let _ = write!(css, "color:{value};");
    }
}

pub(super) fn decoration(css: &mut String, layers: &[&Value]) {
    let underline = field(layers, "underline").as_bool();
    let strikethrough = field(layers, "strikethrough").as_bool();
    match (underline, strikethrough) {
        (Some(true), Some(true)) => css.push_str("text-decoration:underline line-through;"),
        (Some(true), _) => css.push_str("text-decoration:underline;"),
        (_, Some(true)) => css.push_str("text-decoration:line-through;"),
        (Some(false), _) | (_, Some(false)) => css.push_str("text-decoration:none;"),
        _ => {}
    }
    if let Some(value) = color(field(layers, "backgroundColor")) {
        let _ = write!(css, "background-color:{value};");
    }
    match field(layers, "baselineOffset").as_str() {
        Some("SUPERSCRIPT") => css.push_str("vertical-align:super;font-size:.75em;"),
        Some("SUBSCRIPT") => css.push_str("vertical-align:sub;font-size:.75em;"),
        _ => {}
    }
}

pub(super) fn paragraph(css: &mut String, layers: &[&Value], in_list: bool) {
    if let Some(alignment) = match field(layers, "alignment").as_str() {
        Some("START") => Some("start"),
        Some("END") => Some("end"),
        Some("CENTER") => Some("center"),
        Some("JUSTIFIED") => Some("justify"),
        _ => None,
    } {
        let _ = write!(css, "text-align:{alignment};");
    }
    if let Some(spacing) = field(layers, "lineSpacing")
        .as_f64()
        .filter(|spacing| *spacing > 0.)
    {
        let _ = write!(css, "line-height:{};", spacing / 100.);
    }
    length(css, "margin-block-start", field(layers, "spaceAbove"));
    length(css, "margin-block-end", field(layers, "spaceBelow"));
    length(css, "margin-inline-end", field(layers, "indentEnd"));
    // The list itself already indents its marker and text.
    if !in_list {
        let indent = field(layers, "indentStart");
        length(css, "margin-inline-start", indent);
        if let Some(first) = points(field(layers, "indentFirstLine")) {
            let _ = write!(
                css,
                "text-indent:{}pt;",
                first - points(indent).unwrap_or(0.)
            );
        }
    }
    if let Some(value) = color(&field(layers, "shading")["backgroundColor"]) {
        let _ = write!(css, "background-color:{value};");
    }
    for (side, key) in SIDES {
        let border = field(layers, &format!("border{key}"));
        border_css(css, side, border);
        length(css, &format!("padding-{side}"), &border["padding"]);
    }
}

const SIDES: [(&str, &str); 4] = [
    ("top", "Top"),
    ("right", "Right"),
    ("bottom", "Bottom"),
    ("left", "Left"),
];

fn border_css(css: &mut String, side: &str, border: &Value) {
    if let Some(width) = points(&border["width"]) {
        let dash = match border["dashStyle"].as_str() {
            Some("DOT") => "dotted",
            Some("DASH") => "dashed",
            _ => "solid",
        };
        let color = color(&border["color"]).unwrap_or_else(|| "#000000".into());
        let _ = write!(css, "border-{side}:{width}pt {dash} {color};");
    }
}

pub(super) fn cell(css: &mut String, style: &Value) {
    for (side, key) in SIDES {
        border_css(css, side, &style[format!("border{key}")]);
        length(
            css,
            &format!("padding-{side}"),
            &style[format!("padding{key}")],
        );
    }
    if let Some(value) = color(&style["backgroundColor"]) {
        let _ = write!(css, "background-color:{value};");
    }
    if let Some(alignment) = match style["contentAlignment"].as_str() {
        Some("MIDDLE") => Some("middle"),
        Some("BOTTOM") => Some("bottom"),
        _ => None,
    } {
        let _ = write!(css, "vertical-align:{alignment};");
    }
}
