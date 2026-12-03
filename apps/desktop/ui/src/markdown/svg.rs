//! Render self-contained SVG diagrams from explicit Markdown fences.

use gpui::base::text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast::Node};
use gpui::{
    App, Bounds, Context, IntoElement, RenderImage, Styled, SvgRenderer, SvgSize, TitlebarOptions,
    Window, WindowBounds, WindowOptions,
    component::{Sizable, button::Button},
    div, img,
    prelude::*,
    px, rgb, size,
};
use roxmltree::{Document, ParsingOptions};
use std::sync::{Arc, LazyLock};
use svgtypes::ViewBox;

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
const MAX_SOURCE_BYTES: usize = 16_384;
const MAX_DISPLAY_EDGE: f64 = 720.;

static RENDERER: LazyLock<SvgRenderer> = LazyLock::new(|| SvgRenderer::new(Arc::new(())));

pub(super) struct SvgDiagram {
    pub(super) streaming: bool,
}

#[derive(Clone)]
struct Diagram {
    image: Arc<RenderImage>,
    title: Arc<str>,
    source: Arc<str>,
    width: f32,
    aspect_ratio: f32,
}

fn is_diagram(code: &gpui::base::text::markdown_ast::Code) -> bool {
    code.lang.as_deref() == Some("svg") && code.meta.as_deref() == Some("diagram")
}

fn closed_fence(source: &str) -> bool {
    let Some((opening, content)) = source.split_once('\n') else {
        return false;
    };
    let opening = opening.trim_start();
    let Some(marker) = opening.chars().next().filter(|c| matches!(c, '`' | '~')) else {
        return false;
    };
    let minimum = opening.chars().take_while(|c| *c == marker).count();
    let closing = content.lines().next_back().unwrap_or_default().trim_end();
    let fence = closing.trim_start_matches(' ');
    closing.len() - fence.len() <= 3 && fence.len() >= minimum && fence.chars().all(|c| c == marker)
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
        let source = cx.node_source(node)?;
        if self.streaming && !closed_fence(source) {
            let label = "Drawing diagram…";
            return Some(
                MarkdownNode::new(self.name(), ())
                    .accessibility_label(label)
                    .text(label),
            );
        }
        let (diagram, description) = render_svg(&code.value)?;
        Some(
            MarkdownNode::new(self.name(), diagram)
                .accessibility_label(description.clone())
                .text(description)
                .markdown(source.to_owned()),
        )
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, app: &mut App) -> impl IntoElement {
        let Some(diagram) = node.data::<Diagram>() else {
            return div()
                .debug_selector(|| "markdown-svg-loading".to_owned())
                .text_color(rgb(crate::theme::palette(app).muted))
                .child("Drawing diagram…");
        };
        let to_open = diagram.clone();
        crate::style::column()
            .gap_1()
            .child(
                div()
                    .debug_selector(|| "markdown-svg-diagram".to_string())
                    .relative()
                    .w(px(diagram.width))
                    .max_w_full()
                    .aspect_ratio(diagram.aspect_ratio)
                    .child(img(diagram.image.clone()).absolute().inset_0().size_full()),
            )
            .child(
                Button::new("expand-diagram")
                    .small()
                    .label("Expand diagram")
                    .on_click(move |_, window, app| open_diagram(to_open.clone(), window, app)),
            )
    }
}

fn open_diagram(diagram: Diagram, origin: &Window, app: &mut App) {
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(diagram.title.to_string().into()),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(920.), px(640.)),
            app,
        ))),
        window_min_size: Some(size(px(500.), px(340.))),
        ..Default::default()
    };
    if let Err(error) = gpui::open_window(options, app, |_, cx| {
        cx.new(|_| ExpandedDiagram { diagram, zoom: 1. })
    }) {
        let _ = origin.window_handle().update(app, |_, window, cx| {
            window.prompt(
                gpui::PromptLevel::Warning,
                "Couldn’t open the diagram",
                Some(&error.to_string()),
                &[gpui::PromptButton::new("OK")],
                cx,
            )
        });
    }
}

struct ExpandedDiagram {
    diagram: Diagram,
    zoom: f32,
}

impl gpui::Render for ExpandedDiagram {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = crate::theme::palette(cx);
        let viewport = window.viewport_size();
        let height = self.diagram.width / self.diagram.aspect_ratio;
        let fit = ((f32::from(viewport.width) - 32.) / self.diagram.width)
            .min((f32::from(viewport.height) - 88.) / height)
            .clamp(0.1, 2.);
        let width = self.diagram.width * fit * self.zoom;
        let height = height * fit * self.zoom;
        let source = self.diagram.source.clone();
        crate::style::column()
            .size_full()
            .bg(rgb(colors.surface))
            .child(
                crate::style::row()
                    .gap_2()
                    .p_3()
                    .child(
                        div().debug_selector(|| "diagram-zoom-out".into()).child(
                            Button::new("zoom-out").small().label("Zoom out").on_click(
                                cx.listener(|view, _, _, cx| {
                                    view.zoom = (view.zoom / 1.25).max(0.5);
                                    cx.notify();
                                }),
                            ),
                        ),
                    )
                    .child(
                        div().debug_selector(|| "diagram-zoom-in".into()).child(
                            Button::new("zoom-in")
                                .small()
                                .label("Zoom in")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.zoom = (view.zoom * 1.25).min(3.);
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        div().debug_selector(|| "diagram-fit".into()).child(
                            Button::new("fit-diagram")
                                .small()
                                .label("Fit")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.zoom = 1.;
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(crate::style::label(
                        format!("{:.0}%", self.zoom * 100.),
                        crate::style::text::SMALL,
                        colors.muted,
                    ))
                    .child(div().flex_1())
                    .child(Button::new("save-svg").small().label("Save SVG").on_click(
                        move |_, window, cx| {
                            crate::reply_export::save(
                                "diagram.svg",
                                source.as_bytes().to_vec(),
                                window,
                                cx,
                            );
                        },
                    )),
            )
            .child(
                div()
                    .id("diagram-scroll")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_scroll()
                    .child(
                        crate::style::row()
                            .justify_center()
                            .items_center()
                            .min_w_full()
                            .min_h_full()
                            .w(px(width + 32.))
                            .h(px(height + 32.))
                            .child(
                                div()
                                    .id("expanded-svg")
                                    .debug_selector(|| "expanded-svg".into())
                                    .flex_none()
                                    .role(gpui::Role::Image)
                                    .aria_label(self.diagram.title.to_string())
                                    .w(px(width))
                                    .h(px(height))
                                    .child(img(self.diagram.image.clone()).size_full()),
                            ),
                    ),
            )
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
            title: Arc::from(caption("title").unwrap_or("SVG diagram")),
            source: Arc::from(source),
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
    fn streaming_requires_a_matching_closing_fence() {
        assert!(!closed_fence("```svg diagram\n<svg/>"));
        assert!(!closed_fence("```svg diagram\n<svg/>\n``"));
        assert!(!closed_fence("```svg diagram\n<svg/>\n    ```"));
        assert!(!closed_fence("````svg diagram\n<svg/>\n```"));
        assert!(closed_fence("````svg diagram\n<svg/>\n ````"));
        assert!(closed_fence("~~~svg diagram\r\n<svg/>\r\n~~~"));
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

    #[gpui::test]
    fn a_streamed_svg_replaces_its_placeholder_when_the_fence_arrives(
        cx: &mut gpui::TestAppContext,
    ) {
        struct Reply(String);
        impl gpui::Render for Reply {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                super::super::reply_markdown(
                    crate::theme::palette(cx),
                    "streaming-svg",
                    &self.0,
                    true,
                    |_, _| {},
                )
            }
        }
        cx.update(gpui::init);
        let (reply, cx) = cx.add_window_view(|_, _| {
            Reply(format!("The water moves.\n\n```svg diagram\n{DIAGRAM}"))
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("markdown-svg-loading").is_some());
        assert!(cx.debug_bounds("markdown-svg-diagram").is_none());
        reply.update(cx, |reply, cx| {
            reply.0.push_str("\n```\n\nThen it rains.");
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("markdown-svg-loading").is_none());
        assert!(cx.debug_bounds("markdown-svg-diagram").is_some());
    }

    #[gpui::test]
    fn expanded_svg_zooms_and_fits_again(cx: &mut gpui::TestAppContext) {
        cx.update(gpui::init);
        let (diagram, _) = render_svg(DIAGRAM).unwrap();
        let (_, cx) = cx.add_window_view(|_, _| ExpandedDiagram { diagram, zoom: 1. });
        cx.simulate_resize(size(px(900.), px(640.)));
        cx.run_until_parked();
        let fitted = cx.debug_bounds("expanded-svg").unwrap().size;
        let zoom = cx.debug_bounds("diagram-zoom-in").unwrap().center();
        cx.simulate_click(zoom, Default::default());
        cx.run_until_parked();
        let zoomed = cx.debug_bounds("expanded-svg").unwrap().size;
        assert!(zoomed.width > fitted.width && zoomed.height > fitted.height);
        let fit = cx.debug_bounds("diagram-fit").unwrap().center();
        cx.simulate_click(fit, Default::default());
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("expanded-svg").unwrap().size, fitted);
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
