//! The throwaway harness of Task 1 of the plan `docs/plans/2026-12-06-js-runtime-3a.md`: it measures the
//! two pool models of spec 7.8 (`docs/specs/2026-12-06-js-runtime-3-design.md`). The last task of plan 2
//! deletes it. The results are in `docs/plans/2026-12-06-js-runtime-3a-facts.md`.
//!
//! `cargo run --release -p ferrobase-js --example pool_model -- <subject> [--runs N] [--seconds N]`, where
//! the subject is 1 to 7, `all`, `calibrate`, or `hybrid` (the hybrid and `a_fair` against the baselines of
//! subjects 1, 3 and 4; also `h1`, `h3`, `h4` for one of them). Each run of a configuration is its own process
//! (`child`), so its memory and its thread count are its own.
//!
//! What the harness does not model: real hooks and their rule checks, the sync server and its sockets,
//! subscriptions and the change feed, reader connections, and the real limits code of the pool.
mod hybrid;
mod model_a;
mod model_b;
mod pool;
mod report;
mod runtime;
mod writer;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use hybrid::Pools;
use pool::Class;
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
/// The four cuts of subject 4.
const CUTS: [&str; 4] = ["cut_loop", "cut_wait", "cut_oom", "cut_never"];
/// The columns of subjects 1, 3 and 4.
const LOAD_COLUMNS: &[&str] = &[
    "writes/s",
    "p50 ms",
    "p99 ms",
    "server_busy",
    "other failures",
    "slow calls done",
    "slow calls ended in 25 s",
    "RSS MiB",
    "threads",
    "load",
    "other cores",
    "busy runs thrown away",
];
const MEMORY_COLUMNS: &[&str] = &[
    "load",
    "other cores",
    "busy runs thrown away",
    "rest RSS MiB",
    "rest threads",
    "rest JS MiB",
    "slow calls that wait",
    "RSS MiB",
    "threads",
    "RSS KiB per waiting call",
    "JS MiB",
    "JS KiB per waiting call",
];
const CUT_COLUMNS: &[&str] = &[
    "cut ms",
    "longest slow call ms",
    "longest job ms",
    "failed writes",
    "failed slow calls",
    "failed jobs",
    "rollbacks",
    "recreations",
    "ms to 20 writes in a row",
    "failures before the cut",
    "load",
    "other cores",
    "busy runs thrown away",
];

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
    /// `a_fair`: the runtimes that serve a waiting call that is not a write session first.
    others_first: usize,
    /// The hybrid: the shared runtimes of model (b); `runtimes` are then the write runtimes of model (a).
    shared: usize,
}

fn variant(name: &str, slow: usize) -> Variant {
    let a = Variant { concurrent: false, context_per_call: false, runtimes: POOL, places: 1, write_share: 0, others_first: 0, shared: 0 };
    let b = Variant { concurrent: true, places: RUNTIME_CALLS, ..a };
    let quarter = (POOL / 4).max(1);
    match name {
        "a" => a,
        // A quarter of the runtimes, at least 1 (spec 7.8).
        "a_share" => Variant { write_share: quarter, ..a },
        // The share for write sessions, and a quarter that serves the other calls first: a queue that does not starve.
        "a_fair" => Variant { write_share: quarter, others_first: quarter, ..a },
        // Model (a) with a runtime for each slow call (spec 7.8, subject 3).
        "a_big" => Variant { runtimes: POOL + slow, ..a },
        "b" => b,
        "b_ctx" => Variant { context_per_call: true, ..b },
        // The hybrid `h<W>+<N>`: W write runtimes and N shared runtimes (handles only); `hctx<W>+<N>`: a context for
        // each call on the shared runtimes.
        other => {
            let (context_per_call, sizes) = match other.strip_prefix("hctx") {
                Some(sizes) => (true, sizes),
                None => (false, other.strip_prefix('h').unwrap_or_else(|| panic!("unknown variant {other}"))),
            };
            let (writes, shared) = sizes.split_once('+').unwrap_or_else(|| panic!("unknown variant {other}"));
            Variant { context_per_call, runtimes: writes.parse().unwrap(), shared: shared.parse().unwrap(), ..a }
        }
    }
}

/// The writer, the counters and a pool of one variant.
struct Bench {
    _dir: Arc<tempfile::TempDir>,
    writer: mpsc::Sender<Command>,
    counters: Arc<Counters>,
    settings: Settings,
    pools: Arc<Pools>,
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
    let pools = if variant.shared > 0 {
        hybrid::start(variant.runtimes, variant.shared, &settings)
    } else if variant.concurrent {
        Pools::one(model_b::start(variant.runtimes, variant.places, &settings))
    } else {
        Pools::one(model_a::start_fair(variant.runtimes, variant.write_share, variant.others_first, &settings))
    };
    Bench { _dir: Arc::new(dir), writer, counters, settings, pools: Arc::new(pools) }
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
        let lease = self.pools.of(Class::Write).acquire(Class::Write).await?;
        let (reply, outcome) = tokio::sync::oneshot::channel();
        let ops = vec![Op { call: next_call(), id }];
        self.writer.send(Command::Write { ops, session: Some((lease.mailbox.clone(), hook)), limit: writer::RECORD_LIMIT, reply }).unwrap();
        Some(outcome.await.unwrap())
    }

    /// Makes sure that each runtime has made its engine: one empty call on each.
    async fn settle(&self) {
        for runtime in self.pools.runtimes() {
            assert_eq!(self.call(&runtime.mailbox, "hook_empty", Duration::from_secs(10)).await, Outcome::Ok);
        }
    }

    /// Starts `count` loops of slow calls, and returns when `waiting` of them wait (an event, not a time).
    fn slow_loops(&self, count: usize, stop: &Arc<AtomicBool>) -> (Vec<tokio::task::JoinHandle<()>>, Arc<AtomicU64>) {
        let done = Arc::new(AtomicU64::new(0));
        let tasks = (0..count)
            .map(|_| {
                let (pool, stop, done) = (self.pools.of(Class::Other).clone(), stop.clone(), done.clone());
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
            pools: self.pools.clone(),
        }
    }

    /// The slow calls that can wait at one time without `server_busy` for a write.
    fn slow_capacity(&self, variant: Variant, slow: usize) -> usize {
        if variant.shared > 0 {
            assert!(slow <= hybrid::SHARED_CALLS);
            slow
        } else if variant.concurrent {
            slow
        } else {
            slow.min(variant.runtimes - variant.write_share)
        }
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

/// The window of the count of slow calls that ended: 25 s, not a multiple of the 10 s of a slow call, so that no round
/// of slow calls ends near its edge.
const SLOW_WINDOW: Duration = Duration::from_secs(25);

/// Subjects 1 and 2: 16 connections send writes with `hook` for `seconds`, while `slow` slow calls wait. A slow call
/// waits `slow_length`.
async fn load(name: &str, slow: usize, seconds: u64, hook: &'static str, slow_length: Duration) -> Numbers {
    let variant = variant(name, slow);
    let bench = bench(variant, slow_length);
    bench.settle().await;
    let stop = Arc::new(AtomicBool::new(false));
    let (slow_tasks, slow_done) = bench.slow_loops(slow, &stop);
    // Short calls are seldom all in their wait at one time: the run does not wait for them.
    if slow_length >= Duration::from_secs(1) {
        bench.wait_slow(bench.slow_capacity(variant, slow)).await;
    }
    let started = Instant::now();
    let end = started + Duration::from_secs(seconds);
    // The slow calls that end in the window, read at its fixed end, before any other work.
    let ended_before = slow_done.load(Ordering::SeqCst);
    let slow_in_window = {
        let slow_done = slow_done.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until((started + SLOW_WINDOW).into()).await;
            slow_done.load(Ordering::SeqCst) - ended_before
        })
    };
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
    let slow_in_window = slow_in_window.await.unwrap();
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
        ("slow calls ended in 25 s".to_string(), count(usize::try_from(slow_in_window).unwrap())),
        ("RSS MiB".to_string(), rss),
        ("threads".to_string(), threads),
    ])
}

/// The JS memory of all runtimes (QuickJS `malloc_size`), in MiB. Model (a) answers after its call.
async fn js_memory(bench: &Bench) -> f64 {
    let mut total = 0;
    for runtime in bench.pools.runtimes() {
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
    if (variant.concurrent || variant.shared > 0) && slow > 0 {
        let js = js_memory(&bench).await;
        numbers.insert("JS MiB".to_string(), js);
        numbers.insert("JS KiB per waiting call".to_string(), (js - rest_js) * 1024.0 / count(slow));
    }
    numbers
}

/// What a background call reported, with the time of its result.
struct Report {
    kind: &'static str,
    /// The loop of the call: 0 to 15 are the write connections, 16 to 63 the slow calls and the jobs.
    source: usize,
    ok: bool,
    detail: String,
    started: Instant,
    at: Instant,
}

/// Subject 4: one cut with 64 other calls in flight (16 write connections, 32 slow calls of 2 s, 16 jobs).
/// `place` is the class of the cut's place: a write session's runtime, or (the hybrid) a shared runtime.
async fn cut(name: &str, kind: &'static str, place: Class) -> Numbers {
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
                let started = Instant::now();
                let outcome = this.write(format!("c{connection}-{n}"), "hook_get").await;
                let ok = outcome == Some(WriteOutcome::Committed);
                let detail = format!("{outcome:?}");
                let _ = reports.send(Report { kind: "write", source: connection, ok, detail, started, at: Instant::now() });
            }
        }));
    }
    let others = [("slow", 32), ("job", 16)].into_iter().flat_map(|(kind, calls)| std::iter::repeat_n(kind, calls));
    for (source, call_kind) in (CONNECTIONS..).zip(others) {
        let (this, stop, reports) = (bench.clone_handle(), stop.clone(), reports.clone());
        tasks.push(tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                let started = Instant::now();
                let Some(lease) = this.pools.of(Class::Other).acquire(Class::Other).await else { continue };
                let outcome = this.call(&lease.mailbox, call_kind, Duration::from_secs(10)).await;
                drop(lease);
                let _ = reports.send(Report {
                    kind: call_kind,
                    source,
                    ok: outcome == Outcome::Ok,
                    detail: format!("{outcome:?}"),
                    started,
                    at: Instant::now(),
                });
            }
        }));
    }
    let loops = CONNECTIONS + 48;
    // Warm-up: 200 committed writes; a failure before the cut is counted on its own.
    let (mut committed, mut failed_before) = (0, 0);
    while committed < 200 {
        let report = reported.recv().await.unwrap();
        committed += usize::from(report.kind == "write" && report.ok);
        failed_before += usize::from(!report.ok);
    }
    let rollbacks_before = bench.counters.rollbacks.load(Ordering::SeqCst);
    let cut_started = Instant::now();
    let lease = bench.pools.of(place).acquire(place).await.unwrap();
    let cut_outcome = bench.call(&lease.mailbox, kind, Duration::from_secs(2)).await;
    drop(lease);
    let cut_ended = Instant::now();
    // The other calls that failed from the start of the cut, until each of the 64 loops has reported a call that
    // started after the end of the cut (so each call that was in flight during the cut has reported), and 20 writes
    // in a row committed after its end. The longest slow call and job in that window show what the cut stopped.
    let mut failed = std::collections::BTreeMap::<String, usize>::new();
    let mut in_a_row = 0;
    let mut recovered = None;
    let mut fresh = std::collections::HashSet::new();
    let mut longest = std::collections::BTreeMap::<&str, Duration>::new();
    while recovered.is_none() || fresh.len() < loops {
        let report = reported.recv().await.unwrap();
        if report.at < cut_started {
            continue;
        }
        if !report.ok {
            *failed.entry(format!("{} {}", report.kind, report.detail)).or_default() += 1;
        }
        if report.started >= cut_ended {
            fresh.insert(report.source);
        }
        let took = longest.entry(report.kind).or_default();
        *took = (*took).max(report.at - report.started);
        if report.kind == "write" && recovered.is_none() {
            in_a_row = if report.ok && report.at >= cut_ended { in_a_row + 1 } else { 0 };
            if in_a_row == 20 {
                recovered = Some(report.at);
            }
        }
    }
    let recovered = recovered.unwrap();
    stop.store(true, Ordering::SeqCst);
    let recreations: usize = bench.pools.runtimes().map(|r| r.recreations.load(Ordering::SeqCst)).sum();
    eprintln!("{name} {kind}: the cut {cut_outcome:?}; other calls that failed: {failed:?}");
    let failed_of = |kind: &str| count(failed.iter().filter(|(k, _)| k.starts_with(kind)).map(|(_, n)| *n).sum());
    let longest_of = |kind: &str| longest.get(kind).copied().map_or(0.0, ms);
    Numbers::from([
        ("longest write ms".to_string(), longest_of("write")),
        ("longest slow call ms".to_string(), longest_of("slow")),
        ("longest job ms".to_string(), longest_of("job")),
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
        let lease = bench.pools.of(Class::Write).acquire(Class::Write).await.unwrap();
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

/// The load average of the last minute (`sysctl vm.loadavg`; macOS).
fn load_average() -> f64 {
    let output = std::process::Command::new("sysctl").args(["-n", "vm.loadavg"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    text.trim().trim_start_matches('{').split_whitespace().next().unwrap().parse().unwrap()
}

/// The CPU of all other processes (the sum of `ps` `%cpu`, a decaying average over about the last minute), in
/// cores. The harness's own parent process is left out; its child has ended when this is read.
fn other_cpu() -> f64 {
    let own = std::process::id().to_string();
    let output = std::process::Command::new("ps").args(["-Ao", "pid=,pcpu="]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let percent: f64 = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let (pid, cpu) = (parts.next()?, parts.next()?);
            (pid != own).then(|| cpu.parse::<f64>().ok()).flatten()
        })
        .sum();
    percent / 100.0
}

/// A quiet machine for a run: other processes use less than this many cores. The machine's own services use about
/// 2.5 when nothing else runs.
const QUIET_CORES: f64 = 4.0;

/// Waits until the machine is quiet (`QUIET_CORES`), and gives the CPU of the other processes then.
fn wait_quiet() -> f64 {
    loop {
        let cpu = other_cpu();
        if cpu < QUIET_CORES {
            return cpu;
        }
        eprintln!("the machine is busy (other processes: {cpu:.1} cores, load {:.1}); waiting", load_average());
        std::thread::sleep(Duration::from_secs(20));
    }
}

/// Runs one configuration in a child process and reads its numbers, with the load average before the run. A run
/// starts on a quiet machine; when other processes used `QUIET_CORES` or more during it, the run is thrown away and
/// made again (the count is in the column "busy runs thrown away").
fn child(arguments: &[String]) -> Numbers {
    let mut thrown_away = 0;
    loop {
        let cpu_before = wait_quiet();
        let load = load_average();
        let output = std::process::Command::new(std::env::current_exe().unwrap()).arg("child").args(arguments).output().unwrap();
        assert!(output.status.success(), "{arguments:?}: {}", String::from_utf8_lossy(&output.stderr));
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        let cpu_after = other_cpu();
        if cpu_after >= QUIET_CORES {
            eprintln!("thrown away: other processes used {cpu_after:.1} cores during the run");
            thrown_away += 1;
            continue;
        }
        let line = String::from_utf8_lossy(&output.stdout).lines().find_map(|l| l.strip_prefix("RESULT ").map(str::to_string)).unwrap();
        let mut numbers: Numbers = serde_json::from_str(&line).unwrap();
        numbers.insert("load".to_string(), load);
        numbers.insert("other cores".to_string(), cpu_before.max(cpu_after));
        numbers.insert("busy runs thrown away".to_string(), count(thrown_away));
        // The numbers of each run, for a table whose spread is too large for a median to rank.
        eprintln!("RUN {} {}", arguments.join(" "), serde_json::to_string(&numbers).unwrap());
        return numbers;
    }
}

fn runs(arguments: &[String], runs: usize) -> Vec<Numbers> {
    (0..runs)
        .map(|run| {
            eprintln!("run {} of {runs}: {}", run + 1, arguments.join(" "));
            child(arguments)
        })
        .collect()
}

/// The runs of many configurations, interleaved: run 1 of each, then run 2 of each, and so on, so that a change of the
/// machine's state hits each configuration alike. Gives the rows of a table.
fn interleaved(cells: Vec<(String, Vec<String>)>, runs: usize) -> Vec<(String, Vec<Numbers>)> {
    let mut rows: Vec<(String, Vec<Numbers>)> = cells.iter().map(|(label, _)| (label.clone(), Vec::new())).collect();
    for run in 0..runs {
        for (row, (_, arguments)) in rows.iter_mut().zip(&cells) {
            eprintln!("run {} of {runs}: {}", run + 1, arguments.join(" "));
            row.1.push(child(arguments));
        }
    }
    rows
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
            report::table("Subject 1: a `before` hook with one `db.get`, while S slow calls wait", LOAD_COLUMNS, &rows);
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
            report::table("Subject 3: memory at rest and with S slow calls that wait", MEMORY_COLUMNS, &rows);
        }
        "4" => {
            let mut rows = Vec::new();
            for kind in CUTS {
                for name in ["a_big", "b", "b_ctx"] {
                    rows.push((format!("{name}, {kind}"), runs(&strings(&["cut", name, kind]), run_count)));
                }
            }
            report::table("Subject 4: what a cut call takes down (64 other calls in flight)", CUT_COLUMNS, &rows);
        }
        "hybrid" => {
            for part in ["h1", "h3", "h4"] {
                subject(part, run_count, seconds);
            }
        }
        // The hybrid and `a_fair`, with the baselines of Task 1 run again in the same session; all runs interleaved.
        "h1" => {
            let mut cells: Vec<(&str, usize, u64)> = Vec::new();
            for slow in [0, 512] {
                cells.extend(["a", "a_share", "a_fair", "b", "h6+2", "h8+2", "h8+1", "hctx6+2"].map(|name| (name, slow, 10_000)));
            }
            for slow in [8, 64] {
                cells.extend(["h6+2", "h8+2"].map(|name| (name, slow, 10_000)));
            }
            // The cost of each call on the shared runtimes: 512 short calls (10 ms) that start again at once.
            cells.extend(["b", "h6+2", "hctx6+2"].map(|name| (name, 512, 10)));
            let cells = cells
                .into_iter()
                .map(|(name, slow, length)| {
                    let label = if length == 10_000 { format!("{name}, S = {slow}") } else { format!("{name}, S = {slow} of {length} ms") };
                    let (s, l) = (slow.to_string(), length.to_string());
                    (label, strings(&["load", name, &s, &seconds_text, "hook_get", &l]))
                })
                .collect();
            let rows = interleaved(cells, run_count);
            report::table("Hybrid, subject 1: a `before` hook with one `db.get`, while S slow calls wait", LOAD_COLUMNS, &rows);
        }
        // Run with `POOL_MODEL_WAIT_FOR_DISK=1`: the pools at S = 512 with a writer that waits for the disk.
        "hdisk" => {
            assert_eq!(std::env::var("POOL_MODEL_WAIT_FOR_DISK").as_deref(), Ok("1"), "set POOL_MODEL_WAIT_FOR_DISK=1");
            let cells = ["a", "b", "h6+2", "h8+2", "hctx6+2"]
                .map(|name| {
                    (format!("{name}, S = 512, the writer waits for the disk"), strings(&["load", name, "512", &seconds_text, "hook_get"]))
                })
                .into();
            let rows = interleaved(cells, run_count);
            report::table("Hybrid, subject 1 with a writer that waits for the disk (`synchronous = FULL`)", LOAD_COLUMNS, &rows);
        }
        "h3" => {
            let mut cells = Vec::new();
            for slow in [0, 512] {
                for name in ["a", "b", "h6+2", "h8+2", "hctx6+2"] {
                    cells.push((format!("{name}, S = {slow}"), strings(&["memory", name, &slow.to_string()])));
                }
            }
            let rows = interleaved(cells, run_count);
            report::table("Hybrid, subject 3: memory at rest and with S slow calls that wait", MEMORY_COLUMNS, &rows);
        }
        "h4" => {
            let mut cells = Vec::new();
            for kind in CUTS {
                cells.push((format!("b, {kind}"), strings(&["cut", "b", kind])));
                cells.push((format!("h6+2, {kind} on a shared runtime"), strings(&["cut", "h6+2", kind, "shared"])));
            }
            for kind in ["cut_loop", "cut_oom"] {
                cells.push((format!("h6+2, {kind} on a write runtime"), strings(&["cut", "h6+2", kind])));
            }
            let rows = interleaved(cells, run_count);
            report::table("Hybrid, subject 4: what a cut call takes down (64 other calls in flight)", CUT_COLUMNS, &rows);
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
                let length = arguments.get(5).map_or(10_000, |length| length.parse().unwrap());
                load(argument(1), argument(2).parse().unwrap(), argument(3).parse().unwrap(), hook, Duration::from_millis(length)).await
            }
            "memory" => memory(argument(1), argument(2).parse().unwrap()).await,
            "cut" => {
                let kind = match argument(2) {
                    "cut_loop" => "cut_loop",
                    "cut_wait" => "cut_wait",
                    "cut_oom" => "cut_oom",
                    _ => "cut_never",
                };
                let place = if arguments.get(3).map(String::as_str) == Some("shared") { Class::Other } else { Class::Write };
                cut(argument(1), kind, place).await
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
