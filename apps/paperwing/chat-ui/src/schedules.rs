//! Calendar calculations shared by the desktop preview and the daemon clock.
use chrono::{DateTime, Days, Duration, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const FORMAT: &str = "%Y-%m-%d %H:%M";

pub fn now() -> i64 {
    Utc::now().timestamp()
}

pub fn local_zone() -> String {
    iana_time_zone::get_timezone()
        .ok()
        .and_then(|s| s.parse::<Tz>().ok())
        .unwrap_or(Tz::UTC)
        .to_string()
}

pub fn local_time(timestamp: i64, zone: &str) -> String {
    let Some(time) = DateTime::from_timestamp(timestamp, 0) else {
        return String::new();
    };
    time.with_timezone(&zone.parse::<Tz>().unwrap_or(Tz::UTC))
        .format(FORMAT)
        .to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Cadence {
    Once,
    Daily,
    Weekly,
}

impl Cadence {
    pub fn label(self) -> &'static str {
        match self {
            Self::Once => "Run once",
            Self::Daily => "Daily",
            Self::Weekly => "Weekly",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Calendar {
    pub cadence: Cadence,
    /// Local wall time. Weekly runs use the weekday of this date.
    pub start: String,
    /// IANA time zone, for example Asia/Kolkata.
    pub zone: String,
}

impl Calendar {
    pub fn first(&self) -> Result<i64, &'static str> {
        let zone: Tz = self
            .zone
            .parse()
            .map_err(|_| "Enter an IANA time zone such as Asia/Kolkata.")?;
        let start = self.start_time()?;
        zone.from_local_datetime(&start)
            .earliest()
            .map(|t| t.timestamp())
            .ok_or("That time does not exist in this time zone.")
    }

    fn start_time(&self) -> Result<NaiveDateTime, &'static str> {
        NaiveDateTime::parse_from_str(&self.start, FORMAT)
            .map_err(|_| "Enter the date and time as YYYY-MM-DD HH:MM.")
    }

    /// Keep the original wall time across DST. Run once in a repeated hour
    /// and use the first valid minute after a clock jumps forward.
    pub fn next(&self, previous: i64) -> Option<i64> {
        let days = match self.cadence {
            Cadence::Once => return None,
            Cadence::Daily => 1,
            Cadence::Weekly => 7,
        };
        let zone: Tz = self.zone.parse().ok()?;
        let date = DateTime::from_timestamp(previous, 0)?
            .with_timezone(&zone)
            .date_naive()
            .checked_add_days(Days::new(days))?;
        let local = date.and_time(self.start_time().ok()?.time());
        (0..=1440).find_map(|minutes| {
            let time = local.checked_add_signed(Duration::minutes(minutes))?;
            zone.from_local_datetime(&time)
                .earliest()
                .map(|t| t.timestamp())
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    Prompt,
    Tool {
        name: String,
    },
    Connection {
        account: String,
        action: String,
        label: String,
    },
}

impl Source {
    /// These known reads still obey stricter saved and current daemon grants.
    pub fn known_read(&self) -> bool {
        matches!(self, Self::Connection { action, .. } if matches!(action.as_str(),
            "googledocs.get_document_by_id" | "arxiv.search_papers" | "arxiv.list_recent_papers"
            | "gmail.list_messages" | "gmail.get_message" | "googledrive.list_files" | "googlesheets.get_values"))
    }

    pub fn label(&self) -> String {
        match self {
            Self::Prompt => "Prompt only".into(),
            Self::Tool { name } => name.clone(),
            Self::Connection { label, action, .. } => format!("{label} · {action}"),
        }
    }

    pub fn tools(&self) -> String {
        match self {
            Self::Prompt => "No external tools".into(),
            Self::Tool { name } => format!("{name} · approval required"),
            Self::Connection { action, .. } if self.known_read() => {
                format!("List actions and execute {action} only · server approvals apply")
            }
            Self::Connection { action, .. } => {
                format!("List actions and execute {action} only · execution requires approval")
            }
        }
    }
}

/// Arguments shown in the chat approval before the daemon assigns a schedule ID.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSchedule {
    pub title: String,
    /// Standalone instructions for a fresh chat, up to 64 KiB.
    pub prompt: String,
    pub calendar: Calendar,
    /// Copy one source from schedules.sources exactly.
    pub source: Source,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    RunNow,
    Pause,
    Resume,
    Cancel,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManageSchedule {
    #[schemars(with = "String")]
    pub id: Uuid,
    /// Exact title from schedules.list, checked against the selected ID.
    pub title: String,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Uuid>,
    pub id: Uuid,
    pub title: String,
    pub prompt: String,
    pub calendar: Calendar,
    pub source: Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Paused,
    Finished,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Running,
    Waiting,
    Paused,
    Completed,
    Failed,
    Stopped,
    Skipped,
    Deleted,
}

impl State {
    pub fn busy(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Running | Self::Waiting | Self::Paused
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Occurrence {
    pub due: i64,
    pub manual: Option<Uuid>,
    pub chat: Uuid,
    pub run_id: Option<i64>,
    pub state: State,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub spec: Spec,
    pub status: Status,
    pub next: Option<i64>,
    pub history: Vec<Occurrence>,
}

impl Schedule {
    pub fn busy(&self) -> bool {
        self.history.iter().rev().any(|run| run.state.busy())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Command {
    Run { request: Uuid },
    Pause,
    Resume,
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daylight_saving_keeps_wall_time_and_never_runs_twice() {
        let mut c = Calendar {
            zone: "America/New_York".into(),
            start: "2027-03-13 02:30".into(),
            cadence: Cadence::Daily,
        };
        let gap = c.next(c.first().unwrap()).unwrap();
        assert_eq!(local_time(gap, &c.zone), "2027-03-14 03:00");
        assert_eq!(
            local_time(c.next(gap).unwrap(), &c.zone),
            "2027-03-15 02:30"
        );
        c.start = "2027-03-14 02:30".into();
        assert!(c.first().is_err());
        c.cadence = Cadence::Weekly;
        c.start = "2027-10-31 01:30".into();
        let repeated = c.next(c.first().unwrap()).unwrap();
        assert_eq!(local_time(repeated, "UTC"), "2027-11-07 05:30");
        assert_eq!(
            local_time(c.next(repeated).unwrap(), &c.zone),
            "2027-11-14 01:30"
        );
    }
}
