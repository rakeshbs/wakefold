use std::fmt;
use std::io::{self, BufWriter, Write};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

#[derive(Default)]
struct Point {
    nanos: u128,
    stage: String,
    run_id: i64,
    tag: String,
}

impl Visit for Point {
    fn record_i64(&mut self, field: &Field, value: i64) {
        if field.name() == "run_id" {
            self.run_id = value;
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "stage" => self.stage = value.into(),
            "tag" => self.tag = value.into(),
            _ => {}
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn fmt::Debug) {}
}

struct Capture {
    origin: Instant,
    points: Mutex<Vec<Point>>,
}

#[derive(Clone)]
pub struct ResumeProfile(Arc<Capture>);

impl ResumeProfile {
    pub fn install(agents: usize) -> Self {
        let origin = Instant::now();
        #[cfg(target_os = "linux")]
        {
            let mut monotonic = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: clock_gettime writes one timespec to the live local value.
            let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut monotonic) };
            assert_eq!(result, 0, "read the Linux monotonic clock");
            println!(
                "trace_clock monotonic_ns={} uncertainty_ns={}",
                i128::from(monotonic.tv_sec) * 1_000_000_000 + i128::from(monotonic.tv_nsec),
                origin.elapsed().as_nanos(),
            );
        }
        let profile = Self(Arc::new(Capture {
            origin,
            points: Mutex::new(Vec::with_capacity(agents * 24)),
        }));
        tracing::subscriber::set_global_default(profile.clone()).expect("install resume profiler");
        profile
    }

    pub fn write_trace(&self) {
        let mut points = self.0.points.lock().expect("resume profiler mutex");
        points.sort_unstable_by_key(|point| point.nanos);
        let mut output = BufWriter::new(io::stdout().lock());
        for point in &*points {
            let tag = if point.tag.is_empty() {
                "-"
            } else {
                &point.tag
            };
            writeln!(
                output,
                "trace ns={} run_id={} stage={} tag={tag}",
                point.nanos, point.run_id, point.stage,
            )
            .expect("write resume profile");
        }
        output.flush().expect("flush resume profile");
    }
}

impl Subscriber for ResumeProfile {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event() && metadata.target() == "wakefold::resume_profile"
    }

    fn event(&self, event: &Event<'_>) {
        let mut point = Point {
            nanos: self.0.origin.elapsed().as_nanos(),
            ..Point::default()
        };
        event.record(&mut point);
        self.0
            .points
            .lock()
            .expect("resume profiler mutex")
            .push(point);
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        unreachable!("the resume profiler only enables events");
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}
