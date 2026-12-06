//! The throwaway harness of Task 1 of the plan `docs/plans/2026-12-06-js-runtime-3a.md`: it measures the
//! two pool models of spec 7.8 (`docs/specs/2026-12-06-js-runtime-3-design.md`). The last task of plan 2
//! deletes it. The results are in `docs/plans/2026-12-06-js-runtime-3a-facts.md`.
//!
//! `cargo run --release -p ferrobase-js --example pool_model -- <subject> [--runs N] [--seconds N]`, where
//! the subject is 1 to 7, `all`, or `calibrate`. Each run of a configuration is its own process (`child`),
//! so its memory and its thread count are its own.
//!
//! What the harness does not model: real hooks and their rule checks, the sync server and its sockets,
//! subscriptions and the change feed, reader connections, and the real limits code of the pool.
mod model_a;
mod model_b;
mod pool;
mod report;
mod runtime;
mod writer;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use pool::{Class, Pool};
use report::Numbers;
use runtime::{CallRequest, Job, Outcome, Settings};
use writer::{Command, Counters, Op, WriteOutcome};

/// The S values of spec 7.8.
const SLOW_COUNTS: [usize; 4] = [0, 8, 64, 512];
/// The runtimes of each pool (spec 7.8).
const POOL: usize = 8;
/// The calls for each runtime of model (b).
const RUNTIME_CALLS: usize = 128;
/// The connections that send writes (spec 7.8, subject 1).
const CONNECTIONS: usize = 16;
/// The memory limit of a runtime (spec 13).
const MEMORY: usize = 128 * 1024 * 1024;

static NEXT_CALL: AtomicU64 = AtomicU64::new(1);

fn next_call() -> u64 {
    NEXT_CALL.fetch_add(1, Ordering::SeqCst)
}

/// A pool configuration.
#[derive(Clone, Copy)]
struct Variant {
    concurrent: bool,
    context_per_call: bool,
    runtimes: usize,
    places: usize,
    write_share: usize,
}

fn variant(name: &str, slow: usize) -> Variant {
    let a = Variant { concurrent: false, context_per_call: false, runtimes: POOL, places: 1, write_share: 0 };
    let b = Variant { concurrent: true, context_per_call: false, runtimes: POOL, places: RUNTIME_CALLS, write_share: 0 };
    match name {
        "a" => a,
        // A quarter of the runtimes, at least 1 (spec 7.8).
        "a_share" => Variant { write_share: (POOL / 4).max(1), ..a },
        // Model (a) with a runtime for each slow call (spec 7.8, subject 3).
        "a_big" => Variant { runtimes: POOL + slow, ..a },
        "b" => b,
        "b_ctx" => Variant { context_per_call: true, ..b },
        other => panic!("unknown variant {other}"),
    }
}

/// The writer, the counters and a pool of one variant.
struct Bench {
    _dir: Arc<tempfile::TempDir>,
    writer: mpsc::Sender<Command>,
    counters: Arc<Counters>,
    settings: Settings,
    pool: Arc<Pool>,
}

fn bench(variant: Variant, slow: Duration) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let counters = Arc::new(Counters::default());
    let writer = writer::start(dir.path(), counters.clone());
    let settings = Settings {
        concurrent: variant.concurrent,
        context_per_call: variant.context_per_call,
        memory: MEMORY,
        slow,
        counters: counters.clone(),
        writer: writer.clone(),
        probe: None,
        slow_waiting: Arc::default(),
        slow_changed: Arc::default(),
        gates: Arc::default(),
    };
    let pool = if variant.concurrent {
        model_b::start(variant.runtimes, variant.places, &settings)
    } else {
        model_a::start(variant.runtimes, variant.write_share, &settings)
    };
    Bench { _dir: Arc::new(dir), writer, counters, settings, pool: Arc::new(pool) }
}

impl Bench {
    /// Sends one call to the runtime of `lease` and waits for its outcome.
    async fn call(&self, mailbox: &runtime::Mailbox, kind: &'static str, limit: Duration) -> Outcome {
        let (done, outcome) = tokio::sync::oneshot::channel();
        let request = CallRequest { call: next_call(), kind, id: format!("x{}", next_call()), limit, gate: None, done };
        if mailbox.send(Job::Call(request)).is_err() {
            return Outcome::Recreated;
        }
        outcome.await.unwrap_or(Outcome::Recreated)
    }

    /// One client write of one row with `hook`, from the send to the result (`None`: `server_busy`).
    async fn write(&self, id: String, hook: &'static str) -> Option<WriteOutcome> {
        let lease = self.pool.acquire(Class::Write).await?;
        let (reply, outcome) = tokio::sync::oneshot::channel();
        let ops = vec![Op { call: next_call(), id }];
        self.writer.send(Command::Write { ops, session: Some((lease.mailbox.clone(), hook)), limit: writer::RECORD_LIMIT, reply }).unwrap();
        Some(outcome.await.unwrap())
    }

    /// Makes sure that each runtime has made its engine: one empty call on each.
    async fn settle(&self) {
        for runtime in &self.pool.runtimes {
            assert_eq!(self.call(&runtime.mailbox, "hook_empty", Duration::from_secs(10)).await, Outcome::Ok);
        }
    }

    /// Starts `count` loops of slow calls, and returns when `waiting` of them wait (an event, not a time).
    fn slow_loops(&self, count: usize, stop: &Arc<AtomicBool>) -> (Vec<tokio::task::JoinHandle<()>>, Arc<AtomicU64>) {
        let done = Arc::new(AtomicU64::new(0));
        let tasks = (0..count)
            .map(|_| {
                let (pool, stop, done) = (self.pool.clone(), stop.clone(), done.clone());
                let this = self.clone_handle();
                tokio::spawn(async move {
                    while !stop.load(Ordering::SeqCst) {
                        let Some(lease) = pool.acquire(Class::Other).await else { continue };
                        if this.call(&lease.mailbox, "slow", Duration::from_secs(3600)).await == Outcome::Ok {
                            done.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                })
            })
            .collect();
        (tasks, done)
    }

    async fn wait_slow(&self, waiting: usize) {
        loop {
            let changed = self.settings.slow_changed.notified();
            if self.settings.slow_waiting.load(Ordering::SeqCst) >= waiting {
                return;
            }
            changed.await;
        }
    }

    fn clone_handle(&self) -> Self {
        Self {
            _dir: self._dir.clone(),
            writer: self.writer.clone(),
            counters: self.counters.clone(),
            settings: self.settings.clone(),
            pool: self.pool.clone(),
        }
    }

    /// The slow calls that can wait at one time without `server_busy` for a write.
    fn slow_capacity(&self, variant: Variant, slow: usize) -> usize {
        if variant.concurrent { slow } else { slow.min(variant.runtimes - variant.write_share) }
    }
}

/// The resident memory of this process in MiB, and its thread count (`ps`; macOS).
fn process_numbers() -> (f64, f64) {
    let pid = std::process::id().to_string();
    let rss = std::process::Command::new("ps").args(["-o", "rss=", "-p", &pid]).output().unwrap();
    let kib: f64 = String::from_utf8_lossy(&rss.stdout).trim().parse().unwrap();
    let threads = std::process::Command::new("ps").args(["-M", "-p", &pid]).output().unwrap();
    let lines = String::from_utf8_lossy(&threads.stdout).lines().count().saturating_sub(1);
    (kib / 1024.0, f64::from(u32::try_from(lines).unwrap()))
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn count(value: usize) -> f64 {
    f64::from(u32::try_from(value).unwrap())
}

fn percentile(sorted: &[Duration], share: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let last = count(sorted.len() - 1);
    // An index into the sorted times: the rounding is the percentile's definition, and the value is in range.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a rounded index in 0..len")]
    let index = (last * share).round() as usize;
    sorted[index]
}

/// Subjects 1 and 2: 16 connections send writes with `hook` for `seconds`, while `slow` slow calls wait.
async fn load(name: &str, slow: usize, seconds: u64, hook: &'static str) -> Numbers {
    let variant = variant(name, slow);
    let bench = bench(variant, Duration::from_secs(10));
    bench.settle().await;
    let stop = Arc::new(AtomicBool::new(false));
    let (slow_tasks, slow_done) = bench.slow_loops(slow, &stop);
    bench.wait_slow(bench.slow_capacity(variant, slow)).await;
    let started = Instant::now();
    let end = started + Duration::from_secs(seconds);
    let times = Arc::new(Mutex::new(Vec::new()));
    let busy = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let connections: Vec<_> = (0..CONNECTIONS)
        .map(|connection| {
            let this = bench.clone_handle();
            let (times, busy, failed) = (times.clone(), busy.clone(), failed.clone());
            tokio::spawn(async move {
                let mut n = 0;
                while Instant::now() < end {
                    n += 1;
                    let sent = Instant::now();
                    match this.write(format!("c{connection}-{n}"), hook).await {
                        None => busy.fetch_add(1, Ordering::SeqCst),
                        Some(WriteOutcome::Committed) => {
                            times.lock().unwrap().push(sent.elapsed());
                            0
                        }
                        Some(other) => {
                            if failed.fetch_add(1, Ordering::SeqCst) == 0 {
                                eprintln!("the first failed write: {other:?}");
                            }
                            0
                        }
                    };
                }
            })
        })
        .collect();
    for connection in connections {
        connection.await.unwrap();
    }
    let elapsed = started.elapsed();
    let (rss, threads) = process_numbers();
    stop.store(true, Ordering::SeqCst);
    for task in slow_tasks {
        task.abort();
    }
    let mut times = times.lock().unwrap().clone();
    times.sort_unstable();
    Numbers::from([
        ("writes/s".to_string(), count(times.len()) / elapsed.as_secs_f64()),
        ("p50 ms".to_string(), ms(percentile(&times, 0.5))),
        ("p99 ms".to_string(), ms(percentile(&times, 0.99))),
        ("server_busy".to_string(), count(usize::try_from(busy.load(Ordering::SeqCst)).unwrap())),
        ("other failures".to_string(), count(usize::try_from(failed.load(Ordering::SeqCst)).unwrap())),
        ("slow calls done".to_string(), count(usize::try_from(slow_done.load(Ordering::SeqCst)).unwrap())),
        ("RSS MiB".to_string(), rss),
        ("threads".to_string(), threads),
    ])
}

/// The JS memory of all runtimes (QuickJS `malloc_size`), in MiB. Model (a) answers after its call.
async fn js_memory(bench: &Bench) -> f64 {
    let mut total = 0;
    for runtime in &bench.pool.runtimes {
        let (answer, size) = tokio::sync::oneshot::channel();
        if runtime.mailbox.send(Job::Measure(answer)).is_ok() {
            total += size.await.unwrap_or(0);
        }
    }
    count(total) / 1_048_576.0
}

/// Subject 3: the memory at rest, and with `slow` slow calls that wait.
async fn memory(name: &str, slow: usize) -> Numbers {
    let variant = variant(name, slow);
    let bench = bench(variant, Duration::from_secs(3600));
    bench.settle().await;
    let (rest_rss, rest_threads) = process_numbers();
    let rest_js = js_memory(&bench).await;
    let stop = Arc::new(AtomicBool::new(false));
    let (_tasks, _) = bench.slow_loops(slow, &stop);
    let waiting = bench.slow_capacity(variant, slow);
    bench.wait_slow(waiting).await;
    let (rss, threads) = process_numbers();
    let mut numbers = Numbers::from([
        ("rest RSS MiB".to_string(), rest_rss),
        ("rest threads".to_string(), rest_threads),
        ("rest JS MiB".to_string(), rest_js),
        ("slow calls that wait".to_string(), count(waiting)),
        ("RSS MiB".to_string(), rss),
        ("threads".to_string(), threads),
    ]);
    if slow > 0 {
        numbers.insert("RSS KiB per waiting call".to_string(), (rss - rest_rss) * 1024.0 / count(waiting.max(1)));
    }
    if variant.concurrent && slow > 0 {
        let js = js_memory(&bench).await;
        numbers.insert("JS MiB".to_string(), js);
        numbers.insert("JS KiB per waiting call".to_string(), (js - rest_js) * 1024.0 / count(slow));
    }
    numbers
}

/// What a background call reported, with the time of its result.
struct Report {
    kind: &'static str,
    ok: bool,
    detail: String,
    at: Instant,
}

/// Subject 4: one cut with 64 other calls in flight (16 write connections, 32 slow calls of 2 s, 16 jobs).
async fn cut(name: &str, kind: &'static str) -> Numbers {
    // Model (a) gets a runtime for each of the 64 other calls and one for the cut, so that the 64 are in flight.
    let variant = variant(name, 65);
    let bench = bench(variant, Duration::from_secs(2));
    bench.settle().await;
    let stop = Arc::new(AtomicBool::new(false));
    let (reports, mut reported) = tokio::sync::mpsc::unbounded_channel::<Report>();
    let mut tasks = Vec::new();
    for connection in 0..CONNECTIONS {
        let (this, stop, reports) = (bench.clone_handle(), stop.clone(), reports.clone());
        tasks.push(tokio::spawn(async move {
            let mut n = 0;
            while !stop.load(Ordering::SeqCst) {
                n += 1;
                let outcome = this.write(format!("c{connection}-{n}"), "hook_get").await;
                let ok = outcome == Some(WriteOutcome::Committed);
                let _ = reports.send(Report { kind: "write", ok, detail: format!("{outcome:?}"), at: Instant::now() });
            }
        }));
    }
    for (calls, kind_of, call_kind) in [(32, "slow", "slow"), (16, "job", "job")] {
        for _ in 0..calls {
            let (this, stop, reports) = (bench.clone_handle(), stop.clone(), reports.clone());
            tasks.push(tokio::spawn(async move {
                while !stop.load(Ordering::SeqCst) {
                    let Some(lease) = this.pool.acquire(Class::Other).await else { continue };
                    let outcome = this.call(&lease.mailbox, call_kind, Duration::from_secs(10)).await;
                    drop(lease);
                    let _ = reports.send(Report {
                        kind: kind_of,
                        ok: outcome == Outcome::Ok,
                        detail: format!("{outcome:?}"),
                        at: Instant::now(),
                    });
                }
            }));
        }
    }
    // Warm-up: 200 committed writes; a failure before the cut is counted on its own.
    let (mut committed, mut failed_before) = (0, 0);
    while committed < 200 {
        let report = reported.recv().await.unwrap();
        committed += usize::from(report.kind == "write" && report.ok);
        failed_before += usize::from(!report.ok);
    }
    let rollbacks_before = bench.counters.rollbacks.load(Ordering::SeqCst);
    let cut_started = Instant::now();
    let lease = bench.pool.acquire(Class::Write).await.unwrap();
    let cut_outcome = bench.call(&lease.mailbox, kind, Duration::from_secs(2)).await;
    drop(lease);
    let cut_ended = Instant::now();
    // The other calls that failed from the start of the cut, until 20 writes in a row commit after its end.
    let mut failed = std::collections::BTreeMap::<String, usize>::new();
    let mut in_a_row = 0;
    let recovered = loop {
        let report = reported.recv().await.unwrap();
        if report.at < cut_started {
            continue;
        }
        if !report.ok {
            *failed.entry(format!("{} {}", report.kind, report.detail)).or_default() += 1;
        }
        if report.kind == "write" {
            in_a_row = if report.ok && report.at >= cut_ended { in_a_row + 1 } else { 0 };
            if in_a_row == 20 {
                break report.at;
            }
        }
    };
    stop.store(true, Ordering::SeqCst);
    let recreations: usize = bench.pool.runtimes.iter().map(|r| r.recreations.load(Ordering::SeqCst)).sum();
    eprintln!("{name} {kind}: the cut {cut_outcome:?}; other calls that failed: {failed:?}");
    let failed_of = |kind: &str| count(failed.iter().filter(|(k, _)| k.starts_with(kind)).map(|(_, n)| *n).sum());
    Numbers::from([
        ("cut ms".to_string(), ms(cut_ended - cut_started)),
        ("failed writes".to_string(), failed_of("write")),
        ("failed slow calls".to_string(), failed_of("slow")),
        ("failed jobs".to_string(), failed_of("job")),
        ("rollbacks".to_string(), count(bench.counters.rollbacks.load(Ordering::SeqCst) - rollbacks_before)),
        ("recreations".to_string(), count(recreations)),
        ("ms to 20 writes in a row".to_string(), ms(recovered - cut_ended)),
        ("failures before the cut".to_string(), count(failed_before)),
    ])
}

/// Subject 6 (risk 4): the cost of a hook call across the threads.
async fn batch(name: &str) -> Numbers {
    let variant = variant(name, 0);
    let bench = bench(variant, Duration::from_secs(10));
    bench.settle().await;
    let mut n = 0;
    let mut ids = || {
        n += 1;
        format!("r{n}")
    };
    let mut batch_of = async |hook: Option<&'static str>, size: usize| {
        let lease = bench.pool.acquire(Class::Write).await.unwrap();
        let ops: Vec<Op> = (0..size).map(|_| Op { call: next_call(), id: ids() }).collect();
        let (reply, outcome) = tokio::sync::oneshot::channel();
        let session = hook.map(|hook| (lease.mailbox.clone(), hook));
        let started = Instant::now();
        bench.writer.send(Command::Write { ops, session, limit: writer::RECORD_LIMIT, reply }).unwrap();
        assert_eq!(outcome.await.unwrap(), WriteOutcome::Committed);
        started.elapsed()
    };
    let median = |mut times: Vec<Duration>| {
        times.sort_unstable();
        times[times.len() / 2]
    };
    batch_of(Some("hook_empty"), 500).await;
    let mut numbers = Numbers::new();
    for (label, hook, size, repeat) in [
        ("500 inserts, no hook, ms", None, 500, 11),
        ("500 inserts, empty hook, ms", Some("hook_empty"), 500, 11),
        ("1 insert, no hook, µs", None, 1, 201),
        ("1 insert, empty hook, µs", Some("hook_empty"), 1, 201),
        ("1 insert, hook with db.get, µs", Some("hook_get"), 1, 201),
    ] {
        let mut times = Vec::new();
        for _ in 0..repeat {
            times.push(batch_of(hook, size).await);
        }
        let time = median(times);
        numbers.insert(label.to_string(), if size == 1 { time.as_secs_f64() * 1e6 } else { ms(time) });
    }
    let per_hook = (numbers["500 inserts, empty hook, ms"] - numbers["500 inserts, no hook, ms"]) * 1000.0 / 500.0;
    numbers.insert("µs for each hook call in the batch".to_string(), per_hook);
    numbers.insert("% of the 5 s limit for 500 rows".to_string(), numbers["500 inserts, empty hook, ms"] / 50.0);
    numbers
}

/// Risk 5: the cost of the authorizer and the progress handler on the writer when no raw statement runs.
fn sqlite_cost() -> Numbers {
    let dir = tempfile::tempdir().unwrap();
    let mut numbers = Numbers::new();
    for (label, progress, authorizer) in [
        ("preupdate hook only, ms", false, false),
        ("with the progress handler, ms", true, false),
        ("with the progress handler and the authorizer, ms", true, true),
    ] {
        let mut times = Vec::new();
        for run in 0..7 {
            let conn = rusqlite::Connection::open(dir.path().join(format!("{label}-{run}.db"))).unwrap();
            conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE notes (id TEXT PRIMARY KEY, title TEXT NOT NULL);").unwrap();
            let changes = Arc::new(AtomicU64::new(0));
            let seen = changes.clone();
            conn.preupdate_hook(Some(move |_: rusqlite::hooks::Action, _: &str, _: &str, _: &rusqlite::hooks::PreUpdateCase| {
                seen.fetch_add(1, Ordering::Relaxed);
            }));
            if progress {
                let stop = Arc::new(AtomicBool::new(false));
                conn.progress_handler(1000, Some(move || stop.load(Ordering::Relaxed)));
            }
            if authorizer {
                conn.authorizer(Some(|_: rusqlite::hooks::AuthContext<'_>| rusqlite::hooks::Authorization::Allow));
            }
            let started = Instant::now();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            for i in 0..10_000 {
                // A new statement text each time would be prepared each time: the authorizer runs at prepare.
                conn.execute("INSERT INTO notes (id, title) VALUES (?1, 'title')", [format!("n{i}")]).unwrap();
            }
            conn.execute_batch("COMMIT").unwrap();
            times.push(started.elapsed());
            assert_eq!(changes.load(Ordering::SeqCst), 10_000);
        }
        times.sort_unstable();
        numbers.insert(label.to_string(), ms(times[times.len() / 2]));
    }
    numbers
}

/// Runs one configuration in a child process and reads its numbers.
fn child(arguments: &[String]) -> Numbers {
    let output = std::process::Command::new(std::env::current_exe().unwrap()).arg("child").args(arguments).output().unwrap();
    assert!(output.status.success(), "{arguments:?}: {}", String::from_utf8_lossy(&output.stderr));
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    let line = String::from_utf8_lossy(&output.stdout).lines().find_map(|l| l.strip_prefix("RESULT ").map(str::to_string)).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn runs(arguments: &[String], runs: usize) -> Vec<Numbers> {
    (0..runs)
        .map(|run| {
            eprintln!("run {} of {runs}: {}", run + 1, arguments.join(" "));
            child(arguments)
        })
        .collect()
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(ToString::to_string).collect()
}

fn subject(number: &str, run_count: usize, seconds: u64) {
    let seconds_text = seconds.to_string();
    match number {
        "1" => {
            let mut rows = Vec::new();
            for slow in SLOW_COUNTS {
                for name in ["a", "a_share", "b", "b_ctx"] {
                    let s = slow.to_string();
                    rows.push((format!("{name}, S = {slow}"), runs(&strings(&["load", name, &s, &seconds_text, "hook_get"]), run_count)));
                }
                if slow > 0 {
                    let s = slow.to_string();
                    rows.push((
                        format!("a_big ({} runtimes), S = {slow}", POOL + slow),
                        runs(&strings(&["load", "a_big", &s, &seconds_text, "hook_get"]), run_count),
                    ));
                }
            }
            report::table(
                "Subject 1: a `before` hook with one `db.get`, while S slow calls wait",
                &["writes/s", "p50 ms", "p99 ms", "server_busy", "other failures", "slow calls done", "RSS MiB", "threads"],
                &rows,
            );
        }
        "2" => {
            let rows: Vec<_> = ["a", "b", "b_ctx"]
                .iter()
                .map(|name| ((*name).to_string(), runs(&strings(&["load", name, "0", &seconds_text, "hook_compute"]), run_count)))
                .collect();
            report::table(
                "Subject 2: a hook that only computes (about 1 ms), S = 0",
                &["writes/s", "p50 ms", "p99 ms", "server_busy", "RSS MiB"],
                &rows,
            );
        }
        "3" => {
            let mut rows = Vec::new();
            for slow in SLOW_COUNTS {
                for name in ["a", "a_big", "b", "b_ctx"] {
                    if name == "a_big" && slow == 0 {
                        continue;
                    }
                    let label = if name == "a_big" {
                        format!("a_big ({} runtimes), S = {slow}", POOL + slow)
                    } else {
                        format!("{name}, S = {slow}")
                    };
                    rows.push((label, runs(&strings(&["memory", name, &slow.to_string()]), run_count)));
                }
            }
            report::table(
                "Subject 3: memory at rest and with S slow calls that wait",
                &[
                    "rest RSS MiB",
                    "rest threads",
                    "rest JS MiB",
                    "slow calls that wait",
                    "RSS MiB",
                    "threads",
                    "RSS KiB per waiting call",
                    "JS MiB",
                    "JS KiB per waiting call",
                ],
                &rows,
            );
        }
        "4" => {
            let mut rows = Vec::new();
            for kind in ["cut_loop", "cut_wait", "cut_oom", "cut_never"] {
                for name in ["a_big", "b", "b_ctx"] {
                    rows.push((format!("{name}, {kind}"), runs(&strings(&["cut", name, kind]), run_count)));
                }
            }
            report::table(
                "Subject 4: what a cut call takes down (64 other calls in flight)",
                &[
                    "cut ms",
                    "failed writes",
                    "failed slow calls",
                    "failed jobs",
                    "rollbacks",
                    "recreations",
                    "ms to 20 writes in a row",
                    "failures before the cut",
                ],
                &rows,
            );
        }
        "5" => println!("\nSubject 5 is the tests: `cargo test -p ferrobase-js --example pool_model`."),
        "6" => {
            let rows: Vec<_> =
                ["a", "b", "b_ctx"].iter().map(|name| ((*name).to_string(), runs(&strings(&["batch", name]), run_count))).collect();
            report::table(
                "Subject 6: the cost of one hook call (risk 4)",
                &[
                    "500 inserts, no hook, ms",
                    "500 inserts, empty hook, ms",
                    "µs for each hook call in the batch",
                    "% of the 5 s limit for 500 rows",
                    "1 insert, no hook, µs",
                    "1 insert, empty hook, µs",
                    "1 insert, hook with db.get, µs",
                ],
                &rows,
            );
        }
        "7" => {
            let rows = vec![("10,000 inserts in one transaction".to_string(), runs(&strings(&["sqlite"]), run_count))];
            report::table(
                "Risk 5: the authorizer and the progress handler, with no raw statement",
                &["preupdate hook only, ms", "with the progress handler, ms", "with the progress handler and the authorizer, ms"],
                &rows,
            );
        }
        other => panic!("unknown subject {other}"),
    }
}

fn run_child(arguments: &[String]) -> Numbers {
    let tokio = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    let argument = |i: usize| arguments[i].as_str();
    let numbers = tokio.block_on(async {
        match argument(0) {
            "load" => {
                let hook = if argument(4) == "hook_compute" { "hook_compute" } else { "hook_get" };
                load(argument(1), argument(2).parse().unwrap(), argument(3).parse().unwrap(), hook).await
            }
            "memory" => memory(argument(1), argument(2).parse().unwrap()).await,
            "cut" => {
                let kind = match argument(2) {
                    "cut_loop" => "cut_loop",
                    "cut_wait" => "cut_wait",
                    "cut_oom" => "cut_oom",
                    _ => "cut_never",
                };
                cut(argument(1), kind).await
            }
            "batch" => batch(argument(1)).await,
            "sqlite" => sqlite_cost(),
            other => panic!("unknown child {other}"),
        }
    });
    // Runtime threads with a call that waits do not stop at once; the process ends here instead.
    std::mem::forget(tokio);
    numbers
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.first().map(String::as_str) == Some("child") {
        let numbers = run_child(&arguments[1..]);
        println!("RESULT {}", serde_json::to_string(&numbers).unwrap());
        std::process::exit(0);
    }
    let option = |name: &str, default: u64| {
        arguments.iter().position(|a| a == name).and_then(|i| arguments.get(i + 1)).map_or(default, |v| v.parse().unwrap())
    };
    let (run_count, seconds) = (usize::try_from(option("--runs", 5)).unwrap(), option("--seconds", 30));
    let what = arguments.first().map_or("all", String::as_str);
    if what == "calibrate" {
        println!("hook_compute: {} loops for about 1 ms", runtime::calibrate());
        return;
    }
    let (load, cores) = (
        String::from_utf8_lossy(&std::process::Command::new("uptime").output().unwrap().stdout).trim().to_string(),
        std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
    );
    println!(
        "# Pool model measurement\n\nRelease profile: {}. Cores: {cores}. Runs: {run_count}. Load at start: {load}.",
        !cfg!(debug_assertions)
    );
    println!("hook_compute loop count: {}", runtime::COMPUTE_COUNT);
    let subjects: Vec<&str> = if what == "all" { vec!["1", "2", "3", "4", "5", "6", "7"] } else { vec![what] };
    for number in subjects {
        subject(number, run_count, seconds);
    }
    let load = String::from_utf8_lossy(&std::process::Command::new("uptime").output().unwrap().stdout).trim().to_string();
    println!("\nLoad at end: {load}.");
}
