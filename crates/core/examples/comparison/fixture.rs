use std::collections::HashMap;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const TOOL: &str = "call_tool";
pub const HOLD: Duration = Duration::from_millis(25);
pub const SETTLE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Full,
    Prepare,
    Resume,
}

#[derive(Serialize, Deserialize)]
pub struct PendingResult {
    pub tag: String,
    pub address: String,
}

pub fn tag(agent: usize, turn: usize) -> String {
    format!("case-{agent}-{turn}")
}

pub fn turn(tag: &str) -> usize {
    tag.rsplit_once('-')
        .expect("case tag ends in a turn number")
        .1
        .parse()
        .expect("turn number is numeric")
}

pub fn arguments(tag: &str) -> Value {
    json!({"tool_name": "benchmark.lookup", "arguments": {"case": tag}})
}

pub struct Replies {
    pub request: String,
    pub answer: String,
    result: String,
}

impl Replies {
    pub fn new() -> Self {
        Self {
            request: "I will check the saved fixture and use its result to complete the offline report. "
                .repeat(14),
            answer: "The fixture returned the expected values. The offline check completed successfully. "
                .repeat(14),
            result: "The fixture contains the expected values and the verification passed. ".repeat(5),
        }
    }

    pub fn tool_result(&self, tag: &str) -> String {
        format!("{tag}\n{}", self.result)
    }

    pub fn check_result<'a>(&self, text: &'a str) -> &'a str {
        let (tag, result) = text
            .split_once('\n')
            .expect("tool result starts with a case tag");
        assert_eq!(result, self.result);
        tag
    }
}

pub struct Settings {
    pub agents: usize,
    pub turns: usize,
    pub wave: usize,
    pub state: PathBuf,
    pub phase: Phase,
    reserve_kib: usize,
    handoff: Option<PathBuf>,
}

impl Settings {
    pub fn read() -> Self {
        let state = PathBuf::from(std::env::var_os("BENCH_STATE").expect("set BENCH_STATE"));
        let phase = match std::env::var("BENCH_PHASE").as_deref() {
            Err(std::env::VarError::NotPresent) | Ok("full") => Phase::Full,
            Ok("prepare") => Phase::Prepare,
            Ok("resume") => Phase::Resume,
            _ => panic!("BENCH_PHASE must be full, prepare, or resume"),
        };
        let empty = state.read_dir().expect("open BENCH_STATE").next().is_none();
        assert_eq!(
            empty,
            phase != Phase::Resume,
            "use fresh state for full/prepare and saved state for resume"
        );
        let handoff = (phase != Phase::Full).then(|| {
            let file = PathBuf::from(
                std::env::var_os("BENCH_HANDOFF").expect("set BENCH_HANDOFF outside BENCH_STATE"),
            );
            let parent = file.parent().expect("BENCH_HANDOFF names a file");
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            let parent = parent
                .canonicalize()
                .expect("open the BENCH_HANDOFF directory");
            let store = state.canonicalize().expect("open BENCH_STATE");
            assert!(
                !parent.starts_with(store),
                "BENCH_HANDOFF belongs outside BENCH_STATE"
            );
            file
        });
        Self {
            agents: count("BENCH_AGENTS", 128),
            turns: count("BENCH_TURNS", 20),
            wave: count("BENCH_WAVE", 16),
            state,
            phase,
            reserve_kib: count("BENCH_RESERVE_KIB", 24_576),
            handoff,
        }
    }

    pub fn park(&self, turn: usize) -> bool {
        self.phase == Phase::Prepare && turn == self.turns
    }

    pub fn expected(&self) -> usize {
        match self.phase {
            Phase::Full => self.agents * self.turns,
            Phase::Prepare => self.agents * (self.turns - 1),
            Phase::Resume => self.agents,
        }
    }

    pub fn read_pending(&self) -> Vec<PendingResult> {
        let file = self.handoff.as_ref().expect("resume has a host handoff");
        let pending = std::fs::read(file).expect("read the external tool handoff");
        let pending =
            serde_json::from_slice::<Vec<PendingResult>>(&pending).expect("decode tool handoff");
        self.check_pending(&pending);
        pending
    }

    pub fn exit_with_pending(
        &self,
        pending: &[PendingResult],
        latency: &Latencies,
        start: Instant,
    ) -> ! {
        self.check_pending(pending);
        latency.report(self.expected());
        println!(
            "prepared completed={} pending={} elapsed_s={:.3} live_state_kib={}",
            self.expected(),
            pending.len(),
            start.elapsed().as_secs_f64(),
            self.state_kib()
        );
        let file = self.handoff.as_ref().expect("prepare has a host handoff");
        let bytes = serde_json::to_vec(pending).expect("encode tool handoff");
        let mut handoff = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(file)
            .expect("create a fresh external tool handoff");
        handoff
            .write_all(&bytes)
            .expect("save the external tool handoff");
        drop(handoff);
        // Leave the engine and its stores open so the next process must reload them.
        std::process::exit(73);
    }

    fn check_pending(&self, pending: &[PendingResult]) {
        let mut actual: Vec<_> = pending.iter().map(|result| result.tag.as_str()).collect();
        actual.sort_unstable();
        let mut expected: Vec<_> = (0..self.agents)
            .map(|agent| tag(agent, self.turns))
            .collect();
        expected.sort_unstable();
        assert_eq!(actual, expected, "one pending last turn per agent");
    }

    pub fn batches(&self) -> impl Iterator<Item = Range<usize>> {
        (0..self.agents)
            .step_by(self.wave)
            .map(|first| first..(first + self.wave).min(self.agents))
    }

    pub fn check_space(&self) {
        let usage = output(Command::new("df").arg("-Pk").arg(&self.state));
        let available: usize = usage
            .lines()
            .last()
            .expect("df reports one filesystem for BENCH_STATE")
            .split_whitespace()
            .nth(3)
            .expect("df reports available space")
            .parse()
            .expect("available space is numeric");
        assert!(
            available >= self.reserve_kib,
            "available space dropped below {} KiB",
            self.reserve_kib
        );
    }

    pub fn state_kib(&self) -> usize {
        output(Command::new("du").arg("-sk").arg(&self.state))
            .split_whitespace()
            .next()
            .expect("du reports the allocated size")
            .parse()
            .expect("allocated size is numeric")
    }

    pub fn describe(&self, engine: &str, replies: &Replies) {
        println!("phase mode={:?} pid={}", self.phase, std::process::id());
        println!(
            "run engine={engine} agents={} turns={} wave={} hold_ms={} request_bytes={} answer_bytes={} sample_result_bytes={} baseline_rss_kib={}",
            self.agents,
            self.turns,
            self.wave,
            HOLD.as_millis(),
            replies.request.len(),
            replies.answer.len(),
            replies.tool_result(&tag(0, 1)).len(),
            rss("VmRSS"),
        );
    }

    pub fn sample(&self, agents: usize) {
        super::trim_allocator();
        self.check_space();
        println!(
            "idle agents={agents} rss_kib={} peak_rss_kib={} state_kib={}",
            rss("VmRSS"),
            rss("VmHWM"),
            self.state_kib(),
        );
    }
}

fn count(name: &str, default: usize) -> usize {
    let value = std::env::var(name).map_or(default, |text| {
        text.parse().unwrap_or_else(|_| panic!("invalid {name}"))
    });
    assert!(value > 0, "{name} must be positive");
    value
}

fn output(command: &mut Command) -> String {
    let output = command.output().expect("launch filesystem measurement");
    assert!(output.status.success(), "{command:?} failed");
    String::from_utf8(output.stdout).expect("filesystem measurement output is UTF-8")
}

fn rss(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("run this benchmark on Linux");
    let field = format!("{field}:");
    status
        .lines()
        .find_map(|line| line.strip_prefix(&field))
        .expect("process status includes memory usage")
        .split_whitespace()
        .next()
        .expect("process memory usage has a numeric field")
        .parse()
        .expect("process memory usage is numeric")
}

#[derive(Default)]
pub struct Latencies(Mutex<DeliveryTimes>);

#[derive(Default)]
struct DeliveryTimes {
    pending: HashMap<String, Instant>,
    elapsed: Vec<Duration>,
}

impl Latencies {
    pub fn deliver(&self, tag: String) {
        let old = self
            .0
            .lock()
            .expect("delivery timing mutex")
            .pending
            .insert(tag, Instant::now());
        assert!(old.is_none(), "duplicate delivery");
    }

    pub fn resume(&self, tag: &str) {
        let resumed = Instant::now();
        let mut times = self.0.lock().expect("delivery timing mutex");
        let started = times.pending.remove(tag).expect("delivery before resume");
        times.elapsed.push(resumed - started);
    }

    pub fn report(&self, expected: usize) {
        self.report_as("resume", expected);
    }

    pub fn report_as(&self, metric: &str, expected: usize) {
        let mut times = self.0.lock().expect("delivery timing mutex");
        assert!(times.pending.is_empty());
        assert_eq!(times.elapsed.len(), expected);
        if expected == 0 {
            println!("{metric} samples=0");
            return;
        }
        times.elapsed.sort_unstable();
        let percentile = |percent: usize| {
            times.elapsed[(expected * percent).div_ceil(100) - 1].as_secs_f64() * 1_000.0
        };
        println!(
            "{metric} samples={expected} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3}",
            percentile(50),
            percentile(95),
            percentile(99),
        );
    }
}
