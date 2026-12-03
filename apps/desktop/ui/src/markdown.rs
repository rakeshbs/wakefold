//! Render chat and artifact Markdown as selectable, read-only documents.
mod svg;

#[cfg(target_os = "macos")]
pub(crate) use svg::diagram_blocks;

use crate::theme::Palette;
use gpui::base::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView,
    TextViewStyle, markdown_ast::Node,
};
use gpui::{
    App, Div, FontWeight, HighlightStyle, SharedString, StyleRefinement, div, prelude::*, px, rems,
    rgb, rgba,
};
use std::{ops::Range, sync::LazyLock};

// Display image descriptions without fetching resources named in a message.
struct ImageDescription;

impl MarkdownPlugin for ImageDescription {
    fn name(&self) -> &'static str {
        "image-description"
    }

    fn parse(&self, node: &Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let alt = match node {
            Node::Image(image) => &image.alt,
            Node::ImageReference(image) => &image.alt,
            _ => return None,
        };
        let text = if alt.is_empty() { "Image" } else { alt };
        Some(MarkdownNode::new(self.name(), ()).text(text.to_owned()))
    }
}

static EXTENSIONS: LazyLock<MarkdownExtensions> = LazyLock::new(|| extensions(false));
static STREAMING_EXTENSIONS: LazyLock<MarkdownExtensions> = LazyLock::new(|| extensions(true));

/// A standalone Markdown link assigning an OpenUI card to a reply position.
pub(crate) struct CardPlacement {
    pub(crate) id: String,
    pub(crate) range: Range<usize>,
}

pub(crate) fn card_placements(source: &str) -> Vec<CardPlacement> {
    if !source.contains("openui:") {
        return Vec::new();
    }
    let Ok(Node::Root(root)) = markdown::to_mdast(source, &markdown::ParseOptions::gfm()) else {
        return Vec::new();
    };
    root.children
        .into_iter()
        .filter_map(|node| {
            let Node::Paragraph(paragraph) = node else {
                return None;
            };
            let [Node::Link(link)] = paragraph.children.as_slice() else {
                return None;
            };
            let id = link
                .url
                .strip_prefix("openui:")
                .filter(|id| wakefold_chat_ui::OpenUi::valid_id(id))?;
            let position = paragraph.position?;
            Some(CardPlacement {
                id: id.to_owned(),
                range: position.start.offset..position.end.offset,
            })
        })
        .collect()
}

fn extensions(streaming: bool) -> MarkdownExtensions {
    MarkdownExtensions::default()
        .raw_html(false)
        .plugin(ImageDescription)
        .plugin(svg::SvgDiagram { streaming })
}

pub(crate) fn markdown(colors: Palette, id: impl Into<SharedString>, source: &str) -> Div {
    markdown_with_artifact_links(colors, id, source, |_, _| {})
}

pub(crate) fn markdown_with_artifact_links(
    colors: Palette,
    id: impl Into<SharedString>,
    source: &str,
    on_artifact_link: impl Fn(i64, &mut App) + Send + Sync + 'static,
) -> Div {
    reply_markdown(colors, id, source, false, on_artifact_link)
}

pub(crate) fn reply_markdown(
    colors: Palette,
    id: impl Into<SharedString>,
    source: &str,
    streaming: bool,
    on_artifact_link: impl Fn(i64, &mut App) + Send + Sync + 'static,
) -> Div {
    let id = id.into();
    let style = TextViewStyle::default()
        .with_foreground(rgb(colors.text).into())
        .with_muted_foreground(rgb(colors.muted).into())
        .with_selection(rgba(colors.selection).into())
        .with_link(rgb(colors.accent).into())
        .with_border(rgb(colors.border).into())
        .with_code_background(rgb(colors.sidebar).into())
        .with_paragraph_gap(rems(0.5))
        .with_inline_code(HighlightStyle {
            background_color: Some(rgb(colors.tint).into()),
            ..Default::default()
        })
        .with_heading(|level| {
            let size = match level {
                1 => 25.,
                2 => 21.,
                _ => 17.,
            };
            StyleRefinement::default()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(size))
                .line_height(px(size * 1.35))
        })
        .with_code_block(
            StyleRefinement::default()
                .p_3()
                .rounded_lg()
                .text_size(px(crate::style::text::UI))
                .line_height(px(19.)),
        );
    let view = TextView::markdown(id.clone(), source.to_owned())
        .selectable(true)
        .scrollable(false)
        .text_size(px(crate::style::text::BODY))
        .line_height(px(24.))
        .style(style)
        .markdown_extensions(if streaming {
            STREAMING_EXTENSIONS.clone()
        } else {
            EXTENSIONS.clone()
        })
        .on_link_click(move |url, _, _, cx| {
            if url.starts_with("https://") || url.starts_with("http://") {
                cx.open_url(url);
            } else if let Some(id) = url
                .strip_prefix("artifact://")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
            {
                on_artifact_link(id, cx);
            }
        });
    div()
        .min_w_0()
        .debug_selector(|| id.to_string())
        // TextView's default Copy trims whitespace, including code indentation.
        .capture_action(|_: &gpui::base::input::Copy, window, cx| {
            let text = gpui::base::TextSelection::selected_text(window, cx);
            if !text.is_empty() {
                // Each selected Markdown block ends with a layout newline.
                let text = text.strip_suffix('\n').unwrap_or(&text);
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()));
                cx.stop_propagation();
            }
        })
        .child(view)
}

#[cfg(test)]
mod placement_tests {
    use super::*;

    #[test]
    fn card_anchors_only_match_standalone_top_level_links() {
        let source = "Étape 1\n\n[Forecast](openui:forecast)\n\nSee [story](openui:example) for background.\n\n> [Quote](openui:quoted)\n\n```text\n[Code](openui:code)\n```\n\n[Steps](openui:steps)";
        let placements = card_placements(source);
        let anchors = placements
            .iter()
            .map(|item| (item.id.as_str(), &source[item.range.clone()]))
            .collect::<Vec<_>>();
        assert_eq!(
            anchors,
            [
                ("forecast", "[Forecast](openui:forecast)"),
                ("steps", "[Steps](openui:steps)")
            ]
        );
    }
}
