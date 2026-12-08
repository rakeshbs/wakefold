//! Opt-in benchmark for independent durable runs and the SQLite-backed scheduler.
//!
//! `cargo test -p wakefold --release --test suspend capacity::timer_capacity_survives_restart -- --ignored --nocapture`
//!
//! Set `TMPDIR` to the filesystem under test. The preparer measures registration
//! and waiting state, then exits without closing SQLite. A fresh process starts
//! the scheduler before the shared deadline and verifies one durable completion
//! per agent. This uses a local scripted provider.
//!
//! - `WAKEFOLD_BENCH_AGENTS` sets the population (default 1,000).
//! - `WAKEFOLD_BENCH_HISTORY_TURNS` adds tool turns with 1 KiB arguments (default 0).
//! - `WAKEFOLD_BENCH_SLOTS` caps concurrent runs (default 16).
//! - `WAKEFOLD_BENCH_MODEL_MS` adds delay to the model call after wake (default 0).
//! - `WAKEFOLD_BENCH_DEADLINE_SECS` sets how far ahead to schedule the timers (default 8).
//!   Choose a deadline long enough to finish registration and reopen the database.
//! - `WAKEFOLD_BENCH_FREE_KIB` stops the run below this much free space (default 0).
//!
//! Wake latency is measured from the deadline to the first resumed model call.
//! The disk sample includes SQLite sidecar files and allocated workspace blocks.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_executor::block_on;
use futures_timer::Delay;
use serde_json::json;
use wakefold::{
    CancellationToken, JsonValue, Message, ModelRequest, ModelResponse, Provider, ProviderError,
    RunOptions, RunOutcome, ScheduledRunConfig, Skill, Tool, ToolCall, ToolError, ToolSpec, WaitOn,
    WorkspaceStore,
};

use super::{CHAT, ExternalWait, ONE, PROMPT, Workflow, suspended, timer_result};

const CHILD_STATE: &str = "WAKEFOLD_BENCH_CHILD_STATE";
const TEST_NAME: &str = "capacity::timer_capacity_survives_restart";
const SAMPLE_INTERVAL: usize = 32;

struct Settings {
    agents: NonZeroUsize,
    history_turns: usize,
    slots: NonZeroUsize,
    model_delay: Duration,
    deadline: Duration,
    free_kib: usize,
}

impl Settings {
    fn read() -> Self {
        Self {
            agents: NonZeroUsize::new(setting("WAKEFOLD_BENCH_AGENTS", 1_000)).unwrap(),
            history_turns: setting("WAKEFOLD_BENCH_HISTORY_TURNS", 0),
            slots: NonZeroUsize::new(setting("WAKEFOLD_BENCH_SLOTS", 16)).unwrap(),
            model_delay: Duration::from_millis(setting("WAKEFOLD_BENCH_MODEL_MS", 0) as u64),
            deadline: Duration::from_secs(setting("WAKEFOLD_BENCH_DEADLINE_SECS", 8) as u64),
            free_kib: setting("WAKEFOLD_BENCH_FREE_KIB", 0),
        }
    }

    fn options(&self) -> RunOptions {
        RunOptions::new(self.history_turns + 4)
    }

    fn check_space(&self, path: &Path) {
        if self.free_kib == 0 {
            return;
        }
        let output = read_command(Command::new("df").arg("-Pk").arg(path));
        let free_kib: usize = output
            .lines()
            .last()
            .and_then(|line| line.split_whitespace().nth(3))
            .expect("df must report available space in KiB")
            .parse()
            .unwrap();
        assert!(
            free_kib >= self.free_kib,
            "only {free_kib} KiB free, below the {} KiB reserve",
            self.free_kib
        );
    }
}

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name).map_or(default, |value| {
        value.parse().unwrap_or_else(|_| panic!("invalid {name}"))
    })
}

struct HistoryTool;

#[async_trait]
impl Tool for HistoryTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "record",
            "Record a benchmark payload",
            json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}),
        )
    }

    async fn call(&self, arguments: &JsonValue) -> Result<JsonValue, ToolError> {
        assert_eq!(arguments["text"].as_str().unwrap().len(), 1_024);
        Ok(json!(true))
    }
}

struct Prepare {
    history_turns: usize,
    text: String,
}

#[async_trait]
impl Provider for Prepare {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        if let Some(Message::Tool(result)) = request.messages.last() {
            let call = result.call_id.as_str();
            let step = if let Some(step) = call.strip_prefix("history-") {
                assert_eq!(result.value, json!(true));
                step.parse().unwrap()
            } else {
                assert_eq!(call, "load");
                0
            };
            if step < self.history_turns {
                return Ok(ToolCall::new(
                    format!("history-{}", step + 1),
                    "call_tool",
                    json!({"tool_name": "test.record", "arguments": {"text": self.text}}),
                )
                .into());
            }
            return Ok(ToolCall::new(
                "suspend",
                "call_tool",
                json!({"tool_name": "test.wait", "arguments": {}}),
            )
            .into());
        }

        Workflow {
            tool: "test.wait",
            result: None,
        }
        .complete_response(request)
        .await
    }
}

struct Resume {
    workflow: Workflow,
    deadline: Instant,
    model_delay: Duration,
    starts: Mutex<Vec<Duration>>,
    active: AtomicUsize,
    peak_active: AtomicUsize,
}

#[async_trait]
impl Provider for Resume {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        self.starts
            .lock()
            .unwrap()
            .push(Instant::now() - self.deadline);
        let active = self.active.fetch_add(1, Ordering::Relaxed) + 1;
        self.peak_active.fetch_max(active, Ordering::Relaxed);
        if !self.model_delay.is_zero() {
            Delay::new(self.model_delay).await;
        }
        let response = self.workflow.complete_response(request).await;
        self.active.fetch_sub(1, Ordering::Relaxed);
        response
    }
}

fn read_command(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?} failed: {:?}",
        output.stderr
    );
    String::from_utf8(output.stdout).unwrap()
}

fn rss_kib() -> u64 {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        return status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
    }
    read_command(Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]))
        .trim()
        .parse()
        .unwrap()
}

fn state_kib(path: &Path) -> u64 {
    read_command(Command::new("du").arg("-sk").arg(path))
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

fn prepare(path: &Path, settings: &Settings) -> ! {
    settings.check_space(path);
    let mut store = WorkspaceStore::open(path).unwrap();
    let baseline_rss_kib = rss_kib();
    let deadline = SystemTime::now() + settings.deadline;
    let result = timer_result(deadline);
    // Round to the same millisecond used by the durable scheduler.
    let wake_at = wake_at(&result);
    let tool = ExternalWait(WaitOn::Timer { wake_at });
    let tools: [&dyn Tool; 2] = [&tool, &HistoryTool];
    let skills = [Skill::new("test", "Benchmark waits", &tools)];
    let provider = Prepare {
        history_turns: settings.history_turns,
        text: "x".repeat(1_024),
    };
    let start = Instant::now();
    for run in 0..settings.agents.get() {
        if run.is_multiple_of(SAMPLE_INTERVAL) {
            settings.check_space(path);
        }
        let mut journal = store.open_journal(CHAT, &run.to_string()).unwrap();
        let outcome =
            block_on(journal.run_until_blocked(PROMPT, &provider, &skills, settings.options()))
                .unwrap();
        assert_eq!(suspended(outcome).on, WaitOn::Timer { wake_at });
    }
    let registration_ms = start.elapsed().as_millis();
    assert!(
        SystemTime::now() + Duration::from_millis(300) < wake_at,
        "registration took {registration_ms} ms; increase WAKEFOLD_BENCH_DEADLINE_SECS"
    );
    std::fs::write(path.join("deadline"), result.to_string()).unwrap();

    let cancellation = CancellationToken::new();
    block_on(async {
        let sample = async {
            Delay::new(Duration::from_millis(300)).await;
            assert!(
                SystemTime::now() < wake_at,
                "increase WAKEFOLD_BENCH_DEADLINE_SECS"
            );
            settings.check_space(path);
            eprintln!(
                "idle agents={} history_turns={} registration_ms={registration_ms} baseline_rss_kib={baseline_rss_kib} idle_rss_kib={} state_kib={}",
                settings.agents,
                settings.history_turns,
                rss_kib(),
                state_kib(path)
            );
            cancellation.cancel();
        };
        let scheduler = store.run_scheduler(
            ONE,
            &cancellation,
            |_| panic!("the preparer must leave its timers waiting"),
            |_, _| unreachable!(),
        );
        let ((), result) = futures_util::future::join(sample, scheduler).await;
        result.unwrap();
    });
    // Simulate a process exit without closing SQLite, so the next process must recover the WAL.
    std::process::exit(73);
}

fn wake_at(result: &JsonValue) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(result["wake_at_unix_ms"].as_u64().unwrap())
}

#[test]
#[ignore = "timer capacity benchmark with a process restart"]
fn timer_capacity_survives_restart() {
    let settings = Settings::read();
    if let Some(path) = std::env::var_os(CHILD_STATE) {
        prepare(Path::new(&path), &settings);
    }

    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_STATE, path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let result: JsonValue =
        serde_json::from_slice(&std::fs::read(path.join("deadline")).unwrap()).unwrap();
    let wake_at = wake_at(&result);
    let now = Instant::now();
    let deadline = now
        + wake_at
            .duration_since(SystemTime::now())
            .expect("increase WAKEFOLD_BENCH_DEADLINE_SECS");
    let provider = Resume {
        workflow: Workflow {
            tool: "test.wait",
            result: Some(result),
        },
        deadline,
        model_delay: settings.model_delay,
        starts: Mutex::new(Vec::new()),
        active: AtomicUsize::new(0),
        peak_active: AtomicUsize::new(0),
    };
    let tool = ExternalWait(WaitOn::Timer { wake_at });
    let tools: [&dyn Tool; 2] = [&tool, &HistoryTool];
    let skills = [Skill::new("test", "Benchmark waits", &tools)];
    let store = WorkspaceStore::open(path).unwrap();
    let cancellation = CancellationToken::new();
    let mut finished = HashSet::new();
    let mut drain = Duration::ZERO;
    let mut peak_rss_kib = rss_kib();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_secs(180),
            store.run_scheduler(
                settings.slots,
                &cancellation,
                |_| ScheduledRunConfig::new(&provider, &skills, settings.options()),
                |run, outcome| {
                    assert!(SystemTime::now() >= wake_at);
                    assert!(
                        matches!(outcome, RunOutcome::Finished(report) if report.answer == "done")
                    );
                    assert!(finished.insert(run.agent_id), "the run must finish once");
                    if finished.len().is_multiple_of(SAMPLE_INTERVAL) {
                        peak_rss_kib = peak_rss_kib.max(rss_kib());
                        settings.check_space(path);
                    }
                    if finished.len() == settings.agents.get() {
                        drain = deadline.elapsed();
                        cancellation.cancel();
                    }
                },
            ),
        )
        .await
        .expect("wake burst exceeded 180 seconds")
        .unwrap();
    });
    peak_rss_kib = peak_rss_kib.max(rss_kib());
    settings.check_space(path);
    assert_eq!(finished.len(), settings.agents.get());
    let mut starts = provider.starts.into_inner().unwrap();
    assert_eq!(starts.len(), finished.len());
    starts.sort_unstable();
    let p95 = starts[(starts.len() * 95).div_ceil(100) - 1];
    let database = rusqlite::Connection::open(path.join("wakefold.sqlite3")).unwrap();
    let completed_once: usize = database
        .query_row(
            "SELECT count(*) FROM (
                SELECT r.run_id FROM agent_runs r JOIN run_events e USING (run_id)
                WHERE r.status = 'completed' AND json_extract(e.event_json, '$.kind') = 'run_finished'
                GROUP BY r.run_id HAVING count(*) = 1
            )",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(completed_once, finished.len());
    eprintln!(
        "wake agents={} history_turns={} slots={} model_ms={} p95_start_ms={} drain_ms={} agents_per_second={:.1} peak_active={} sampled_peak_rss_kib={peak_rss_kib} completed_once={completed_once}",
        settings.agents,
        settings.history_turns,
        settings.slots,
        settings.model_delay.as_millis(),
        p95.as_millis(),
        drain.as_millis(),
        finished.len() as f64 / drain.as_secs_f64(),
        provider.peak_active.load(Ordering::Relaxed),
    );
}
