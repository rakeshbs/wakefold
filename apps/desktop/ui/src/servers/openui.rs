//! Isolated macOS webviews for OpenUI replies inside the native transcript.
use super::*;
use crate::profiles::ReplyChoices;
use gpui::{Bounds, Pixels, WeakEntity, canvas};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSClipView, NSView};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use wakefold_chat_ui::{OpenUi, OpenUiDraft};
use wry::{WebView, WebViewBuilder, WebViewExtMacOS};

type Key = (i64, String);

const MAX_HEIGHT: f32 = 4000.;
const MAX_CSV_BYTES: usize = 192 * 1024;

pub(super) fn arrival_key(run: i64, reply: &str) -> String {
    format!("openui-{run}-{reply}")
}

#[derive(Default)]
pub(super) struct Replies {
    views: HashMap<Key, ReplyView>,
    unavailable: HashSet<Key>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Message {
    Ready,
    Height {
        revision: u32,
        height: f32,
    },
    Unavailable {
        revision: u32,
    },
    FollowUp {
        revision: u32,
        message: String,
    },
    ExportCsv {
        revision: u32,
        csv: String,
    },
    AskAboutPoint {
        revision: u32,
        point: ChartPoint,
    },
    RememberChoices {
        revision: u32,
        choices: ReplyChoices,
    },
    Scroll {
        delta: f32,
    },
}

fn valid_choices(choices: &ReplyChoices) -> bool {
    let key =
        |value: &str| (1..=128).contains(&value.len()) && !value.chars().any(char::is_control);
    choices.variables.iter().all(|(name, value)| {
        name.starts_with('$')
            && key(name)
            && (value.is_boolean()
                || value.is_number()
                || value.as_str().is_some_and(|value| value.len() <= 512))
    }) && choices
        .tabs
        .iter()
        .all(|(name, value)| key(name) && key(value))
        && choices
            .selects
            .iter()
            .all(|(name, value)| key(name) && !value.is_empty() && value.len() <= 512)
        && choices.sliders.iter().all(|(name, values)| {
            key(name)
                && (1..=4).contains(&values.len())
                && values.iter().all(|value| value.is_finite())
        })
        && serde_json::to_vec(choices).is_ok_and(|bytes| bytes.len() <= 8192)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChartPoint {
    chart: String,
    label: String,
    series: String,
    value: f64,
    x_label: Option<String>,
    y_label: Option<String>,
    chart_id: Option<String>,
    #[serde(default)]
    headings: Vec<String>,
    #[serde(default)]
    choices: Vec<String>,
}

impl ChartPoint {
    fn question(&self, card: &str) -> Option<(String, String)> {
        let label = self.label.trim();
        if label.is_empty()
            || !self.value.is_finite()
            || [&*self.chart, label, &*self.series]
                .into_iter()
                .chain(self.x_label.as_deref())
                .chain(self.y_label.as_deref())
                .any(|text| text.len() > 512)
        {
            return None;
        }
        let suggested = format!("What explains the value for {label}?");
        let mut details = vec![
            format!("Chart point from {card} ({})", self.chart),
            format!("Selected label: {label}"),
            format!("Value: {}", self.value),
        ];
        let (category, metric) = if self.chart == "HorizontalBarChart" {
            (self.y_label.as_deref(), self.x_label.as_deref())
        } else {
            (self.x_label.as_deref(), self.y_label.as_deref())
        };
        if let Some(id) = &self.chart_id {
            details.push(format!("Chart: {id}"));
        }
        if !self.headings.is_empty() {
            details.push(format!("Chart context: {}", self.headings.join(" · ")));
        }
        if !self.choices.is_empty() {
            details.push(format!("Active choices: {}", self.choices.join(", ")));
        }
        for (field, value) in [
            ("Series or scenario", Some(self.series.as_str())),
            ("Category axis and period", category),
            ("Metric and units", metric),
        ] {
            if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
                details.push(format!("{field}: {value}"));
            }
        }
        Some((suggested, details.join("\n")))
    }
}

enum Display {
    Loading,
    Visible(Pixels),
    Fallback,
}

struct ReplyView {
    token: Uuid,
    program: String,
    streaming: bool,
    choices: ReplyChoices,
    theme: crate::theme::Theme,
    revision: u32,
    animate_entrance: bool,
    loaded: bool,
    display: Display,
    in_frame: bool,
    geometry: Option<(Bounds<Pixels>, Bounds<Pixels>)>,
    webview: WebView,
    clip: objc2::rc::Retained<NSClipView>,
}

impl ReplyView {
    fn new(
        token: Uuid,
        program: String,
        streaming: bool,
        theme: crate::theme::Theme,
        animate_entrance: bool,
        canvas_window: &Window,
        tx: mpsc::Sender<Message>,
    ) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("OpenUI requires the macOS main thread")?;
        let page = include_str!("openui/reply.html")
            .replace("__NONCE__", &Uuid::new_v4().simple().to_string())
            .replace("__REPLY_SCRIPT__", include_str!("openui/reply.js"))
            .replace("__CHART_SCRIPT__", include_str!("openui/charts.js"))
            .replace("__CHOICES_SCRIPT__", include_str!("openui/choices.js"))
            .replace(
                "__OPENUI_STYLES__",
                include_str!("openui/vendor/openui-styles.css"),
            )
            .replace(
                "__OPENUI_RUNTIME__",
                include_str!("openui/vendor/openui-bundle.min.js"),
            );
        let webview = WebViewBuilder::new()
            .with_incognito(true)
            .with_transparent(true)
            .with_html(page)
            .with_navigation_handler(|url| matches!(url.as_str(), "about:blank" | "about:srcdoc"))
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_ipc_handler(move |request| {
                if request.body().len() <= 256 * 1024
                    && let Ok(message) = serde_json::from_str(request.body())
                {
                    let _ = tx.try_send(message);
                }
            })
            .build_as_child(canvas_window)?;
        let native = webview.webview();
        // SAFETY: Wry just attached this child to the live GPUI window on the main thread.
        let parent =
            unsafe { native.superview() }.context("OpenUI webview has no native parent")?;
        let clip = NSClipView::initWithFrame(mtm.alloc(), NSRect::ZERO);
        clip.setDrawsBackground(false);
        clip.setHidden(true);
        parent.addSubview(&clip);
        clip.setDocumentView(Some(&native));

        Ok(Self {
            token,
            program,
            streaming,
            choices: ReplyChoices::default(),
            theme,
            revision: 1,
            animate_entrance,
            loaded: false,
            display: Display::Loading,
            in_frame: false,
            geometry: None,
            webview,
            clip,
        })
    }

    fn send_theme(&self) -> wry::Result<()> {
        let theme = match self.theme {
            crate::theme::Theme::Dark => "dark",
            crate::theme::Theme::Light => "light",
        };
        self.webview
            .evaluate_script(&format!("setPaperwingTheme('{theme}')"))
    }

    fn send_program(&self) -> Result<()> {
        let program = serde_json::to_string(&self.program)?;
        let revision = self.revision;
        let streaming = self.streaming;
        let animate = revision == 1 && self.animate_entrance && !streaming;
        let choices = serde_json::to_string(&self.choices)?;
        self.webview.evaluate_script(&format!(
            "setPaperwingReply({program}, {revision}, {animate}, {streaming}, {choices})"
        ))?;
        Ok(())
    }

    fn position(&mut self, document: Bounds<Pixels>, visible: Bounds<Pixels>) {
        // SAFETY: The clip and its parent belong to the live window being painted.
        let parent = unsafe { self.clip.superview() };
        if self.geometry != Some((document, visible))
            && let Some(parent) = parent
        {
            self.clip.setFrame(native_rect(visible, &parent));
            let child = Bounds::new(document.origin - visible.origin, document.size);
            self.webview
                .webview()
                .setFrame(native_rect(child, &self.clip));
            self.clip.setBoundsOrigin(NSPoint::ZERO);
            self.geometry = Some((document, visible));
        }
        self.clip
            .setHidden(!matches!(self.display, Display::Visible(_)));
        self.in_frame = true;
    }
}

impl Drop for ReplyView {
    fn drop(&mut self) {
        self.clip.removeFromSuperview();
    }
}

fn native_rect(bounds: Bounds<Pixels>, parent: &NSView) -> NSRect {
    let height = f64::from(bounds.size.height);
    let top = f64::from(bounds.origin.y);
    let y = if parent.isFlipped() {
        top
    } else {
        parent.bounds().size.height - top - height
    };
    NSRect::new(
        NSPoint::new(f64::from(bounds.origin.x), y),
        NSSize::new(f64::from(bounds.size.width), height),
    )
}

impl Replies {
    pub(super) fn clear(&mut self) {
        self.views.clear();
        self.unavailable.clear();
    }

    fn finish_frame(&mut self) {
        for reply in self.views.values_mut() {
            if !std::mem::take(&mut reply.in_frame) {
                reply.clip.setHidden(true);
            }
        }
    }
}

impl Servers {
    pub(super) fn openui_block(&self, run: i64, reply: &OpenUi, cx: &mut Context<Self>) -> Div {
        self.openui_card(run, &reply.id, &reply.program, Some(&reply.fallback), cx)
    }

    pub(super) fn openui_preview(
        &self,
        run: i64,
        reply: &OpenUiDraft,
        cx: &mut Context<Self>,
    ) -> Div {
        self.openui_card(run, &reply.id, &reply.program, None, cx)
    }

    fn openui_card(
        &self,
        run: i64,
        id: &str,
        program: &str,
        fallback: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = (run, id.to_owned());
        let streaming = fallback.is_none();
        let colors = crate::theme::palette(cx);
        let replies = &self.conversation.openui;
        let view = replies.views.get(&key);
        let height = view.and_then(|view| {
            if (view.program == program || streaming || view.streaming)
                && let Display::Visible(height) = view.display
            {
                Some(height)
            } else {
                None
            }
        });
        let loading = !cfg!(test)
            && !replies.unavailable.contains(&key)
            && view.is_none_or(|view| matches!(view.display, Display::Loading))
            && self.conversation.arriving(arrival_key(run, id));
        let owner = cx.weak_entity();
        let program = program.to_owned();
        let layout = canvas(
            |bounds, window, _| (bounds, window.content_mask().bounds),
            move |_, (bounds, clip), window, app| {
                let visible = bounds.intersect(&clip);
                if !visible.is_empty() {
                    let _ = owner.update(app, |servers, cx| {
                        servers.layout_openui(
                            &key,
                            &program,
                            streaming,
                            (bounds, visible),
                            window,
                            cx,
                        );
                    });
                }
            },
        )
        .absolute()
        .inset_0();

        let card = column()
            .relative()
            .w_full()
            .when_some(height, |row, height| row.h(height))
            .when(height.is_none(), |row| row.min_h(px(48.)))
            .when_some(
                fallback.filter(|_| height.is_none() && !loading),
                |row, fallback| {
                    row.p(px(space::MD)).child(crate::markdown::markdown(
                        colors,
                        format!("openui-fallback-{run}-{id}"),
                        fallback,
                    ))
                },
            )
            .when(streaming && height.is_none(), |row| {
                row.p(px(space::MD)).child(chat_label(
                    format!("building-{run}-{id}"),
                    "Building reply…",
                    text::UI,
                    colors.muted,
                ))
            })
            .child(layout);

        let diagrams = if height.is_some() || loading {
            fallback.and_then(crate::markdown::diagram_blocks)
        } else {
            None
        };
        column()
            .debug_selector({
                let selector = if streaming {
                    format!("openui-preview-{run}-{id}")
                } else {
                    format!("openui-card-{run}-{id}")
                };
                move || selector.clone()
            })
            .w_full()
            .child(card)
            .when_some(diagrams, |column, diagrams| {
                column.child(crate::markdown::markdown(
                    colors,
                    format!("openui-diagrams-{run}-{id}"),
                    &diagrams,
                ))
            })
    }

    pub(super) fn openui_end_frame(cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |_, _, _, app| {
                let _ = owner.update(app, |servers, _| servers.conversation.openui.finish_frame());
            },
        )
        .absolute()
        .inset_0()
    }

    fn layout_openui(
        &mut self,
        key: &Key,
        program: &str,
        streaming: bool,
        (bounds, clip): (Bounds<Pixels>, Bounds<Pixels>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cfg!(test) {
            return;
        }
        if self.conversation.openui.unavailable.contains(key) {
            return;
        }
        let animate = self.conversation.arriving(arrival_key(key.0, &key.1));
        let theme = crate::theme::current(cx);
        let views = &mut self.conversation.openui.views;
        let view = match views.entry(key.clone()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let (tx, mut rx) = mpsc::channel(64);
                let token = Uuid::new_v4();
                let Ok(mut view) = ReplyView::new(
                    token,
                    program.to_owned(),
                    streaming,
                    theme,
                    animate,
                    window,
                    tx,
                ) else {
                    self.conversation.openui.unavailable.insert(key.clone());
                    self.conversation.transcript.list.remeasure();
                    cx.notify();
                    return;
                };
                if let Some(chat) = self.chat {
                    view.choices =
                        self.profiles
                            .reply_choices(&self.active.url, chat, key.0, &key.1);
                }
                let key = key.clone();
                cx.spawn_in(window, async move |owner: WeakEntity<Self>, cx| {
                    while let Some(message) = rx.recv().await {
                        if cx
                            .update(|window, cx| {
                                owner.update(cx, |servers, cx| {
                                    servers.openui_message(&key, token, message, window, cx);
                                })
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                entry.insert(view)
            }
        };
        if view.theme != theme {
            view.theme = theme;
            if view.loaded {
                let _ = view.send_theme();
            }
        }
        if view.program != program || view.streaming != streaming {
            if !view.streaming && !streaming {
                view.display = Display::Loading;
            }
            view.program = program.to_owned();
            view.streaming = streaming;
            view.revision += 1;
            if view.loaded && view.send_program().is_err() {
                view.display = Display::Fallback;
            }
        }
        view.position(bounds, clip);
    }

    fn openui_message(
        &mut self,
        key: &Key,
        token: Uuid,
        message: Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self
            .conversation
            .openui
            .views
            .get_mut(key)
            .filter(|view| view.token == token)
        else {
            return;
        };
        match message {
            Message::Ready => {
                view.loaded = true;
                if view.send_theme().is_err() || view.send_program().is_err() {
                    view.display = Display::Fallback;
                }
            }
            Message::Height { revision, height }
                if revision == view.revision && !matches!(view.display, Display::Fallback) =>
            {
                if !(1. ..=MAX_HEIGHT).contains(&height) {
                    view.display = Display::Fallback;
                } else if matches!(view.display, Display::Visible(previous) if previous == px(height))
                {
                    return;
                } else {
                    view.display = Display::Visible(px(height));
                }
                self.conversation.transcript.follow_if_near_bottom();
                self.conversation.transcript.list.remeasure();
                cx.notify();
            }
            Message::Unavailable { revision } if revision == view.revision => {
                view.display = Display::Fallback;
                self.conversation.transcript.follow_if_near_bottom();
                self.conversation.transcript.list.remeasure();
                cx.notify();
            }
            Message::FollowUp { revision, message }
                if revision == view.revision
                    && !view.streaming
                    && matches!(view.display, Display::Visible(_))
                    && (1..=8192).contains(&message.trim().len()) =>
            {
                self.send_openui_followup(&message, window, cx);
            }
            Message::ExportCsv { revision, csv }
                if revision == view.revision
                    && !view.streaming
                    && matches!(view.display, Display::Visible(_))
                    && (1..=MAX_CSV_BYTES).contains(&csv.len()) =>
            {
                crate::reply_export::save("chart.csv", csv.into_bytes(), window, cx);
            }
            Message::AskAboutPoint { revision, point }
                if revision == view.revision
                    && !view.streaming
                    && matches!(view.display, Display::Visible(_)) =>
            {
                if let Some((question, details)) = point.question(&key.1) {
                    self.compose_openui_question(&question, &details, window, cx);
                }
            }
            Message::RememberChoices { revision, choices }
                if revision == view.revision
                    && !view.streaming
                    && choices != view.choices
                    && valid_choices(&choices) =>
            {
                let Some(chat) = self.chat else { return };
                let mut profiles = self.profiles.clone();
                profiles.set_reply_choices(&self.active.url, chat, key.0, &key.1, choices.clone());
                if let Err(error) = self.save_profiles(profiles) {
                    self.config_error = Some(error.to_string());
                } else {
                    // The renderer already applied the interaction. Keep the last
                    // saved values for any subsequent revision of this card.
                    if let Some(view) = self.conversation.openui.views.get_mut(key) {
                        view.choices = choices;
                    }
                }
                cx.notify();
            }
            Message::Scroll { delta } if delta.is_finite() => {
                self.conversation
                    .transcript
                    .list
                    .scroll_by(px(delta.clamp(-500., 500.)));
                cx.notify();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_question_uses_the_selected_value_and_its_axis_context() {
        let point: ChartPoint = serde_json::from_value(serde_json::json!({
            "chart":"BarChart", "label":"Delhi", "series":"Annual average",
            "value":62.4, "x_label":"Indian states", "y_label":"PM2.5 (µg/m³)",
            "chart_id":"north_chart", "headings":["Period 2024","North shop"],
            "choices":["scenario = conservative"],
        }))
        .unwrap();
        let (question, details) = point.question("pollution").unwrap();
        assert_eq!(question, "What explains the value for Delhi?");
        for expected in [
            "pollution",
            "Delhi",
            "Annual average",
            "north_chart",
            "North shop",
            "scenario = conservative",
            "62.4",
            "2024",
            "PM2.5 (µg/m³)",
        ] {
            assert!(details.contains(expected), "{expected}");
        }
    }
    #[test]
    fn horizontal_chart_question_uses_the_value_axis_for_units() {
        let point: ChartPoint = serde_json::from_value(serde_json::json!({
            "chart":"HorizontalBarChart", "label":"Delhi", "series":"Annual",
            "value":60, "x_label":"PM2.5 (µg/m³)", "y_label":"State (2024)"
        }))
        .unwrap();
        let (_, details) = point.question("pollution").unwrap();
        assert!(details.contains("Category axis and period: State (2024)"));
        assert!(details.contains("Metric and units: PM2.5 (µg/m³)"));
    }
}
