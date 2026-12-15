//! Desktop layout preferences apply to every server. The transient window
//! constraint never overwrites the width the user chose.
use super::*;
use gpui::{CursorStyle, DragMoveEvent, Empty};

#[derive(Clone)]
struct ResizeSidebar;

fn constrain(width: f32, viewport: f32) -> f32 {
    width.clamp(204., (viewport - 560.).clamp(204., 480.))
}

impl Servers {
    pub(super) fn expanded_width(&self, viewport: f32) -> f32 {
        constrain(
            self.profiles.sidebar_width.map_or(SIDEBAR_WIDTH, f32::from),
            viewport,
        )
    }

    pub(super) fn workspace_width(&self, viewport: f32) -> f32 {
        viewport
            - if self.sidebar_expanded.unwrap_or(viewport > 860.) {
                self.expanded_width(viewport)
            } else {
                COLLAPSED_SIDEBAR_WIDTH
            }
    }

    pub(super) fn sidebar_handle(
        &self,
        c: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("resize-sidebar")
            .debug_selector(|| "resize-sidebar".into())
            .absolute()
            .right_0()
            .top_0()
            .bottom_0()
            .w(px(7.))
            .cursor(CursorStyle::ResizeLeftRight)
            .hover(move |d| d.bg(rgb(c.tint)).border_r_2().border_color(rgb(c.accent)))
            .on_drag(ResizeSidebar, |_, _, _, cx| cx.new(|_| Empty))
            .on_drag_move(
                cx.listener(|s, event: &DragMoveEvent<ResizeSidebar>, w, cx| {
                    let viewport = f32::from(w.viewport_size().width);
                    let width =
                        constrain(f32::from(event.event.position.x) + 3.5, viewport).round() as u16;
                    if s.profiles.sidebar_width == Some(width) {
                        return;
                    }
                    s.conversation.follow_if_near_bottom();
                    s.dock.follow_child_if_near_bottom();
                    s.profiles.sidebar_width = Some(width);
                    let delay = cx
                        .background_executor()
                        .timer(std::time::Duration::from_millis(220));
                    s.sidebar_save = Some(cx.spawn(async move |view, cx| {
                        delay.await;
                        let _ = view.update(cx, |s, _| s.persist_current_profiles());
                    }));
                    cx.notify();
                }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{MouseButton, TestAppContext, point, size};

    #[gpui::test]
    fn resize_clamp_and_restore(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|app| app.set_reduce_motion(true));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(Runtime::new().unwrap(), Some(path.clone()), cx);
            s.load = None;
            s.sidebar_expanded = Some(true);
            s
        });
        cx.simulate_resize(size(px(1200.), px(740.)));
        cx.run_until_parked();
        let start = cx.debug_bounds("resize-sidebar").unwrap().center();
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        for dx in [16., 144.] {
            cx.simulate_mouse_move(
                start + point(px(dx), px(0.)),
                MouseButton::Left,
                Default::default(),
            );
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(
            start + point(px(144.), px(0.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        let width = cx.debug_bounds("resize-sidebar").unwrap().center().x;
        assert!(width > start.x + px(130.));
        assert!(Profiles::load(&path).unwrap().sidebar_width.unwrap() > 350);
        cx.simulate_resize(size(px(850.), px(560.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("resize-sidebar").unwrap().center().x <= px(290.));
        cx.simulate_resize(size(px(1200.), px(740.)));
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("resize-sidebar").unwrap().center().x, width);
        for control in ["collapse-sidebar", "expand-sidebar"] {
            let pt = cx.debug_bounds(control).unwrap().center();
            cx.simulate_click(pt, Default::default());
            cx.run_until_parked();
        }
        assert_eq!(cx.debug_bounds("resize-sidebar").unwrap().center().x, width);
        cx.update(|_, app| assert!(view.read(app).workspace_width(1200.) > 800.));
    }
}
