//! Only live changes to the latest turn send paper between the two portraits.
use super::*;
use crate::nori::Delivery;
use gpui::{Bounds, Pixels, canvas};
use std::{
    cell::Cell,
    collections::BTreeMap,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Flights {
    root: Option<i64>,
    trips: BTreeMap<i64, Trip>,
}

struct Trip {
    start: Option<Instant>,
    leg: Delivery,
    progress: f32,
    report_pending: bool,
    card: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Trip {
    fn new(leg: Delivery) -> Self {
        Self {
            start: None,
            leg,
            progress: 0.,
            report_pending: false,
            card: Rc::default(),
        }
    }

    fn advance(&mut self, now: Instant, stagger: usize) -> bool {
        let start = *self
            .start
            .get_or_insert_with(|| now + Duration::from_millis(75 * stagger.min(4) as u64));
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        self.progress = elapsed / self.leg.seconds();
        if self.progress >= 1. && self.report_pending {
            self.progress = (elapsed - self.leg.seconds()) / Delivery::Report.seconds();
            self.leg = Delivery::Report;
            self.start = Some(start + Duration::from_secs_f32(Delivery::Delegate.seconds()));
            self.report_pending = false;
        }
        self.progress < 1.
    }
}

impl Flights {
    pub(super) fn sync(&mut self, previous: &[Run], runs: &[Run]) {
        let root = runs.iter().rfind(|r| r.parent_agent_id.is_none());
        let Some(root) = root.filter(|r| !matches!(r.status.as_str(), "stopped" | "failed")) else {
            *self = Self::default();
            return;
        };
        if self.root.replace(root.run_id) != Some(root.run_id) {
            self.trips.clear();
        }
        for child in runs
            .iter()
            .filter(|r| r.spawned_by_run_id == Some(root.run_id))
        {
            // Snapshots contain the entire chat in increasing run order.
            let old = previous
                .binary_search_by_key(&child.run_id, |r| r.run_id)
                .ok()
                .map(|i| &previous[i]);
            if old.is_none() && (!child.finished() || child.status == "completed") {
                self.trips
                    .insert(child.run_id, Trip::new(Delivery::Delegate));
            }
            if child.finished() && !old.is_some_and(Run::finished) {
                self.finished(child);
            }
        }
    }

    pub(super) fn finished(&mut self, child: &Run) {
        if child.spawned_by_run_id != self.root || self.root.is_none() {
            return;
        }
        if child.status == "completed" {
            // A fast result must not interrupt its own departure.
            let trip = self
                .trips
                .entry(child.run_id)
                .or_insert_with(|| Trip::new(Delivery::Report));
            trip.report_pending = trip.leg == Delivery::Delegate;
        } else {
            self.trips.remove(&child.run_id);
        }
    }

    pub(super) fn advance(&mut self, now: Instant) -> bool {
        let mut stagger = 0;
        self.trips.retain(|_, trip| {
            let new = trip.start.is_none();
            let active = trip.advance(now, stagger);
            stagger += usize::from(new);
            active
        });
        !self.trips.is_empty()
    }

    pub(super) fn active(&self, root: i64) -> bool {
        self.root == Some(root) && !self.trips.is_empty()
    }

    pub(super) fn placeholder(&self, id: i64) -> Option<impl IntoElement + use<>> {
        let card = self.trips.get(&id)?.card.clone();
        Some(canvas(move |bounds, _, _| card.set(Some(bounds)), |_, _, _, _| ()).size_full())
    }
}

impl Servers {
    // Paint last in the answer, inside the transcript's clip. The actual card
    // stays clickable and the inspector keeps its shared, live portrait.
    pub(super) fn deliveries(
        &self,
        children: &[&Run],
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let parent = self.portrait.read(cx).bounds();
        let frames: Vec<_> = children
            .iter()
            .filter_map(|child| {
                let trip = self.conversation.flights.trips.get(&child.run_id)?;
                Some((
                    trip.card.clone(),
                    trip.leg,
                    trip.progress,
                    self.child_index(child),
                ))
            })
            .collect();
        canvas(
            |_, _, _| (),
            move |_, _, window, cx| {
                if let Some(nori) = parent.get() {
                    for (card, leg, t, color) in frames {
                        if let Some(bounds) = card.take() {
                            leg.paint(t, color, nori, bounds, window, cx);
                        }
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_results_take_both_legs_and_stale_frames_expire() {
        let now = Instant::now();
        let mut trip = Trip::new(Delivery::Delegate);
        trip.report_pending = true;
        assert!(trip.advance(now, 0));
        assert!(trip.advance(now + Duration::from_millis(610), 0));
        assert_eq!(trip.leg, Delivery::Delegate);
        assert!(trip.advance(now + Duration::from_millis(875), 0));
        assert_eq!(trip.leg, Delivery::Report);
        assert!((0.15..0.20).contains(&trip.progress));
        assert!(!trip.advance(now + Duration::from_millis(1600), 0));
        let mut late = Trip::new(Delivery::Delegate);
        late.report_pending = true;
        assert!(late.advance(now, 2));
        assert!(!late.advance(now + Duration::from_secs(3), 0));
    }
}
