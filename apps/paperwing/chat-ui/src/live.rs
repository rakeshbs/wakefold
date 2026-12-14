//! Server-owned dashboards. Only the display snapshot travels to Home.
use crate::schedules::Calendar;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Dashboard {
    pub id: Uuid,
    pub chat: Uuid,
    pub title: String,
    pub source: String,
    pub revision: u64,
    pub updated: i64,
    pub error: Option<String>,
    #[serde(default)]
    pub schedule: Option<RefreshSchedule>,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub revision: u64,
    pub updated: i64,
    pub html: String,
    pub input: String,
    #[serde(default)]
    pub summary: Option<Summary>,
    #[serde(default)]
    pub source_run: Option<SourceRun>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SourceRun {
    pub chat: Uuid,
    pub run: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Summary {
    pub changed_fields: usize,
    pub metrics: Vec<Metric>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Metric {
    pub field: String,
    pub count: bool,
    pub current: f64,
    pub previous: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    Above,
    Below,
}

impl Comparison {
    pub fn label(self) -> &'static str {
        match self {
            Self::Above => "above",
            Self::Below => "below",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// An exact top-level numeric or array field. Arrays use their length.
    pub field: String,
    pub comparison: Comparison,
    pub threshold: f64,
}

impl Rule {
    pub fn matches(&self, value: f64) -> bool {
        match self.comparison {
            Comparison::Above => value > self.threshold,
            Comparison::Below => value < self.threshold,
        }
    }

    pub fn label(&self) -> String {
        format!(
            "{} {} {}",
            self.field,
            self.comparison.label(),
            self.threshold
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuleChange {
    Add { rule: Rule },
    Remove { rule: Rule },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DashboardAlert {
    pub id: Uuid,
    pub dashboard: Uuid,
    pub title: String,
    pub revision: u64,
    pub updated: i64,
    pub rule: Rule,
    pub previous: f64,
    pub current: f64,
}

/// Interval refreshes keep their original phase. Calendar refreshes follow
/// local wall time, using the same DST rules as scheduled reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Timing {
    Interval {
        /// Whole minutes between reads, at least one.
        minutes: std::num::NonZeroU32,
    },
    Calendar {
        calendar: Calendar,
    },
}

impl Timing {
    pub fn label(&self) -> String {
        match self {
            Self::Interval { minutes } if minutes.get() == 1 => "Every minute".into(),
            Self::Interval { minutes } => format!("Every {minutes} minutes"),
            Self::Calendar { calendar } => format!(
                "{} · {} · {}",
                calendar.cadence.label(),
                calendar.start,
                calendar.zone
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshSchedule {
    pub timing: Timing,
    pub next: Option<i64>,
    pub paused: bool,
    pub last_attempt: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Set { timing: Timing },
    Pause,
    Resume,
    Remove,
}

impl RefreshSchedule {
    pub fn new(timing: Timing, time: i64) -> Result<Self, &'static str> {
        let next = match &timing {
            Timing::Interval { minutes } => time + i64::from(minutes.get()) * 60,
            Timing::Calendar { calendar } => calendar.first()?,
        };
        if next <= time {
            return Err("Choose a future start time.");
        }
        Ok(Self {
            timing,
            next: Some(next),
            paused: false,
            last_attempt: None,
        })
    }

    pub fn due(&self) -> Option<i64> {
        self.next.filter(|_| !self.paused)
    }

    /// Coalesce missed ticks. Resume skips all paused occurrences.
    pub fn advance(&mut self, time: i64) {
        let Some(mut next) = self.next.filter(|&n| n <= time) else {
            return;
        };
        match &self.timing {
            Timing::Interval { minutes } => {
                let step = i64::from(minutes.get()) * 60;
                self.next = Some(time + step - (time - next) % step);
            }
            Timing::Calendar { calendar } => {
                while next <= time {
                    let Some(later) = calendar.next(next).filter(|&t| t > next) else {
                        self.next = None;
                        return;
                    };
                    next = later;
                }
                self.next = Some(next);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedules::{Cadence, local_time};

    #[test]
    fn interval_keeps_its_phase_after_downtime() {
        let mut schedule = RefreshSchedule::new(
            Timing::Interval {
                minutes: 5.try_into().unwrap(),
            },
            10,
        )
        .unwrap();
        assert_eq!(schedule.due(), Some(310));
        schedule.advance(310);
        assert_eq!(schedule.due(), Some(610));
        schedule.advance(300_042);
        assert_eq!(schedule.due(), Some(300_310));
        schedule.paused = true;
        assert_eq!(schedule.due(), None);
    }

    #[test]
    fn wall_time_follows_dst_and_run_once_finishes() {
        let calendar = Calendar {
            cadence: Cadence::Daily,
            start: "2026-03-07 09:00".into(),
            zone: "America/New_York".into(),
        };
        let start = calendar.first().unwrap();
        let mut daily = RefreshSchedule::new(
            Timing::Calendar {
                calendar: calendar.clone(),
            },
            start - 1,
        )
        .unwrap();
        daily.advance(start);
        assert_eq!(
            local_time(daily.due().unwrap(), &calendar.zone),
            "2026-03-08 09:00"
        );
        assert_eq!(daily.due(), Some(start + 23 * 3600));
        let once = Timing::Calendar {
            calendar: Calendar {
                cadence: Cadence::Once,
                ..calendar
            },
        };
        assert!(RefreshSchedule::new(once.clone(), start).is_err());
        let mut once = RefreshSchedule::new(once, start - 1).unwrap();
        once.advance(start);
        assert_eq!(once.due(), None);
    }
}
