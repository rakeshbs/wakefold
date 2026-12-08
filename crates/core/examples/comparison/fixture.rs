use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const TOOL: &str = "call_tool";
pub const HOLD: Duration = Duration::from_millis(25);
pub const SETTLE: Duration = Duration::from_millis(100);

pub fn tag(agent: usize, turn: usize) -> String {
    format!("case-{agent}-{turn}")
}

pub fn turn(tag: &str) -> usize {
    tag.rsplit_once('-').unwrap().1.parse().unwrap()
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
        let (tag, result) = text.split_once('\n').unwrap();
        assert_eq!(result, self.result);
        tag
    }
}

pub struct Settings {
    pub agents: usize,
    pub turns: usize,
    pub wave: usize,
    pub state: PathBuf,
    reserve_kib: usize,
}

impl Settings {
    pub fn read() -> Self {
        let state = PathBuf::from(std::env::var_os("BENCH_STATE").expect("set BENCH_STATE"));
        assert!(
            state.read_dir().unwrap().next().is_none(),
            "BENCH_STATE must be an empty directory"
        );
        Self {
            agents: count("BENCH_AGENTS", 128),
            turns: count("BENCH_TURNS", 20),
            wave: count("BENCH_WAVE", 16),
            state,
            reserve_kib: count("BENCH_RESERVE_KIB", 24_576),
        }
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
            .unwrap()
            .split_whitespace()
            .nth(3)
            .unwrap()
            .parse()
            .unwrap();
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
            .unwrap()
            .parse()
            .unwrap()
    }

    pub fn describe(&self, engine: &str, replies: &Replies) {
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
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        // SAFETY: malloc_trim asks libc to release unused allocator pages.
        unsafe {
            libc::malloc_trim(0);
        }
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
    let output = command.output().unwrap();
    assert!(output.status.success(), "{command:?} failed");
    String::from_utf8(output.stdout).unwrap()
}

fn rss(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("run this benchmark on Linux");
    let field = format!("{field}:");
    status
        .lines()
        .find_map(|line| line.strip_prefix(&field))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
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
        let old = self.0.lock().unwrap().pending.insert(tag, Instant::now());
        assert!(old.is_none(), "duplicate delivery");
    }

    pub fn resume(&self, tag: &str) {
        let resumed = Instant::now();
        let mut times = self.0.lock().unwrap();
        let started = times.pending.remove(tag).expect("delivery before resume");
        times.elapsed.push(resumed - started);
    }

    pub fn report(&self, expected: usize) {
        let mut times = self.0.lock().unwrap();
        assert!(times.pending.is_empty());
        assert_eq!(times.elapsed.len(), expected);
        times.elapsed.sort_unstable();
        let percentile = |percent: usize| {
            times.elapsed[(expected * percent).div_ceil(100) - 1].as_secs_f64() * 1_000.0
        };
        println!(
            "resume samples={expected} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3}",
            percentile(50),
            percentile(95),
            percentile(99),
        );
    }
}
