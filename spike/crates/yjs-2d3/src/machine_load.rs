//! The load of the machine during a timed run (prep rule R5: a run with another build on the machine is not valid).
//!
//! A sampler thread reads, each second, the 1-minute load average and the count of other build processes (`cargo`,
//! `rustc`, `clippy-driver`, `rustdoc`, not this process and not its parents, so a `cargo run` that started it does
//! not count). A run is valid only when no sample saw another build process and no sample had a load average over
//! half the cores. The load average also counts the threads of the run itself.
//!
//! `YJS_2D3_REQUIRE_IDLE=1`: a timed part first checks that no other build process runs; if one runs, it prints `busy`
//! and stops with no part file (exit 1, the same code as an error: the printed `busy` line tells them apart).
use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const BUILD_PROCESSES: [&str; 4] = ["cargo", "rustc", "clippy-driver", "rustdoc"];

/// One sample: the 1-minute load average and the other build processes (by name), its time, and the stall totals of
/// Linux pressure stall information.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub load1: Option<f64>,
    pub builds: BTreeMap<String, u32>,
    pub at: Option<Instant>,
    pub pressure: Option<Pressure>,
}

/// The `total=` values (microseconds of stall since boot) of `/proc/pressure/cpu`, `io` and `memory` (Linux 4.20+ with
/// PSI on). A file that is missing gives 0.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pressure {
    pub cpu_some: u64,
    pub io_some: u64,
    pub io_full: u64,
    pub memory_some: u64,
}

/// `some` and `full` totals of one pressure file.
fn pressure_totals(resource: &str) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/pressure/{resource}")).ok()?;
    let total = |kind: &str| {
        text.lines()
            .find(|l| l.starts_with(kind))
            .and_then(|l| l.split_whitespace().find_map(|f| f.strip_prefix("total=")))
            .and_then(|v| v.parse().ok())
    };
    Some((total("some").unwrap_or(0), total("full").unwrap_or(0)))
}

fn pressure() -> Option<Pressure> {
    let (cpu_some, _) = pressure_totals("cpu")?;
    let (io_some, io_full) = pressure_totals("io").unwrap_or_default();
    let (memory_some, _) = pressure_totals("memory").unwrap_or_default();
    Some(Pressure { cpu_some, io_some, io_full, memory_some })
}

impl Sample {
    fn other_builds(&self) -> u32 {
        self.builds.values().sum()
    }
}

/// The cores of the machine.
pub fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}

fn load1() -> Option<f64> {
    if cfg!(target_os = "macos") {
        // `{ 1.23 1.45 1.67 }`
        let out = Command::new("sysctl").args(["-n", "vm.loadavg"]).output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        text.split_whitespace().find_map(|w| w.parse().ok())
    } else {
        let text = std::fs::read_to_string("/proc/loadavg").ok()?;
        text.split_whitespace().next()?.parse().ok()
    }
}

/// The build processes on the machine that are not this process or one of its parents.
fn other_builds() -> Option<BTreeMap<String, u32>> {
    let out = Command::new("ps").args(["-A", "-o", "pid=,ppid=,comm="]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let mut parent = BTreeMap::new();
    let mut names = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(ppid)) =
            (fields.next().and_then(|p| p.parse::<u32>().ok()), fields.next().and_then(|p| p.parse::<u32>().ok()))
        else {
            continue;
        };
        let comm = fields.collect::<Vec<_>>().join(" ");
        let name = comm.rsplit('/').next().unwrap_or_default().to_string();
        parent.insert(pid, ppid);
        names.push((pid, name));
    }
    let mut mine = vec![std::process::id()];
    while let Some(&next) = mine.last().and_then(|pid| parent.get(pid)) {
        if next == 0 || mine.contains(&next) {
            break;
        }
        mine.push(next);
    }
    let mut builds = BTreeMap::new();
    for (pid, name) in names {
        if !mine.contains(&pid) && BUILD_PROCESSES.contains(&name.as_str()) {
            *builds.entry(name).or_insert(0) += 1;
        }
    }
    Some(builds)
}

pub fn sample() -> Sample {
    let at = Some(Instant::now());
    let pressure = pressure();
    let builds = other_builds().unwrap_or_else(|| BTreeMap::from([("(ps failed)".to_string(), 1)]));
    Sample { load1: load1(), builds, at, pressure }
}

/// With `YJS_2D3_REQUIRE_IDLE=1`: refuses to start a timed part while another build runs.
pub fn require_idle(part: &str) -> Result<(), String> {
    if std::env::var("YJS_2D3_REQUIRE_IDLE").as_deref() != Ok("1") {
        return Ok(());
    }
    let now = sample();
    if now.other_builds() == 0 {
        return Ok(());
    }
    println!("busy: {part} did not start: other build processes run: {:?} (load average {:?})", now.builds, now.load1);
    Err("busy".into())
}

/// [`require_idle`], and also a 1-minute load average of at most `max_load` at the start (a plan rule of a part, for
/// example Task 4g: at most 12.0). An unknown load average does not start the part.
pub fn require_idle_below(part: &str, max_load: f64) -> Result<(), String> {
    if std::env::var("YJS_2D3_REQUIRE_IDLE").as_deref() != Ok("1") {
        return Ok(());
    }
    require_idle(part)?;
    let load = load1();
    if load.is_some_and(|l| l <= max_load) {
        return Ok(());
    }
    println!("busy: {part} did not start: load average {load:?} is over {max_load:.1} (or unknown)");
    Err("busy".into())
}

/// The start gate of a timed run, with or without `YJS_2D3_REQUIRE_IDLE` (Task 4h, review of Task 4g): no other build
/// process and a 1-minute load average of at most `max_load`. An unknown load average does not start the run.
pub fn require_start(part: &str, max_load: f64) -> Result<(), String> {
    let now = sample();
    if now.other_builds() > 0 {
        println!("busy: {part} did not start: other build processes run: {:?} (load average {:?})", now.builds, now.load1);
        return Err("busy".into());
    }
    if now.load1.is_some_and(|l| l <= max_load) {
        return Ok(());
    }
    println!("busy: {part} did not start: load average {:?} is over {max_load:.1} (or unknown)", now.load1);
    Err("busy".into())
}

/// The record of one timed run.
#[derive(Clone, Debug, Default)]
pub struct Record {
    pub samples: Vec<Sample>,
    pub cores: usize,
}

impl Record {
    fn limit(&self) -> f64 {
        self.cores as f64 / 2.0
    }

    /// Why the run is not valid under R5, or `None` when it is valid.
    pub fn not_valid(&self) -> Option<String> {
        if self.samples.is_empty() {
            return Some("no load samples".into());
        }
        let busy = self.samples.iter().filter(|s| s.other_builds() > 0).count();
        let high = self.samples.iter().filter(|s| s.load1.is_none_or(|l| l > self.limit())).count();
        let mut why = Vec::new();
        if busy > 0 {
            why.push(format!("other build processes in {busy} of {} samples", self.samples.len()));
        }
        if high > 0 {
            why.push(format!("load average over {:.1} (or unknown) in {high} of {} samples", self.limit(), self.samples.len()));
        }
        (!why.is_empty()).then(|| why.join("; "))
    }

    /// One line for the part.
    pub fn line(&self) -> String {
        let max_load = self.samples.iter().filter_map(|s| s.load1).fold(0.0_f64, f64::max);
        let max_builds = self.samples.iter().map(Sample::other_builds).max().unwrap_or(0);
        let mut names: BTreeMap<String, u32> = BTreeMap::new();
        for sample in &self.samples {
            for (name, count) in &sample.builds {
                let entry = names.entry(name.clone()).or_insert(0);
                *entry = (*entry).max(*count);
            }
        }
        let loads: Vec<String> = self.samples.iter().map(|s| s.load1.map_or("?".into(), |l| format!("{l:.1}"))).collect();
        let validity = match self.not_valid() {
            None => "valid".to_string(),
            Some(why) => format!("NOT VALID (R5: {why})"),
        };
        format!(
            "Machine load ({} samples, 1 a second): load average max {max_load:.1} (limit {:.1} = {} cores / 2); other build processes max {max_builds} {names:?}; {validity}. Load average each second: {}",
            self.samples.len(),
            self.limit(),
            self.cores,
            loads.join(" ")
        )
    }
}

/// Samples the machine each second until [`Sampler::stop`].
pub struct Sampler {
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Vec<Sample>>,
}

impl Sampler {
    pub fn start() -> Result<Sampler, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = ferrobase_spawn::thread("load-sampler")
            .spawn(move || {
                let mut samples = Vec::new();
                while !flag.load(Ordering::Acquire) {
                    samples.push(sample());
                    // Sleep in short steps so that the stop is fast.
                    for _ in 0..10 {
                        if flag.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                samples
            })
            .map_err(|e| format!("start the load sampler: {}", e.kind()))?;
        Ok(Sampler { stop, handle })
    }

    pub fn stop(self) -> Result<Record, String> {
        self.stop.store(true, Ordering::Release);
        let samples = self.handle.join().map_err(|_| "the load sampler panicked".to_string())?;
        Ok(Record { samples, cores: cores() })
    }
}

/// The verdict text of a timed row: `verdict` only when every run was valid; else "not valid" with the measured
/// `numbers` as information and no pass, fail or ratio.
pub fn gate(records: &[&Record], verdict: &str, numbers: &str) -> String {
    let bad: Vec<String> = records.iter().filter_map(|r| r.not_valid()).collect();
    match bad.first() {
        None => verdict.to_string(),
        Some(first) => {
            format!("not valid (R5: {} of {} runs; the first: {first}); numbers, information only: {numbers}", bad.len(), records.len())
        }
    }
}
