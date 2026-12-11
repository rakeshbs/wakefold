//! A delegated run shares one paper simulation across its card and detail panel.
use super::{Action, Expression, Framing, Intent, Motion, Rig, Snapshot};
use gpui::{Context, Render, Window, canvas, prelude::*};
use std::{rc::Rc, time::Instant};

pub(crate) struct ChildPortrait {
    rig: Rc<Rig>,
    motion: Motion,
    last_paint: Option<Instant>,
    frame_pending: bool,
}

impl ChildPortrait {
    pub(crate) fn new(color: usize, intent: Intent) -> Self {
        Self {
            rig: Rig::for_child(color),
            motion: Motion::new(intent, (color % 1024 + 1) as u32),
            last_paint: None,
            frame_pending: false,
        }
    }

    fn recently_visible(&self) -> bool {
        self.last_paint
            .is_some_and(|at| at.elapsed().as_secs_f32() < Action::Celebrate.duration())
    }

    pub(crate) fn resting(&self) -> bool {
        self.motion.intent.frozen && (!self.recently_visible() || !self.motion.active())
    }

    pub(crate) fn set_intent(&mut self, intent: Intent, cx: &mut Context<Self>) {
        if self.motion.intent == intent {
            return;
        }
        let finished = intent.frozen && !self.motion.intent.frozen;
        let outcome = match intent.expression {
            Expression::Concerned => Some(Action::Concern),
            Expression::Asleep => Some(Action::Celebrate),
            _ => None,
        };
        self.motion.set_reduced(cx.reduce_motion());
        self.motion.set_intent(intent);
        if finished {
            if let Some(action) = outcome
                && self.recently_visible()
            {
                self.motion.react("outcome", action, 0.65);
            } else {
                self.motion.settle();
            }
        }
        cx.notify();
    }
}

impl Render for ChildPortrait {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.motion.set_reduced(cx.reduce_motion());
        let entity = cx.entity();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                entity.update(cx, |portrait, cx| {
                    let now = Instant::now();
                    if portrait.motion.intent.frozen && !portrait.recently_visible() {
                        // A collapsed turn can hide the entire outcome reaction.
                        portrait.motion.finish_gesture();
                    }
                    portrait.last_paint = Some(now);
                    let dark = crate::theme::current(cx) == crate::theme::Theme::Dark;
                    portrait.rig.paint(
                        &Snapshot::of(&portrait.motion),
                        bounds,
                        dark,
                        Framing::Portrait,
                        window,
                        cx,
                    );
                    // Both placements paint the same pose. Only a visible placement starts the clock.
                    if portrait.motion.active() && !portrait.frame_pending {
                        portrait.frame_pending = true;
                        cx.on_next_frame(window, move |portrait, _, cx| {
                            portrait.frame_pending = false;
                            portrait.motion.advance(now.elapsed().as_secs_f32());
                            cx.notify();
                        });
                    }
                });
            },
        )
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, div, px};

    struct TwoPlacements(Entity<ChildPortrait>);
    impl Render for TwoPlacements {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(div().id("card").size(px(34.)).child(self.0.clone()))
                .child(div().id("panel").size(px(52.)).child(self.0.clone()))
        }
    }

    #[gpui::test]
    fn both_placements_share_a_tick_and_an_outcome(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            TwoPlacements(cx.new(|_| ChildPortrait::new(1, Intent::default())))
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            let portrait = view.read(app).0.clone();
            assert!(portrait.read(app).frame_pending);
            assert_eq!(window.simulate_next_frame(app), 1);
            assert!(portrait.read(app).motion.time > 0.);
            assert!(!portrait.read(app).frame_pending);
            portrait.update(app, |p, cx| {
                let done = Intent {
                    activity: super::super::Activity::Stopped,
                    expression: Expression::Asleep,
                    frozen: true,
                    ..Default::default()
                };
                p.set_intent(done.clone(), cx);
                assert_eq!(p.motion.playing(), Some(Action::Celebrate));
                p.motion.advance(0.05);
                p.set_intent(done, cx);
                assert_eq!(p.motion.playing(), Some(Action::Celebrate));
            });
            app.set_reduce_motion(true);
            window.refresh();
        });
        cx.run_until_parked();
        cx.update(|_, app| {
            let motion = &view.read(app).0.read(app).motion;
            assert!(motion.sleeping());
            assert!(!motion.active());
        });
    }
}
