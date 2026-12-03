//! Render self-contained SVG diagrams from explicit Markdown fences.

use gpui::base::text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast::Node};
use gpui::{
    App, IntoElement, RenderImage, Styled, SvgRenderer, SvgSize, Window, div, img, prelude::*, px,
    size,
};
use roxmltree::{Document, ParsingOptions};
use std::sync::{Arc, LazyLock};
use svgtypes::ViewBox;

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
const MAX_SOURCE_BYTES: usize = 16_384;
const MAX_DISPLAY_EDGE: f64 = 720.;

static RENDERER: LazyLock<SvgRenderer> = LazyLock::new(|| SvgRenderer::new(Arc::new(())));

pub(super) struct SvgDiagram;

struct Diagram {
    image: Arc<RenderImage>,
    width: f32,
    aspect_ratio: f32,
}

fn is_diagram(code: &gpui::base::text::markdown_ast::Code) -> bool {
    code.lang.as_deref() == Some("svg") && code.meta.as_deref() == Some("diagram")
}

/// Copy standalone diagrams from an OpenUI fallback into the live card's Markdown.
#[cfg(target_os = "macos")]
pub(crate) fn diagram_blocks(source: &str) -> Option<String> {
    let Node::Root(root) = markdown::to_mdast(source, &markdown::ParseOptions::gfm()).ok()? else {
        return None;
    };
    let diagrams = root
        .children
        .iter()
        .filter_map(|node| {
            let Node::Code(code) = node else { return None };
            if !is_diagram(code) {
                return None;
            }
            let position = code.position.as_ref()?;
            source.get(position.start.offset..position.end.offset)
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    (!diagrams.is_empty()).then_some(diagrams)
}

impl MarkdownPlugin for SvgDiagram {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "svg-diagram"
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::Code(code) = node else {
            return None;
        };
        if !is_diagram(code) {
            return None;
        }
        let (diagram, description) = render_svg(&code.value)?;
        Some(
            MarkdownNode::new(self.name(), diagram)
                .accessibility_label(description.clone())
                .text(description)
                .markdown(cx.node_source(node)?.to_owned()),
        )
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, _: &mut App) -> impl IntoElement {
        div().when_some(node.data::<Diagram>(), |block, diagram| {
            block
                .debug_selector(|| "markdown-svg-diagram".to_string())
                .relative()
                .w(px(diagram.width))
                .max_w_full()
                .aspect_ratio(diagram.aspect_ratio)
                .child(img(diagram.image.clone()).absolute().inset_0().size_full())
        })
    }
}

fn render_svg(source: &str) -> Option<(Diagram, String)> {
    if source.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let xml = Document::parse_with_options(
        source,
        ParsingOptions {
            nodes_limit: 512,
            ..Default::default()
        },
    )
    .ok()?;
    let root = xml.root_element();
    if root.tag_name().name() != "svg" || root.tag_name().namespace() != Some(SVG_NAMESPACE) {
        return None;
    }
    // The native SVG renderer can resolve image files. Diagram markup must
    // reach it without image elements or references outside this document.
    if root
        .descendants()
        .filter(|node| node.is_element())
        .any(|node| {
            matches!(
                node.tag_name().name(),
                "image" | "feImage" | "foreignObject" | "script"
            ) || node
                .attributes()
                .any(|attribute| attribute.name() == "href" && !attribute.value().starts_with('#'))
        })
    {
        return None;
    }

    let view_box: ViewBox = root.attribute("viewBox")?.parse().ok()?;
    if !view_box.w.is_finite() || !view_box.h.is_finite() {
        return None;
    }
    let scale = (MAX_DISPLAY_EDGE / view_box.w.max(view_box.h)).min(1.);
    let width = (view_box.w * scale).max(1.);
    let height = (view_box.h * scale).max(1.);
    let svg = RENDERER.parse_svg(source.as_bytes()).ok()?;
    let image = RENDERER
        .render_parsed(
            &svg,
            SvgSize::ExactSize(size(
                ((width * 2.).round() as i32).into(),
                ((height * 2.).round() as i32).into(),
            )),
        )
        .ok()?;
    let caption = |tag| {
        root.children()
            .find(|node| node.has_tag_name((SVG_NAMESPACE, tag)))
            .and_then(|node| node.text())
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let description = match (caption("title"), caption("desc")) {
        (Some(title), Some(detail)) => format!("{title}. {detail}"),
        (Some(text), None) | (None, Some(text)) => text.into(),
        (None, None) => "SVG diagram".into(),
    };
    Some((
        Diagram {
            image,
            width: width as f32,
            aspect_ratio: (width / height) as f32,
        },
        description,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIAGRAM: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 60"><title>Water cycle</title><desc>Water moves from ground to sky.</desc><rect x="5" y="5" width="40" height="25" fill="blue"/></svg>"#;

    #[cfg(target_os = "macos")]
    #[test]
    fn keeps_diagrams_from_a_card_fallback_in_order() {
        let first = format!("~~~svg diagram\n{DIAGRAM}\n~~~");
        let second = format!("```svg diagram\n{}\n```", DIAGRAM.replace("Water", "Rain"));
        let example = format!("````markdown\n{second}\n````");
        let fallback = format!(
            "Évaporation\n\n{first}\n\n{example}\n\n```svg\n{DIAGRAM}\n```\n\nRain\n\n{second}\n"
        );
        assert_eq!(
            diagram_blocks(&fallback),
            Some(format!("{first}\n\n{second}"))
        );
        assert_eq!(diagram_blocks(&example), None);
    }

    #[test]
    fn renders_a_diagram_at_a_bounded_size_with_a_text_description() {
        let (diagram, description) = render_svg(DIAGRAM).expect("a complete diagram renders");
        assert_eq!(diagram.image.size(0), size(240.into(), 120.into()));
        let bytes = diagram
            .image
            .as_bytes(0)
            .expect("the diagram has a rasterized frame");
        let inside_rectangle = (20 * 240 + 20) * 4;
        assert_eq!(
            &bytes[inside_rectangle..inside_rectangle + 4],
            &[255, 0, 0, 255]
        );
        assert_eq!(description, "Water cycle. Water moves from ground to sky.");

        let large = DIAGRAM.replace("120 60", "12000 6000");
        let (diagram, _) = render_svg(&large).expect("a large viewBox is scaled down");
        assert_eq!(diagram.image.size(0), size(1440.into(), 720.into()));
    }

    #[test]
    fn rejects_diagrams_that_reference_external_resources() {
        for markup in [
            r#"<image href="/tmp/paperwing.png" width="20" height="20"/>"#,
            r#"<use href="https://example.test/diagram.svg#marker"/>"#,
            r#"<foreignObject><body>HTML</body></foreignObject>"#,
        ] {
            let diagram = DIAGRAM.replace("</svg>", &format!("{markup}</svg>"));
            assert!(
                render_svg(&diagram).is_none(),
                "external or active content rendered"
            );
        }
    }

    #[gpui::test]
    fn markdown_displays_only_explicit_diagram_fences(cx: &mut gpui::TestAppContext) {
        struct MarkdownView(&'static str);
        impl gpui::Render for MarkdownView {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let source = format!("Explanation\n\n```{}\n{DIAGRAM}\n```", self.0);
                div().w(px(80.)).child(super::super::markdown(
                    crate::theme::palette(cx),
                    "diagram-test",
                    &source,
                ))
            }
        }

        cx.update(gpui::init);
        let (root, cx) = cx.add_window_view(|_, _| MarkdownView("svg"));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("markdown-svg-diagram").is_none(),
            "a plain SVG fence remains source code"
        );

        root.update(cx, |view, cx| {
            view.0 = "svg diagram";
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = cx
            .debug_bounds("markdown-svg-diagram")
            .expect("the diagram is displayed inline");
        assert_eq!(
            bounds.size,
            size(px(80.), px(40.)),
            "the diagram keeps its aspect ratio at a narrow width"
        );
    }
}
