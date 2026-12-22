//! S3, S4 and S6: latency of the append path on the real writer, through the room and Yjs writer prototypes of
//! `room.rs`, for each engine (the room's document).
//!
//! S3 (a package import under typing): one 17 MB document (the record 9.2 workbook form: 50,000 long string cells in
//! a `Y.Map`, made here from fixed values) in one room. 10 typing tasks (clients) each send one small batch every
//! 20 ms. In an import run, at 20 s into the measured window, the import task takes the room lock, reads the full
//! state (`encode_state`, the `yjs.state` read), applies one 5 MB update (15,000 cells replaced by an import client)
//! and sends it with `expect_seq` = the room's sequence, all under the lock; then it sends a twin of 5 MB with a stale
//! `expect_seq` straight to the writer (no room apply), which the transaction must refuse with no row. A baseline run
//! has no import. Each run: 5 s warm-up, then 60 s measured; baseline and import three times each, in turn. The
//! latency of a batch is from its arrival at the queue (the call of `Room::send`, after the task woke up, before the
//! room lock) to the return of its commit; the latency from the scheduled tick (which also holds the late wake-up of
//! the task's thread) and the time of each writer transaction are also given.
//! Pass: the largest import-run latency is not more than the largest baseline latency plus 70 ms (window 20 ms +
//! 50 ms), and the stale twin is refused atomically. Each round is also compared with its own baseline.
//!
//! Each timed run records the machine load each second (`machine_load.rs`); a run with another build process or a
//! load average over half the cores is not valid (R5), and its verdict row gives no pass, fail or ratio.
//!
//! S4 (mixed load): 100 rooms typing (one batch of about 200 bytes each 20 ms each, 5,000 a second), row writes at
//! 200 a second through `Database::write` (a plain collection), search writes at 50 a second (a collection with a
//! search index), and one compaction of a 17 MB document at 60 s into the window, on the Yjs writer task. The WAL size
//! each second. The resident memory with 0 rooms, with 100 rooms, and with the 17 MB room. 10 s warm-up, then 120 s
//! measured; three runs; the result is the worst p99. Pass: p99 <= 100 ms and the WAL stays under 256 MiB.
//!
//! S6 (durability cost): the S4 typing load alone (100 rooms), 10 s warm-up and 60 s measured, with the writer's
//! `synchronous=NORMAL` (`Durability::Normal`) and with `synchronous=FULL` (set through `with_writer` and read back
//! before and after the load), twice each in turn. The ratio of the writer transaction (commit) times, and the ratio
//! of the latencies from the arrival.
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use ferrobase_data::{
    Analyzer, CollectionName, Database, Op, Options, PackageName, Row, Schema, SearchIndex, User, UserId, Value, new_ulid,
};

use crate::client::{MapClient, keys_of};
use crate::engine::{Engine, OctoLimited, Yrs};
use crate::machine_load::{self, Record, Sampler};
use crate::report::{self, Stats, mib, micros, ms, ms_of};
use crate::room::{Job, Room, RoomEngine, WriterStats, YjsWriter, submit_raw};
use crate::scratch::Scratch;
use crate::stalls::{self, Append, CompactionTimes, RowWrite, Timeline};
use crate::store::{self, Appended, Batch};

/// The cells of the 17 MB state.
pub const WORKBOOK_CELLS: usize = 50_000;
/// The length of the text of a cell (a state of about 17 MB with 50,000 cells).
pub(crate) const CELL_TEXT: usize = 320;
pub(crate) const BATCH_INTERVAL: Duration = Duration::from_millis(20);
/// The text of a typing batch, so that its update is about 200 bytes (the update adds 21 bytes to the text).
const TYPED_TEXT: usize = 179;
/// The largest latencies that each typing task keeps for the stall analysis.
const TOP_PER_TASK: usize = 10;

/// The fixed text of cell `index` of a client.
pub(crate) fn cell_text(index: usize, salt: &str) -> String {
    let mut text = format!("{salt} cell {index}: ");
    while text.len() < CELL_TEXT {
        text.push_str("lorem ipsum dolor sit amet ");
    }
    text.truncate(CELL_TEXT);
    text
}

pub(crate) fn cell_key(index: usize) -> String {
    format!("r{}c{}", index / 26, index % 26)
}

/// The workbook state: `cells` cells of fixed text in the map `cells`, made by client 77.
pub fn workbook_state(cells: usize) -> Vec<u8> {
    let client = MapClient::new(77);
    let _ = client.set_many("cells", (0..cells).map(|i| (cell_key(i), cell_text(i, "base"))));
    client.state()
}

/// An import update: client `client` (which has the base state) replaces `count` cells from `first`.
pub(crate) fn import_update(base: &[u8], client: u64, first: usize, count: usize, salt: &str) -> Result<Vec<u8>, String> {
    let doc = MapClient::new(client);
    doc.apply(base)?;
    Ok(doc.set_many("cells", (first..first + count).map(|i| (cell_key(i), cell_text(i, salt)))))
}

fn typed_text(n: u64) -> String {
    let mut text = format!("typed {n} ");
    while text.len() < TYPED_TEXT {
        text.push('x');
    }
    text
}

/// What a typing task gives back.
#[derive(Default)]
pub(crate) struct Typed {
    /// From the arrival at the queue (the call of `Room::send`) to the commit return.
    pub(crate) latencies: Vec<u64>,
    /// From the scheduled tick to the commit return (also holds the late wake-up of the thread).
    pub(crate) tick_latencies: Vec<u64>,
    pub(crate) update_bytes: u64,
    pub(crate) sent: u64,
    pub(crate) errors: Vec<String>,
    /// The wait for the room lock of each measured batch.
    lock_waits: Vec<u64>,
    /// The largest measured latencies of this task, with their times (S4 stall analysis).
    top: Vec<Append>,
    /// Each committed append, measured or not: its arrival and its latency from the arrival (microseconds). Task 4h
    /// finds the appends that arrived during a RESTART checkpoint in it.
    arrivals: Vec<(Instant, u64)>,
}

/// One typing task: a batch each 20 ms from `start + offset`, until `end`. A batch's latency counts when its tick is at
/// or after `measure_from`. Two latencies: from the arrival (the call of `Room::send`) and from the tick (a task that
/// is late, because its last batch took longer than 20 ms or its thread woke up late, sends at once, and that wait is
/// only in the second).
pub(crate) fn typing<E: Engine>(
    room: &Room<E>,
    writer: &mpsc::Sender<Job>,
    client: u64,
    start: Instant,
    measure_from: Instant,
    end: Instant,
) -> Typed {
    typing_until(room, writer, client, (start, measure_from, end), &AtomicBool::new(false))
}

/// [`typing`], which also ends when `cut` is set (Task 4h: the WAL went past [`WAL_CUT`]).
fn typing_until<E: Engine>(
    room: &Room<E>,
    writer: &mpsc::Sender<Job>,
    client: u64,
    (start, measure_from, end): (Instant, Instant, Instant),
    cut: &AtomicBool,
) -> Typed {
    let doc = MapClient::new(client);
    let mut out = Typed::default();
    // Reserved now, so that no push in the timed loop reallocates.
    let ticks = end.saturating_duration_since(start).as_micros() / BATCH_INTERVAL.as_micros().max(1) + 1;
    out.arrivals.reserve(usize::try_from(ticks).unwrap_or(0));
    let key = format!("t{client}");
    let mut n = 0_u64;
    loop {
        let tick = start + BATCH_INTERVAL * u32::try_from(n).unwrap_or(u32::MAX);
        if tick >= end || cut.load(Ordering::Acquire) {
            return out;
        }
        n += 1;
        let update = doc.set("typing", &key, &typed_text(n));
        out.update_bytes += update.len() as u64;
        let now = Instant::now();
        if tick > now {
            std::thread::sleep(tick - now);
        }
        let arrived = Instant::now();
        let (result, lock_wait) = room.submit_timed(writer, update);
        let (latency, from_tick) = (micros(arrived.elapsed()), micros(tick.elapsed()));
        out.sent += 1;
        match result {
            Ok(Appended::Committed(_)) => {
                out.arrivals.push((arrived, latency));
                if tick >= measure_from {
                    out.latencies.push(latency);
                    out.tick_latencies.push(from_tick);
                    out.lock_waits.push(micros(lock_wait));
                    stalls::keep_largest(&mut out.top, Append { arrived, latency, lock_wait: micros(lock_wait) }, TOP_PER_TASK);
                }
            }
            other => {
                if out.errors.len() < 5 {
                    out.errors.push(format!("{other:?}"));
                }
            }
        }
    }
}

fn parse_engine(engine: &str) -> Option<&'static str> {
    match engine {
        "yrs" => Some(Yrs::NAME),
        "octo" => Some(OctoLimited::NAME),
        _ => None,
    }
}

pub(crate) fn finish(spike: &str, result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{spike}: {e}");
            ExitCode::from(1)
        }
    }
}

pub(crate) fn open_spike_db(dir: &Path, schema: Schema) -> Result<Arc<Database>, String> {
    Database::open(dir, schema, Options::default()).map(Arc::new).map_err(|e| format!("open: {e}"))
}

// ---------------------------------------------------------------------------------------------------------------
// S3

pub(crate) const S3_TYPISTS: u64 = 10;
pub(crate) fn s3_warm() -> Duration {
    report::window(Duration::from_secs(5), Duration::from_secs(1))
}
pub(crate) fn s3_window() -> Duration {
    report::window(Duration::from_secs(60), Duration::from_secs(4))
}
pub(crate) fn s3_import_at() -> Duration {
    report::window(Duration::from_secs(20), Duration::from_secs(2))
}
fn rounds(normal: u32) -> u32 {
    if report::smoke() { 1 } else { normal }
}
pub(crate) const IMPORT_CELLS: usize = 15_000;
pub(crate) const S3_DOC: &str = "01JZSPIKES3DOC000000000001";

struct ImportResult {
    lock_wait: Duration,
    encode: Duration,
    state_bytes: usize,
    apply: Duration,
    lock_held: Duration,
    commit: Duration,
    result: Appended,
    twin: Appended,
    twin_time: Duration,
}

/// The import task, at `at`: under the room lock, the state read, the 5 MB apply and the send with `expect_seq`; then
/// the stale twin straight to the writer.
fn import<E: Engine>(
    room: &Room<E>,
    writer: &mpsc::Sender<Job>,
    update: Vec<u8>,
    twin: Vec<u8>,
    at: Instant,
) -> Result<ImportResult, String> {
    let now = Instant::now();
    if at > now {
        std::thread::sleep(at - now);
    }
    let asked = Instant::now();
    let mut state = room.lock()?;
    let locked = Instant::now();
    let full = state.doc.encode_state().map_err(|e| format!("encode: {}", e.code()))?;
    let encoded = Instant::now();
    state.doc.apply(&update).map_err(|e| format!("import apply: {}", e.code()))?;
    let applied = Instant::now();
    let expect = state.seq;
    state.seq += 1;
    let (reply, answer) = mpsc::channel();
    writer
        .send(Job::Append(Batch { document: room.id.clone(), data: update, expect_seq: Some(expect) }, reply, Instant::now()))
        .map_err(|_| "the writer task is gone")?;
    drop(state);
    let released = Instant::now();
    let result = answer.recv().map_err(|_| "the writer task dropped the import")??;
    let committed = Instant::now();
    let twin_started = Instant::now();
    let twin = submit_raw(writer, Batch { document: room.id.clone(), data: twin, expect_seq: Some(expect) })?;
    Ok(ImportResult {
        lock_wait: locked - asked,
        encode: encoded - locked,
        state_bytes: full.len(),
        apply: applied - encoded,
        lock_held: released - locked,
        commit: committed - released,
        result,
        twin,
        twin_time: twin_started.elapsed(),
    })
}

struct S3Run {
    stats: Stats,
    tick: Stats,
    commits: Stats,
    record: Record,
    sent: u64,
    update_bytes: u64,
    errors: Vec<String>,
    import: Option<ImportResult>,
    writer: WriterStats,
    load: Duration,
    checks: Vec<String>,
}

fn s3_run<E: RoomEngine>(scratch: &Scratch, base: &[u8], updates: Option<(&[u8], &[u8])>, label: &str) -> Result<S3Run, String> {
    let dir = scratch.fresh(label)?.join("db");
    let db = open_spike_db(&dir, Schema::default())?;
    store::create_tables(&db)?;
    store::create_document(&db, S3_DOC, "r1")?;
    store::compact(&db, S3_DOC, 0, base.to_vec(), None)?;
    let started = Instant::now();
    let doc = E::load(Some(base), &[]).map_err(|e| format!("load: {}", e.code()))?;
    let load = started.elapsed();
    let room = Arc::new(Room::new(S3_DOC, doc, 0));
    let writer = YjsWriter::start(db.clone())?;
    let sampler = Sampler::start()?;
    let start = Instant::now() + Duration::from_millis(200);
    let measure_from = start + s3_warm();
    let end = measure_from + s3_window();
    let mut handles = Vec::new();
    for t in 0..S3_TYPISTS {
        let (room, sender) = (room.clone(), writer.sender());
        let offset = BATCH_INTERVAL * u32::try_from(t).unwrap_or(0) / u32::try_from(S3_TYPISTS).unwrap_or(1);
        handles.push(
            ferrobase_spawn::thread("s3-typing")
                .spawn(move || typing(&room, &sender, 1000 + t, start + offset, measure_from, end))
                .map_err(|e| format!("start a typing task: {}", e.kind()))?,
        );
    }
    let import_handle = match updates {
        Some((update, twin)) => {
            let (room, sender, update, twin) = (room.clone(), writer.sender(), update.to_vec(), twin.to_vec());
            Some(
                ferrobase_spawn::thread("s3-import")
                    .spawn(move || import(&room, &sender, update, twin, measure_from + s3_import_at()))
                    .map_err(|e| format!("start the import task: {}", e.kind()))?,
            )
        }
        None => None,
    };
    let (mut all, mut all_tick) = (Vec::new(), Vec::new());
    let (mut sent, mut update_bytes, mut errors) = (0, 0, Vec::new());
    for handle in handles {
        let typed = handle.join().map_err(|_| "a typing task panicked")?;
        all.extend(typed.latencies);
        all_tick.extend(typed.tick_latencies);
        sent += typed.sent;
        update_bytes += typed.update_bytes;
        errors.extend(typed.errors);
    }
    let import = match import_handle {
        Some(handle) => Some(handle.join().map_err(|_| "the import task panicked")??),
        None => None,
    };
    let record = sampler.stop()?;
    let writer_stats = writer.stop()?;
    // Checks: the database rows against the room; the import and not the twin in the reloaded document.
    let mut checks = Vec::new();
    let state = store::read_document(&db, S3_DOC)?.ok_or("no data: the document row is gone")?;
    checks.extend(state.problems());
    let room_seq = room.lock()?.seq;
    if state.seq != room_seq {
        checks.push(format!("database seq {} but room seq {room_seq}", state.seq));
    }
    if let Some(import) = &import {
        if !matches!(import.result, Appended::Committed(_)) {
            checks.push(format!("the import with the right expect_seq gave {:?}", import.result));
        }
        if !matches!(import.twin, Appended::Stale(_)) {
            checks.push(format!("the stale twin gave {:?}", import.twin));
        }
        let reloaded = E::load(state.checkpoint.as_ref().map(|(_, s)| s.as_slice()), &state.log_bytes_only())
            .map_err(|e| format!("reload: {}", e.code()))?;
        let cells = reloaded.map_of("cells").map_err(|e| e.code().to_string())?;
        let text_of = |i: usize| cells.get(cell_key(i)).and_then(serde_json::Value::as_str).map(str::to_string);
        if text_of(0) != Some(cell_text(0, "import")) {
            checks.push("the reloaded document does not hold the import".into());
        }
        if text_of(IMPORT_CELLS) != Some(cell_text(IMPORT_CELLS, "base")) {
            checks.push("the reloaded document holds the stale twin (or lost the base)".into());
        }
        if keys_of(&cells).len() != WORKBOOK_CELLS {
            checks.push("the reloaded document has another count of cells".into());
        }
    }
    db.close().map_err(|e| format!("close: {e}"))?;
    Ok(S3Run {
        stats: Stats::of(&all),
        tick: Stats::of(&all_tick),
        commits: Stats::of(&writer_stats.commit_micros),
        record,
        sent,
        update_bytes,
        errors,
        import,
        writer: writer_stats,
        load,
        checks,
    })
}

/// The name of a part of `runs` (a round of S3, a run of S4): `<engine>-<word>-<numbers>`.
pub(crate) fn part_name(engine: &str, word: &str, runs: &[u32]) -> String {
    format!("{engine}-{word}-{}", runs.iter().map(u32::to_string).collect::<Vec<_>>().join(""))
}

/// The prefix of the line that gives the numbers of one S3 round (or S4 run) to `report`, which joins them into the
/// overall verdict: `S3RUN\t<machine>\t<engine>\t<round>\t<baseline max>\t<import max>\t<baseline count>\t<import
/// count>\t<valid>\t<failed checks>` (microseconds; valid and checks 0 or 1+).
const S3_RUN: &str = "S3RUN\t";
/// `S4RUN\t<machine>\t<engine>\t<run>\t<p99>\t<max>\t<WAL max bytes>\t<valid>\t<failed checks>`.
const S4_RUN: &str = "S4RUN\t";

fn s3<E: RoomEngine>(rounds: &[u32]) -> Result<(), String> {
    let part = part_name(E::NAME, "round", rounds);
    machine_load::require_idle(&format!("s3 {part}"))?;
    let scratch = Scratch::new(&format!("s3-{part}"))?;
    let mut text = report::part_header("S3", &part, scratch.path());
    let started = Instant::now();
    let base = workbook_state(WORKBOOK_CELLS);
    let update = import_update(&base, 88, 0, IMPORT_CELLS, "import")?;
    let twin = import_update(&base, 89, IMPORT_CELLS, IMPORT_CELLS, "twin")?;
    text.push_str(&format!(
        "State: {WORKBOOK_CELLS} cells of {CELL_TEXT} characters, {} bytes ({}); import update {} bytes ({}); twin {} bytes. Made in {}.\n\n",
        base.len(),
        mib(base.len() as u64),
        update.len(),
        mib(update.len() as u64),
        twin.len(),
        ms_of(started.elapsed())
    ));
    text.push_str(
        "Latency from the arrival at the queue (the call of `Room::send`) to the commit return; \"tick max\" is from the scheduled tick (it also holds the late wake-up of the thread); \"commit\" is the time of each writer transaction.\n\n\
         | run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | room load | machine load |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    let (mut base_max, mut import_max, mut all_checks, mut import_lines) = (0_u64, 0_u64, Vec::new(), Vec::new());
    let (mut base_count, mut import_count) = (0, 0);
    let mut base_min_max = u64::MAX;
    let (mut records, mut load_lines, mut round_lines) = (Vec::new(), Vec::new(), Vec::new());
    let mut run_lines = Vec::new();
    for &round in rounds {
        let (mut round_base_max, mut round_base_count, mut round_valid) = (0, 0, true);
        let mut round_checks = 0;
        for with_import in [false, true] {
            let label = if with_import { format!("import-{round}") } else { format!("baseline-{round}") };
            let run = s3_run::<E>(&scratch, &base, with_import.then_some((update.as_slice(), twin.as_slice())), &label)?;
            text.push_str(&format!(
                "| {label} | {} | {} | {} | {} | {} | {} / {} / {} | {} | {} | {} / {} / {} | {} | {} | {} |\n",
                run.stats.count,
                ms(run.stats.p50),
                ms(run.stats.p99),
                ms(run.stats.max),
                ms(run.tick.max),
                ms(run.commits.p50),
                ms(run.commits.p99),
                ms(run.commits.max),
                run.sent,
                run.errors.len(),
                run.writer.transactions,
                run.writer.batches,
                run.writer.largest_transaction,
                run.writer.transactions_over_50_ms,
                ms_of(run.load),
                if run.record.not_valid().is_some() { "NOT VALID" } else { "valid" }
            ));
            load_lines.push(format!("- {label}: {}", run.record.line()));
            if with_import {
                import_max = import_max.max(run.stats.max);
                import_count += run.stats.count;
                let bound = round_base_max + 70_000;
                round_lines.push(format!(
                    "- round {round}: import max {} {} its baseline max {} + 70 ms",
                    ms(run.stats.max),
                    if run.stats.max <= bound { "<=" } else { ">" },
                    ms(round_base_max)
                ));
            } else {
                base_max = base_max.max(run.stats.max);
                base_min_max = base_min_max.min(run.stats.max);
                round_base_max = run.stats.max;
                round_base_count = run.stats.count;
                base_count += run.stats.count;
            }
            round_valid &= run.record.not_valid().is_none();
            round_checks += run.checks.len() + run.errors.len();
            if with_import {
                run_lines.push(format!(
                    "{S3_RUN}{}\t{}\t{round}\t{round_base_max}\t{}\t{round_base_count}\t{}\t{}\t{round_checks}",
                    report::machine_kind(),
                    E::NAME,
                    run.stats.max,
                    run.stats.count,
                    u8::from(round_valid)
                ));
            }
            records.push(run.record.clone());
            if let Some(i) = &run.import {
                import_lines.push(format!(
                    "- {label}: lock wait {}, state read (encode) {} ({} bytes), 5 MB apply {}, lock held {}, commit after the lock {}, result {:?}; stale twin {:?} in {}",
                    ms_of(i.lock_wait),
                    ms_of(i.encode),
                    i.state_bytes,
                    ms_of(i.apply),
                    ms_of(i.lock_held),
                    ms_of(i.commit),
                    i.result,
                    i.twin,
                    ms_of(i.twin_time)
                ));
            }
            for check in run.checks.iter().chain(run.errors.iter()) {
                all_checks.push(format!("{label}: {check}"));
            }
            let mean_update = run.update_bytes.checked_div(run.sent).unwrap_or(0);
            import_lines.push(format!("- {label}: mean typing update {mean_update} bytes"));
        }
    }
    text.push('\n');
    for line in import_lines.iter().chain(round_lines.iter()) {
        text.push_str(line);
        text.push('\n');
    }
    if base_min_max != u64::MAX {
        text.push_str(&format!(
            "- the stricter bound: import max {} against the smallest baseline max {} + 70 ms\n",
            ms(import_max),
            ms(base_min_max)
        ));
    }
    text.push('\n');
    for line in &load_lines {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&format!("\nChecks: {}\n", if all_checks.is_empty() { "none failed".to_string() } else { all_checks.join("; ") }));
    let bound = base_max + 70_000;
    let enough = base_count >= 10_000 && import_count >= 10_000;
    let numbers = format!("import max {}, baseline max {} (smallest {})", ms(import_max), ms(base_max), ms(base_min_max.min(base_max)));
    let verdict = if !all_checks.is_empty() {
        format!("FAIL (checks: {})", all_checks.len())
    } else if !enough {
        "no data (fewer than 10,000 appends)".to_string()
    } else if import_max <= bound {
        format!("pass: max {} <= baseline max {} + 70 ms", ms(import_max), ms(base_max))
    } else {
        format!("FAIL: max {} > baseline max {} + 70 ms", ms(import_max), ms(base_max))
    };
    let record_refs: Vec<&Record> = records.iter().collect();
    // A failed check is a fail of the result, whatever the load: it is not hidden behind R5.
    let value = if all_checks.is_empty() { machine_load::gate(&record_refs, &verdict, &numbers) } else { verdict };
    let imports = rounds.len();
    text.push_str(&format!("\nWall time {:.0} s.\n\n", started.elapsed().as_secs_f64()));
    // The overall row (all the rounds of all the parts of an engine) is made by `yjs-2d3 report s3` from these lines.
    for line in &run_lines {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&report::verdict(
        &format!("S3 rounds {}: import max vs baseline max + 70 ms", rounds.iter().map(u32::to_string).collect::<Vec<_>>().join(",")),
        E::NAME,
        &value,
    ));
    // The refusal is a check of the result, not of time: R5 does not change it.
    text.push_str(&report::verdict(
        "S3 stale expectSeq refused atomically (a result check, not timed)",
        E::NAME,
        &if all_checks.is_empty() { format!("pass ({imports} of {imports})") } else { "see checks".to_string() },
    ));
    report::write_part("s3", &part, &text)?;
    Ok(())
}

pub fn run_s3(engine: &str, rounds: &[u32]) -> ExitCode {
    let result = match parse_engine(engine) {
        Some(name) if name == Yrs::NAME => s3::<Yrs>(rounds),
        Some(_) => s3::<OctoLimited>(rounds),
        None => Err(format!("unknown engine {engine}")),
    };
    finish("s3", result)
}

/// The overall verdict rows of S3 and S4, from the `S3RUN` / `S4RUN` lines of all the parts: per machine and engine,
/// S3 compares the largest import max with the largest baseline max + 70 ms over all the rounds; S4 takes the worst
/// p99 and the largest WAL over all the runs. A round or run that is not valid (R5) makes the row "not valid", with the
/// numbers as information; a failed check makes it FAIL.
fn overall(spike: &str, texts: &[String]) -> Vec<String> {
    // The numbers after the machine and the engine; the last two are always the validity and the failed checks.
    let (prefix, count) = if spike == "s3" { (S3_RUN, 7) } else { (S4_RUN, 6) };
    // (machine, engine) -> the fields of each line.
    let mut groups: std::collections::BTreeMap<(String, String), Vec<Vec<u64>>> = std::collections::BTreeMap::new();
    for line in texts.iter().flat_map(|t| t.lines()) {
        let Some(rest) = line.strip_prefix(prefix) else { continue };
        let fields: Vec<&str> = rest.split('\t').collect();
        let numbers: Option<Vec<u64>> = fields.iter().skip(2).map(|f| f.parse().ok()).collect();
        if let (Some(machine), Some(engine), Some(numbers)) = (fields.first(), fields.get(1), numbers)
            && numbers.len() == count
        {
            groups.entry(((*machine).to_string(), (*engine).to_string())).or_default().push(numbers);
        }
    }
    let mut rows = Vec::new();
    for ((machine, engine), runs) in groups {
        let mut ids: Vec<u64> = runs.iter().map(|r| r[0]).collect();
        ids.sort_unstable();
        let ids_text = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        let invalid = runs.iter().filter(|r| r[count - 2] == 0).count();
        let checks: u64 = runs.iter().map(|r| r[count - 1]).sum();
        let (row, numbers, verdict) = if spike == "s3" {
            let base_max = runs.iter().map(|r| r[1]).max().unwrap_or(0);
            let import_max = runs.iter().map(|r| r[2]).max().unwrap_or(0);
            let enough = runs.iter().map(|r| r[3]).sum::<u64>() >= 10_000 && runs.iter().map(|r| r[4]).sum::<u64>() >= 10_000;
            let numbers = format!("rounds {ids_text}: import max {}, baseline max {}", ms(import_max), ms(base_max));
            let verdict = if !enough {
                "no data (fewer than 10,000 appends)".to_string()
            } else if import_max <= base_max + 70_000 {
                format!("pass ({numbers} + 70 ms)")
            } else {
                format!("FAIL ({numbers} + 70 ms)")
            };
            ("S3 largest append latency, import runs vs baseline + 70 ms", numbers, verdict)
        } else {
            let p99 = runs.iter().map(|r| r[1]).max().unwrap_or(0);
            let wal = runs.iter().map(|r| r[3]).max().unwrap_or(0);
            let numbers = format!("runs {ids_text}: worst p99 {}; WAL max {}", ms(p99), mib(wal));
            let verdict = if p99 <= 100_000 && wal < ferrobase_data::DEFAULT_WAL_CEILING {
                format!("pass ({numbers}; p99 <= 100 ms, WAL < 256 MiB)")
            } else {
                format!("FAIL ({numbers})")
            };
            ("S4 worst p99 <= 100 ms and WAL < 256 MiB", numbers, verdict)
        };
        // Checklist 24 (review M3): the row gives a verdict only when rounds (runs) 1, 2 and 3 are each there once.
        let complete = ids == [1, 2, 3];
        let value = if checks > 0 {
            format!("FAIL (failed checks or errors: {checks}); {numbers}")
        } else if !complete {
            format!("no data (incomplete: need 1,2,3 once each, have {ids_text}); numbers, information only: {numbers}")
        } else if invalid > 0 {
            format!("not valid (R5: {invalid} of {} runs); numbers, information only: {numbers}", runs.len())
        } else {
            verdict
        };
        rows.push(format!("VERDICT\t{row} ({machine}, all parts)\t{engine}\t{value}"));
    }
    rows
}

// ---------------------------------------------------------------------------------------------------------------
// S4 and S6

pub(crate) const ROOMS: usize = 100;
pub(crate) const ROW_INTERVAL: Duration = Duration::from_millis(5);
pub(crate) const SEARCH_INTERVAL: Duration = Duration::from_millis(20);
const BIG_DOC: &str = "01JZSPIKES4BIG000000000001";

/// The schema of S4: core `users`; package `spike` with `items` (title, body) and `notes` (title, body) with a search
/// index (words) on both fields. Every rule allows.
fn s4_schema() -> Result<Schema, String> {
    const ALLOW: &str = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;
    let core = format!(r#"{{"formatVersion": 6, "collections": {{ "users": {{ "fields": {{}}, "indexes": [], {ALLOW} }} }} }}"#);
    let fields =
        r#""fields": { "title": { "type": "text", "required": true }, "body": { "type": "text", "required": false } }, "indexes": []"#;
    let app =
        format!(r#"{{"formatVersion": 6, "collections": {{ "items": {{ {fields}, {ALLOW} }}, "notes": {{ {fields}, {ALLOW} }} }} }}"#);
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core).map_err(|e| format!("core schema: {e}"))?;
    let package = PackageName::parse("spike").map_err(|e| format!("package: {e}"))?;
    let mut own = Schema::from_compiled(&package, &app).map_err(|e| format!("schema: {e}"))?;
    let notes = own.collections.iter_mut().find(|(name, _)| name.table() == "spike_notes").ok_or("no notes")?.1;
    notes.search = Some(SearchIndex { fields: vec!["title".into(), "body".into()], analyzer: Analyzer::Words, prefix_index: true });
    schema.merge(own).map_err(|e| format!("merge: {e}"))?;
    schema.validate().map_err(|e| format!("validate: {e}"))?;
    Ok(schema)
}

/// The tables of the schema, with the canonical DDL of the migration runner, through `with_writer`.
fn make_tables(db: &Database, schema: &Schema) -> Result<(), String> {
    let mut statements = Vec::new();
    for name in schema.collections.keys() {
        statements.extend(ferrobase_migrate::create_statements(schema, &name.table()).map_err(|e| format!("DDL: {e}"))?);
    }
    // Generated DDL of our own fixed schema (checklist row 26): it holds no value of a user, and DDL takes no bound
    // values.
    let sql = statements.join("\n");
    db.with_writer(move |conn| conn.execute_batch(&sql)).map_err(|e| format!("writer: {e}"))?.map_err(|e| format!("tables: {e}"))
}

fn row_id(n: u64) -> String {
    let mut random = [0_u8; 10];
    random[2..].copy_from_slice(&n.to_be_bytes());
    new_ulid(1_765_000_000_000, random)
}

const WORDS: [&str; 16] = [
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet", "kilo", "lima", "mike", "november",
    "oscar", "papa",
];

fn words(n: u64, count: usize) -> String {
    (0..count).map(|i| WORDS[usize::try_from((n.wrapping_mul(7) + i as u64 * 13) % 16).unwrap_or(0)]).collect::<Vec<_>>().join(" ")
}

/// The times of a load run: the first tick, the start of the measured window, and the end.
#[derive(Clone, Copy)]
struct Window {
    start: Instant,
    measure_from: Instant,
    end: Instant,
}

/// What a row writer gives back: the measured latencies, the count sent, the row size, errors, and each write
/// (warm-up included) with its time.
struct RowsOut {
    latencies: Vec<u64>,
    sent: u64,
    row_bytes: usize,
    errors: Vec<String>,
    writes: Vec<RowWrite>,
}

/// A row writer: one insert each `interval` from the start until the end of `window` into `collection`, with a body
/// of `body_words`.
fn row_writer(
    db: &Database,
    collection: &CollectionName,
    interval: Duration,
    body_words: usize,
    (first_id, search): (u64, bool),
    window: Window,
    cut: &AtomicBool,
) -> RowsOut {
    let Window { start, measure_from, end } = window;
    let user = User::server(UserId::from("01JZSPIKEUSER0000000000001"), "member".to_string());
    let (mut latencies, mut sent, mut row_bytes, mut errors, mut writes) = (Vec::new(), 0, 0, Vec::new(), Vec::new());
    let mut n = 0_u64;
    loop {
        let tick = start + interval * u32::try_from(n).unwrap_or(u32::MAX);
        if tick >= end || cut.load(Ordering::Acquire) {
            return RowsOut { latencies, sent, row_bytes, errors, writes };
        }
        n += 1;
        let (title, body) = (words(n, 5), words(n + 3, body_words));
        row_bytes = 26 + title.len() + body.len();
        let row: Row = [("id", Value::Text(row_id(first_id + n))), ("title", Value::Text(title)), ("body", Value::Text(body))]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let now = Instant::now();
        if tick > now {
            std::thread::sleep(tick - now);
        }
        let arrived = Instant::now();
        let result = db.write(&user, vec![Op::Insert { collection: collection.clone(), row }]);
        writes.push(RowWrite { started: arrived, took: micros(arrived.elapsed()), search });
        sent += 1;
        match result {
            Ok(_) if tick >= measure_from => latencies.push(micros(arrived.elapsed())),
            Ok(_) => {}
            Err(e) => {
                if errors.len() < 5 {
                    errors.push(e.to_string());
                }
            }
        }
    }
}

pub(crate) struct LoadConfig {
    pub(crate) warm: Duration,
    pub(crate) window: Duration,
    pub(crate) rows: bool,
    pub(crate) big: Option<Vec<u8>>,
    pub(crate) full: bool,
    /// Task 4h: the writer's auto-checkpoint off, and a checkpoint task with its own connection.
    pub(crate) controlled: bool,
    /// Task 4h, arm `controlled-restart`: the task runs a RESTART checkpoint when the WAL has at least this many
    /// frames.
    pub(crate) restart_frames: Option<i32>,
}

/// Task 4h: the checkpoint task runs a PASSIVE checkpoint after a commit that leaves at least this many WAL frames
/// (SQLite's default `wal_autocheckpoint`, which the control arm keeps).
pub(crate) const CONTROLLED_FRAMES: i32 = 1000;
/// Task 4h (fix round 1): the arm `controlled-restart` runs a RESTART checkpoint at this many frames.
pub(crate) const RESTART_FRAMES: i32 = 4000;

pub(crate) struct LoadRun {
    /// From the arrival at the queue to the commit return.
    pub(crate) appends: Stats,
    /// From the scheduled tick.
    appends_tick: Stats,
    /// The time of each writer append transaction.
    pub(crate) commits: Stats,
    pub(crate) record: Record,
    sent: u64,
    update_bytes: u64,
    pub(crate) errors: Vec<String>,
    rows: Option<(Stats, u64, usize)>,
    search: Option<(Stats, u64, usize)>,
    /// The largest WAL file size of the samples each second (a high-water mark).
    pub(crate) wal_max: u64,
    wal_samples: Vec<u64>,
    /// The stall analysis (`stalls.rs`).
    stalls: String,
    rss: Vec<(String, String)>,
    compaction: Option<String>,
    writer: WriterStats,
    synchronous: Vec<(String, i64)>,
    pub(crate) checks: Vec<String>,
    /// `PRAGMA wal_autocheckpoint` of the writer connection, with when it was read.
    pub(crate) autocheckpoint: Vec<(String, i32)>,
    /// The checkpoints that the writer's commits ran, and those of the checkpoint task (Task 4h).
    pub(crate) writer_checkpoints: usize,
    pub(crate) task_checkpoints: usize,
    /// Each checkpoint: its time from the window start, its time, its frames, its result.
    pub(crate) checkpoint_lines: Vec<String>,
    /// The largest WAL after a commit (the hook), in frames and in bytes (32 + frames x (page size + 24)).
    pub(crate) wal_frames_max: u64,
    pub(crate) wal_frames_bytes: u64,
    /// Set when the WAL file passed [`WAL_CUT`] and the load ended early.
    pub(crate) cut: Option<String>,
    /// Each RESTART checkpoint, with its (a), (b) and (c) ([`restart_listing`]), and the largest (b): the append
    /// latency from the arrival of an append that arrived during a RESTART (microseconds).
    pub(crate) restart_lines: Vec<String>,
    pub(crate) restart_append_max: u64,
}

/// The WAL file size at which a load run ends early (Task 4h): a controlled checkpoint whose WAL is never reset must
/// not fill the disk. Four times the ceiling, below the 2 GiB limit of a probe.
pub(crate) const WAL_CUT: u64 = 1024 * 1024 * 1024;
/// Up to this many checkpoints in a run are listed one by one; above it, one line per second and the longest.
const LIST_ALL: usize = 3000;
const LIST_LONGEST: usize = 20;

/// Seconds from `origin` (negative before it).
fn seconds_from(origin: Instant, t: Instant) -> f64 {
    match t.checked_duration_since(origin) {
        Some(d) => d.as_secs_f64(),
        None => -origin.duration_since(t).as_secs_f64(),
    }
}

/// The checkpoints of a run: each one when there are at most [`LIST_ALL`]; else one line per second (count, frames at
/// the ask, total and longest time, results that were not complete) and the [`LIST_LONGEST`] longest one by one.
fn checkpoint_listing(origin: Instant, by_commit: &[store::WalCheckpoint], by_task: &[store::WalCheckpoint]) -> Vec<String> {
    let mut all: Vec<(&store::WalCheckpoint, bool)> =
        by_commit.iter().map(|c| (c, false)).chain(by_task.iter().map(|c| (c, true))).collect();
    all.sort_by_key(|(c, _)| c.started);
    if all.len() <= LIST_ALL {
        return all.iter().map(|(c, task)| checkpoint_line(origin, c, *task)).collect();
    }
    let mut lines = vec![format!("{} checkpoints, more than {LIST_ALL}: one line per second, then the {LIST_LONGEST} longest", all.len())];
    let mut seconds: std::collections::BTreeMap<i64, Vec<&store::WalCheckpoint>> = std::collections::BTreeMap::new();
    for (c, _) in &all {
        seconds.entry(seconds_from(origin, c.started).floor() as i64).or_default().push(c);
    }
    for (second, list) in seconds {
        let took: Vec<u64> = list.iter().map(|c| micros(c.took)).collect();
        let short = list.iter().filter(|c| c.result.is_none_or(|(log, done)| done < log)).count();
        lines.push(format!(
            "second {second}: {} checkpoints, frames at the ask {} to {}, total {}, longest {}, {short} busy, failed or not complete",
            list.len(),
            list.iter().map(|c| c.pages).min().unwrap_or(0),
            list.iter().map(|c| c.pages).max().unwrap_or(0),
            ms(took.iter().sum()),
            ms(took.iter().copied().max().unwrap_or(0))
        ));
    }
    all.sort_by_key(|(c, _)| std::cmp::Reverse(c.took));
    lines.extend(all.iter().take(LIST_LONGEST).map(|(c, task)| format!("longest: {}", checkpoint_line(origin, c, *task))));
    lines
}

/// One line for a checkpoint, from the start of the measured window.
fn checkpoint_line(origin: Instant, c: &store::WalCheckpoint, by_task: bool) -> String {
    let at = format!("{:.3} s", seconds_from(origin, c.started));
    let result = c.result.map_or("error or busy".into(), |(log, done)| format!("log {log}, checkpointed {done}"));
    let lag = if by_task {
        format!(", {} after the commit that asked", ms_of(c.started.saturating_duration_since(c.asked)))
    } else {
        String::new()
    };
    format!("{at}: {} {}, {} frames at the ask{lag}; {result}", ms_of(c.took), c.who(), c.pages)
}

/// Each RESTART checkpoint in full (Task 4h, arm `controlled-restart`), from its start `s` to its end `e`:
/// - (a) the blocked BEGIN: the largest `began - called` of a Yjs append transaction called before `e` that began
///   after `s` (a row write's BEGIN is inside `Database::write` and is not timed);
/// - (b) the largest append latency, from the arrival, of the appends that arrived in `[s, e]`;
/// - (c) whether a write (a Yjs append transaction from its BEGIN, or a row write) ran at `s`: then the RESTART waited
///   for it first, and its time holds that wait.
///
/// `arrivals` is sorted by the arrival. Gives the lines and the largest (b) (microseconds).
fn restart_listing(
    origin: Instant,
    task: &[store::WalCheckpoint],
    transactions: &[crate::room::Transaction],
    rows: &[RowWrite],
    arrivals: &[(Instant, u64)],
) -> (Vec<String>, u64) {
    let (mut lines, mut largest) = (Vec::new(), 0);
    let timed = || transactions.iter().filter_map(|t| t.times);
    for c in task.iter().filter(|c| c.restart) {
        let (s, e) = (c.started, c.started + c.took);
        let blocked = timed()
            .filter(|t| t.called < e && t.began > s)
            .map(|t| t.began.saturating_duration_since(t.called))
            .max()
            .map_or("none (no Yjs transaction was called in it and began after its start)".to_string(), ms_of);
        let first = arrivals.partition_point(|(at, _)| *at < s);
        let last = arrivals.partition_point(|(at, _)| *at <= e);
        let arrived = arrivals.get(first..last).unwrap_or(&[]);
        let latency = arrived.iter().map(|(_, l)| *l).max();
        largest = largest.max(latency.unwrap_or(0));
        let latency = latency.map_or("none (no append arrived in it)".to_string(), |l| format!("{} ({} appends)", ms(l), arrived.len()));
        let append_ran = timed().find(|t| t.began <= s && t.returned > s).map(|t| {
            format!(
                "a Yjs append transaction (began {} before, returned {} after)",
                ms_of(s.saturating_duration_since(t.began)),
                ms_of(t.returned.saturating_duration_since(s))
            )
        });
        let row_ran = rows
            .iter()
            .find(|r| r.started <= s && r.started + Duration::from_micros(r.took) > s)
            .map(|r| format!("a row write (started {} before, took {})", ms_of(s.saturating_duration_since(r.started)), ms(r.took)));
        let ran: Vec<String> = append_ran.into_iter().chain(row_ran).collect();
        let ran = if ran.is_empty() {
            "no: no write ran at its start".to_string()
        } else {
            format!("yes: {} (the RESTART waited for it; its time holds that wait)", ran.join(" and "))
        };
        lines.push(format!(
            "{}; (a) blocked BEGIN: {blocked}; (b) largest append latency of the appends that arrived in it: {latency}; (c) a write ran at its start: {ran}",
            checkpoint_line(origin, c, true)
        ));
    }
    (lines, largest)
}

pub(crate) fn load_run<E: RoomEngine>(dir: &Path, config: &LoadConfig) -> Result<LoadRun, String> {
    let schema = s4_schema()?;
    let db = open_spike_db(dir, schema.clone())?;
    make_tables(&db, &schema)?;
    store::create_tables(&db)?;
    let mut rss = vec![("database open, 0 rooms".to_string(), report::rss_text())];
    let mut synchronous = vec![("at the open".to_string(), store::synchronous(&db)?)];
    if config.full {
        synchronous.push(("after `PRAGMA synchronous = FULL` (same closure)".to_string(), store::set_synchronous_full(&db)?));
        synchronous.push(("before the load".to_string(), store::synchronous(&db)?));
    }
    let mut rooms = Vec::new();
    for i in 0..ROOMS {
        let id = format!("01JZSPIKES4ROOM{i:011}");
        store::create_document(&db, &id, &format!("r{i}"))?;
        rooms.push(Arc::new(Room::new(&id, E::new_server_doc(), 0)));
    }
    rss.push(("100 rooms, empty documents".to_string(), report::rss_text()));
    let big = match &config.big {
        Some(state) => {
            store::create_document(&db, BIG_DOC, "big")?;
            store::compact(&db, BIG_DOC, 0, state.clone(), None)?;
            let doc = E::load(Some(state), &[]).map_err(|e| format!("load the big room: {}", e.code()))?;
            rss.push(("100 rooms + the 17 MB room".to_string(), report::rss_text()));
            Some(Arc::new(Room::new(BIG_DOC, doc, 0)))
        }
        None => None,
    };
    let page_size = store::page_size(&db)?;
    let mut autocheckpoint_reads = Vec::new();
    if config.controlled {
        // Before `watch_wal`: the pragma replaces a WAL hook of the connection.
        autocheckpoint_reads
            .push(("set to 0, read back in the same closure, before the load".to_string(), store::autocheckpoint_off(&db)?));
    } else {
        autocheckpoint_reads.push(("before the load".to_string(), store::autocheckpoint(&db)?));
    }
    let autocheckpoint = store::watch_wal(&db, config.warm + config.window)?;
    let checkpoint_task = if config.controlled {
        Some(store::CheckpointTask::start(&dir.join("data.sqlite"), CONTROLLED_FRAMES, config.restart_frames)?)
    } else {
        None
    };
    let writer = YjsWriter::start(db.clone())?;
    // A log for the big room, so that its compaction prunes rows.
    if let Some(big) = &big {
        let client = MapClient::new(4242);
        for n in 0..20 {
            big.submit(&writer.sender(), client.set("log", "k", &typed_text(n)))?;
        }
    }
    let sampler = Sampler::start()?;
    let start = Instant::now() + Duration::from_millis(200);
    let measure_from = start + config.warm;
    let end = measure_from + config.window;
    // Set by the WAL sampler when the WAL file passes `WAL_CUT`: the typing and row writes end early.
    let cut = Arc::new(AtomicBool::new(false));
    let mut typists = Vec::new();
    for (i, room) in rooms.iter().enumerate() {
        let (room, sender, cut) = (room.clone(), writer.sender(), cut.clone());
        let offset = BATCH_INTERVAL * u32::try_from(i).unwrap_or(0) / u32::try_from(ROOMS).unwrap_or(1);
        typists.push(
            ferrobase_spawn::thread("s4-typing")
                .stack_size(256 * 1024)
                .spawn(move || typing_until(&room, &sender, 2000 + i as u64, (start + offset, measure_from, end), &cut))
                .map_err(|e| format!("start a typing task: {}", e.kind()))?,
        );
    }
    let mut writers = Vec::new();
    if config.rows {
        let items = CollectionName::parse("spike/items").map_err(|e| format!("items: {e}"))?;
        let notes = CollectionName::parse("spike/notes").map_err(|e| format!("notes: {e}"))?;
        for (collection, interval, body, first, search) in
            [(items, ROW_INTERVAL, 40, 0, false), (notes, SEARCH_INTERVAL, 160, 1_000_000_000, true)]
        {
            let (db, cut) = (db.clone(), cut.clone());
            writers.push(
                ferrobase_spawn::thread("s4-rows")
                    .spawn(move || row_writer(&db, &collection, interval, body, (first, search), Window { start, measure_from, end }, &cut))
                    .map_err(|e| format!("start a row writer: {}", e.kind()))?,
            );
        }
    }
    // The WAL size each second; past `WAL_CUT` it ends the load (Task 4h: a WAL that the checkpoints do not reset).
    let stop = Arc::new(AtomicBool::new(false));
    let wal_path: PathBuf = dir.join("data.sqlite-wal");
    // The sampler tells the compaction of a cut, so that it does not run on a machine with no load.
    let (cut_notice, cut_heard) = mpsc::channel::<()>();
    let wal_sampler = {
        let (stop, cut) = (stop.clone(), cut.clone());
        ferrobase_spawn::thread("s4-wal")
            .spawn(move || {
                let (mut samples, mut cut_at) = (Vec::new(), None);
                while !stop.load(Ordering::Acquire) {
                    let (now, bytes) = (Instant::now(), std::fs::metadata(&wal_path).map_or(0, |m| m.len()));
                    samples.push((now, bytes));
                    if bytes > WAL_CUT && cut_at.is_none() {
                        cut_at = Some((now, bytes));
                        cut.store(true, Ordering::Release);
                        // No compaction (none, or it ran already) means no listener: nothing to tell.
                        let _ = cut_notice.send(());
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
                (samples, cut_at)
            })
            .map_err(|e| format!("start the WAL sampler: {}", e.kind()))?
    };
    // The compaction of the 17 MB room at 60 s into the window, on the Yjs writer task.
    let compaction = match &big {
        Some(big) => {
            let (big, sender) = (big.clone(), writer.sender());
            let (at, cut) = (measure_from + config.window / 2, cut.clone());
            Some(
                ferrobase_spawn::thread("s4-compact")
                    .spawn(move || -> Result<Option<(String, CompactionTimes)>, String> {
                        let now = Instant::now();
                        // The wait of the workload until the compaction time, which a cut ends early.
                        if at > now && cut_heard.recv_timeout(at - now).is_ok() {
                            return Ok(None);
                        }
                        if cut.load(Ordering::Acquire) {
                            return Ok(None);
                        }
                        let (done, answer) = mpsc::channel();
                        let job: Box<dyn FnOnce(&Database) + Send> = Box::new(move |db| {
                            let result = (|| -> Result<(String, CompactionTimes), String> {
                                let started = Instant::now();
                                let (state, seq, locked) = {
                                    let state = big.lock()?;
                                    let locked = Instant::now();
                                    (state.doc.encode_state().map_err(|e| format!("encode: {}", e.code()))?, state.seq, locked)
                                };
                                let encoded_at = Instant::now();
                                let encoded = started.elapsed();
                                let bytes = state.len();
                                let compacted = store::compact(db, &big.id, seq, state, None)?;
                                let times =
                                    CompactionTimes { job_started: started, locked, encoded: encoded_at, committed: Instant::now() };
                                Ok((
                                    format!(
                                        "state {} bytes; encode {}; commit {}; pruned {} rows; log rows after {}",
                                        bytes,
                                        ms_of(encoded),
                                        ms_of(started.elapsed() - encoded),
                                        compacted.pruned_rows,
                                        compacted.log_rows_after
                                    ),
                                    times,
                                ))
                            })();
                            let _ = done.send(result);
                        });
                        sender.send(Job::Run(job)).map_err(|_| "the writer task is gone")?;
                        answer.recv().map_err(|_| "the compaction did not answer".to_string())?.map(Some)
                    })
                    .map_err(|e| format!("start the compaction: {}", e.kind()))?,
            )
        }
        None => None,
    };
    let (mut all, mut all_tick, mut lock_waits, mut top) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut sent, mut update_bytes, mut errors, mut arrivals) = (0, 0, Vec::new(), Vec::new());
    for handle in typists {
        let typed = handle.join().map_err(|_| "a typing task panicked")?;
        all.extend(typed.latencies);
        all_tick.extend(typed.tick_latencies);
        lock_waits.extend(typed.lock_waits);
        top.extend(typed.top);
        arrivals.extend(typed.arrivals);
        sent += typed.sent;
        update_bytes += typed.update_bytes;
        errors.extend(typed.errors);
    }
    rss.push(("100 rooms after the load".to_string(), report::rss_text()));
    let (mut row_results, mut row_writes) = (Vec::new(), Vec::new());
    for handle in writers {
        let out = handle.join().map_err(|_| "a row writer panicked")?;
        errors.extend(out.errors);
        row_results.push((Stats::of(&out.latencies), out.sent, out.row_bytes));
        row_writes.extend(out.writes);
    }
    let (compaction, compaction_times) = match compaction {
        Some(handle) => match handle.join().map_err(|_| "the compaction task panicked")? {
            Ok(Some((text, times))) => (Some(text), Some(times)),
            Ok(None) => (Some("not run: the load ended early (WAL cut) before the compaction time".to_string()), None),
            Err(e) => (Some(format!("ERROR {e}")), None),
        },
        None => (None, None),
    };
    stop.store(true, Ordering::Release);
    let (wal_samples, cut_at) = wal_sampler.join().map_err(|_| "the WAL sampler panicked")?;
    let cut_line = cut_at.map(|(at, bytes)| {
        let from = at.checked_duration_since(measure_from).map_or_else(
            || format!("-{:.1} s", measure_from.duration_since(at).as_secs_f64()),
            |d| format!("{:.1} s", d.as_secs_f64()),
        );
        format!(
            "the WAL file passed {} at {from} from the window start ({}): the typing and row writes ended there, so the measured window is shorter; a compaction not yet run did not run",
            mib(WAL_CUT),
            mib(bytes)
        )
    });
    let record = sampler.stop()?;
    let writer_stats = writer.stop()?;
    let task_events = match checkpoint_task {
        Some(task) => task.stop()?,
        None => Vec::new(),
    };
    let mut wal_events = store::wal_events();
    let writer_checkpoints = wal_events.checkpoints.len();
    let task_checkpoints = task_events.len();
    let checkpoint_lines = checkpoint_listing(measure_from, &wal_events.checkpoints, &task_events);
    arrivals.sort_by_key(|(at, _)| *at);
    let (restart_lines, restart_append_max) = restart_listing(measure_from, &task_events, &writer_stats.log, &row_writes, &arrivals);
    drop(arrivals);
    wal_events.checkpoints.extend(task_events);
    wal_events.checkpoints.sort_by_key(|c| c.started);
    let wal_frames_max = wal_events.largest_pages;
    let checkpointer = match (config.controlled, config.restart_frames) {
        (false, _) => "hook on the writer connection, the same work as SQLite's auto-checkpoint".to_string(),
        (true, None) => {
            "the checkpoint task on its own connection, PASSIVE, asked by the writer's WAL hook; the writer's auto-checkpoint is off"
                .to_string()
        }
        (true, Some(frames)) => format!(
            "the checkpoint task on its own connection, PASSIVE, and RESTART from {frames} frames, asked by the writer's WAL hook; the writer's auto-checkpoint is off"
        ),
    };
    let stall_text = Timeline {
        origin: measure_from,
        transactions: &writer_stats.log,
        appends: &top,
        lock_waits: &Stats::of(&lock_waits),
        rows: &row_writes,
        wal_events: &wal_events,
        autocheckpoint: if config.controlled { CONTROLLED_FRAMES } else { autocheckpoint },
        checkpointer: &checkpointer,
        compaction: compaction_times,
        wal: &wal_samples,
        samples: &record.samples,
    }
    .text();
    synchronous.push(("after the load".to_string(), store::synchronous(&db)?));
    autocheckpoint_reads
        .push(("after the load (SQLite gives 0 while the spike's WAL hook is on the connection)".to_string(), store::autocheckpoint(&db)?));
    let mut checks = Vec::new();
    if config.controlled {
        if autocheckpoint_reads.iter().any(|(_, v)| *v != 0) {
            checks.push(format!("wal_autocheckpoint is not 0: {autocheckpoint_reads:?}"));
        }
        if writer_checkpoints > 0 {
            checks.push(format!("the writer's commits ran {writer_checkpoints} checkpoints with the auto-checkpoint off"));
        }
    }
    for room in &rooms {
        let state = store::read_document(&db, &room.id)?.ok_or("no data: a room's document row is gone")?;
        checks.extend(state.problems());
        if state.seq != room.lock()?.seq {
            checks.push("a room's seq differs from the database".into());
        }
    }
    if let Some(big) = &big {
        let state = store::read_document(&db, &big.id)?.ok_or("no data: the big document row is gone")?;
        checks.extend(state.problems());
    }
    if compaction.as_deref().is_some_and(|c| c.starts_with("ERROR")) {
        checks.push("the compaction failed".into());
    }
    db.close().map_err(|e| format!("close: {e}"))?;
    let mut row_results = row_results.into_iter();
    Ok(LoadRun {
        appends: Stats::of(&all),
        appends_tick: Stats::of(&all_tick),
        commits: Stats::of(&writer_stats.commit_micros),
        record,
        sent,
        update_bytes,
        errors,
        rows: row_results.next(),
        search: row_results.next(),
        wal_max: wal_samples.iter().map(|(_, bytes)| *bytes).max().unwrap_or(0),
        wal_samples: wal_samples.into_iter().map(|(_, bytes)| bytes).collect(),
        stalls: stall_text,
        rss,
        compaction,
        writer: writer_stats,
        synchronous,
        checks,
        autocheckpoint: autocheckpoint_reads,
        writer_checkpoints,
        task_checkpoints,
        checkpoint_lines,
        wal_frames_max,
        wal_frames_bytes: 32 + wal_frames_max * (page_size + 24),
        cut: cut_line,
        restart_lines,
        restart_append_max,
    })
}

pub(crate) fn describe(label: &str, run: &LoadRun) -> String {
    let mut text = format!("#### {label}\n\n");
    let mean_update = run.update_bytes.checked_div(run.sent).unwrap_or(0);
    text.push_str(&format!(
        "- Appends, from the arrival at the queue: {} (sent {}, mean update {mean_update} bytes)\n",
        run.appends.line(),
        run.sent
    ));
    text.push_str(&format!("- Appends, from the scheduled tick (also the late wake-up of the thread): {}\n", run.appends_tick.line()));
    text.push_str(&format!("- Writer append transaction (commit) time: {}\n", run.commits.line()));
    text.push_str(&format!("- {}\n", run.record.line()));
    text.push_str(&format!(
        "- Yjs writer: {} transactions, {} batches, largest transaction {} batches, failed transactions {}; longest append transaction {}, transactions over 50 ms {}\n",
        run.writer.transactions,
        run.writer.batches,
        run.writer.largest_transaction,
        run.writer.failed_transactions,
        ms_of(run.writer.longest_transaction),
        run.writer.transactions_over_50_ms
    ));
    if let Some((stats, count, bytes)) = &run.rows {
        text.push_str(&format!(
            "- Row writes (`Database::write`, plain collection, row about {bytes} bytes): sent {count}; {}\n",
            stats.line()
        ));
    }
    if let Some((stats, count, bytes)) = &run.search {
        text.push_str(&format!(
            "- Search writes (collection with a search index, row about {bytes} bytes): sent {count}; {}\n",
            stats.line()
        ));
    }
    if let Some(compaction) = &run.compaction {
        text.push_str(&format!("- Compaction of the 17 MB room: {compaction}\n"));
    }
    let samples: Vec<String> = run.wal_samples.iter().map(|b| format!("{:.1}", *b as f64 / 1_048_576.0)).collect();
    text.push_str(&format!("- WAL largest {} ; each second (MiB): {}\n", mib(run.wal_max), samples.join(" ")));
    if let Some(cut) = &run.cut {
        text.push_str(&format!("- LOAD ENDED EARLY: {cut}\n"));
    }
    for (label, value) in &run.rss {
        text.push_str(&format!("- Resident memory, {label}: {value}\n"));
    }
    for (label, value) in &run.synchronous {
        text.push_str(&format!("- PRAGMA synchronous {label}: {value}\n"));
    }
    if !run.errors.is_empty() {
        text.push_str(&format!("- Errors: {}\n", run.errors.join("; ")));
    }
    if !run.checks.is_empty() {
        text.push_str(&format!("- FAILED CHECKS: {}\n", run.checks.join("; ")));
    }
    text.push_str(&run.stalls);
    text.push('\n');
    text
}

fn s4<E: RoomEngine>(runs: &[u32]) -> Result<(), String> {
    let part = part_name(E::NAME, "runs", runs);
    machine_load::require_idle(&format!("s4 {part}"))?;
    let scratch = Scratch::new(&format!("s4-{part}"))?;
    let mut text = report::part_header("S4", &part, scratch.path());
    let big = workbook_state(WORKBOOK_CELLS);
    let (warm, window) =
        (report::window(Duration::from_secs(10), Duration::from_secs(1)), report::window(Duration::from_secs(120), Duration::from_secs(4)));
    text.push_str(&format!(
        "100 rooms typing ({BATCH_INTERVAL:?} per batch per room), rows each {ROW_INTERVAL:?}, search rows each {SEARCH_INTERVAL:?}, 17 MB room {} bytes, {warm:?} warm-up, {window:?} measured. Latency from the arrival at the queue to the commit return.\n\n",
        big.len()
    ));
    let config = LoadConfig { warm, window, rows: true, big: Some(big), full: false, controlled: false, restart_frames: None };
    let (mut worst_p99, mut wal_max, mut failed, mut records) = (0_u64, 0_u64, Vec::new(), Vec::new());
    for run in runs {
        let dir = scratch.fresh(&format!("run-{run}"))?.join("db");
        let result = load_run::<E>(&dir, &config)?;
        text.push_str(&describe(&format!("run {run}"), &result));
        worst_p99 = worst_p99.max(result.appends.p99);
        wal_max = wal_max.max(result.wal_max);
        if !result.checks.is_empty() || !result.errors.is_empty() || result.appends.count == 0 {
            failed.push(format!("run {run}"));
        }
        let numbers = format!("run {run}: {} / {} (commit p99 {})", ms(result.appends.p99), ms(result.appends.max), ms(result.commits.p99));
        text.push_str(&report::verdict(
            "S4 p99 / max append latency per run",
            E::NAME,
            &machine_load::gate(&[&result.record], &numbers, &numbers),
        ));
        text.push_str(&format!(
            "{S4_RUN}{}\t{}\t{run}\t{}\t{}\t{}\t{}\t{}\n",
            report::machine_kind(),
            E::NAME,
            result.appends.p99,
            result.appends.max,
            result.wal_max,
            u8::from(result.record.not_valid().is_none()),
            result.checks.len() + result.errors.len() + usize::from(result.appends.count == 0)
        ));
        records.push(result.record);
    }
    let numbers = format!("worst p99 {}; WAL max {}", ms(worst_p99), mib(wal_max));
    let verdict = if worst_p99 <= 100_000 && wal_max < ferrobase_data::DEFAULT_WAL_CEILING {
        format!("pass: worst p99 {} <= 100 ms; WAL max {} < 256 MiB", ms(worst_p99), mib(wal_max))
    } else {
        format!("FAIL: worst p99 {}; WAL max {}", ms(worst_p99), mib(wal_max))
    };
    let record_refs: Vec<&Record> = records.iter().collect();
    let value = if failed.is_empty() {
        machine_load::gate(&record_refs, &verdict, &numbers)
    } else {
        // A failed check is a fail of the result, whatever the load.
        format!("FAIL (checks or errors in {})", failed.join(", "))
    };
    // The overall row (all the runs of all the parts of an engine) is made by `yjs-2d3 report s4` from the `S4RUN` lines.
    text.push_str(&report::verdict(
        &format!("S4 runs {}: worst p99 <= 100 ms and WAL < 256 MiB", runs.iter().map(u32::to_string).collect::<Vec<_>>().join(",")),
        E::NAME,
        &value,
    ));
    report::write_part("s4", &part, &text)?;
    Ok(())
}

pub fn run_s4(engine: &str, runs: &[u32]) -> ExitCode {
    let result = match parse_engine(engine) {
        Some(name) if name == Yrs::NAME => s4::<Yrs>(runs),
        Some(_) => s4::<OctoLimited>(runs),
        None => Err(format!("unknown engine {engine}")),
    };
    finish("s4", result)
}

fn s6<E: RoomEngine>() -> Result<(), String> {
    machine_load::require_idle(&format!("s6 {}", E::NAME))?;
    let scratch = Scratch::new(&format!("s6-{}", E::NAME))?;
    let mut text = report::part_header("S6", E::NAME, scratch.path());
    text.push_str(
        "The S4 typing load alone (100 rooms, a batch each 20 ms each), 10 s warm-up, 60 s measured; NORMAL then FULL, twice. \
         On macOS SQLite's FULL calls fsync, which does not flush the disk's cache (F_FULLFSYNC does), so the Mac number \
         is not the cost of power-loss safety.\n\n",
    );
    let (mut normal, mut full, mut normal_commit, mut full_commit) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut failed, mut records) = (Vec::new(), Vec::new());
    let (warm, window) =
        (report::window(Duration::from_secs(10), Duration::from_secs(1)), report::window(Duration::from_secs(60), Duration::from_secs(3)));
    for round in 1..=rounds(2) {
        for with_full in [false, true] {
            let label = format!("{} round {round}", if with_full { "FULL" } else { "NORMAL" });
            let dir = scratch.fresh(&format!("{}-{round}", if with_full { "full" } else { "normal" }))?.join("db");
            let config = LoadConfig { warm, window, rows: false, big: None, full: with_full, controlled: false, restart_frames: None };
            let run = load_run::<E>(&dir, &config)?;
            text.push_str(&describe(&label, &run));
            let want = if with_full { 2 } else { 1 };
            let held = run.synchronous.iter().filter(|(l, _)| l != "at the open").all(|(_, v)| *v == want);
            if !held || !run.checks.is_empty() || !run.errors.is_empty() {
                failed.push(label.clone());
            }
            records.push(run.record.clone());
            if with_full {
                full.push(run.appends);
                full_commit.push(run.commits);
            } else {
                normal.push(run.appends);
                normal_commit.push(run.commits);
            }
        }
    }
    let mean = |runs: &[Stats], f: fn(&Stats) -> f64| runs.iter().map(f).sum::<f64>() / runs.len().max(1) as f64;
    let ratios = |what: &str, normal: &[Stats], full: &[Stats]| {
        let ratio = |f: fn(&Stats) -> f64| {
            let n = mean(normal, f);
            if n > 0.0 { format!("{:.2}", mean(full, f) / n) } else { "no data".into() }
        };
        format!(
            "{what} FULL/NORMAL: p50 x{}, p99 x{}, mean x{}, max x{} (means of the runs: NORMAL p50 {} p99 {}; FULL p50 {} p99 {})",
            ratio(|s| s.p50 as f64),
            ratio(|s| s.p99 as f64),
            ratio(|s| s.mean),
            ratio(|s| s.max as f64),
            ms(mean(normal, |s| s.p50 as f64) as u64),
            ms(mean(normal, |s| s.p99 as f64) as u64),
            ms(mean(full, |s| s.p50 as f64) as u64),
            ms(mean(full, |s| s.p99 as f64) as u64)
        )
    };
    let commit_line = ratios("Writer transaction (commit) time", &normal_commit, &full_commit);
    let latency_line = ratios("Append latency from the arrival", &normal, &full);
    if records.iter().all(|r| r.not_valid().is_none()) {
        text.push_str(&format!("{commit_line}\n\n{latency_line}\n\n"));
    } else {
        text.push_str("No FULL/NORMAL ratio: a run is not valid (R5).\n\n");
    }
    // A run that is not valid gives its means only, with no ratio.
    let numbers = format!(
        "commit p50 NORMAL {} FULL {}; latency from the arrival p50 NORMAL {} FULL {}",
        ms(mean(&normal_commit, |s| s.p50 as f64) as u64),
        ms(mean(&full_commit, |s| s.p50 as f64) as u64),
        ms(mean(&normal, |s| s.p50 as f64) as u64),
        ms(mean(&full, |s| s.p50 as f64) as u64)
    );
    let ratio_lines = format!("{commit_line}; {latency_line}");
    let record_refs: Vec<&Record> = records.iter().collect();
    let value = if failed.is_empty() {
        machine_load::gate(&record_refs, &format!("{ratio_lines} (a number for the owner)"), &numbers)
    } else {
        format!("FAIL (pragma not held, checks or errors in {})", failed.join(", "))
    };
    text.push_str(&report::verdict("S6 synchronous=FULL cost on the append path", E::NAME, &value));
    report::write_part("s6", E::NAME, &text)?;
    Ok(())
}

pub fn run_s6(engine: &str) -> ExitCode {
    let result = match parse_engine(engine) {
        Some(name) if name == Yrs::NAME => s6::<Yrs>(),
        Some(_) => s6::<OctoLimited>(),
        None => Err(format!("unknown engine {engine}")),
    };
    finish("s6", result)
}

// ---------------------------------------------------------------------------------------------------------------
// The result files

pub fn report(spike: &str) -> ExitCode {
    let checkpoint_intro = crate::checkpoint::intro();
    let intro = match spike {
        "s1" => {
            "# S1: crash recovery (spec section 20, row S1)\n\nPass when: each acknowledged update is in the reloaded document; no half compaction (the checkpoint and the prune are one transaction); the room loads; a trigger that did not finish runs again. Ruling 4: 1,000 self-kill points and 200 parent kills for each of the five operations. A kill is not a power loss: S1 proves nothing about `synchronous=NORMAL`.\n\nThe `notified` check: the list of pending triggers is the query `seq > notified_seq`, so \"the document is in the list\" holds by definition when `notified_seq < seq`; the real checks are `notified_seq` >= the acknowledged value and `notified_seq` <= `seq`.\n\nMutation check (row \"S1 mutation check\"): `yjs-2d3 s1 compact-split` runs `compact` with `store::compact_split_mutation`, a deliberate fault (the checkpoint and the prune in two transactions). S1 must find it; the row gives the count of runs that failed. On 2026-12-21, before this command existed, the same fault (made by hand in `store::compact`, then removed) failed 82 of 1,000 self-kill runs and 11 of 200 parent-kill runs (\"checkpoint row seq X but checkpoint_seq Y\")."
        }
        "s2" => {
            "# S2: backup restore and power loss (spec section 20, row S2; controller ruling: power loss)\n\nPass when: the restored database loads; clients merge their diffs with no loss of their own edits. Cases 2 and 3 test the fixed server client id (ruling 9, prep note E4): a difference is a fail of ruling 9 and goes to the owner at Task 4."
        }
        "s3" => {
            "# S3: an import under typing (spec section 20, row S3)\n\nPass when: no client append waits more than the batch window plus 50 ms beyond its baseline (here: the largest latency of the import runs is not more than the largest of the baseline runs plus 70 ms); `expectSeq` refuses a stale apply atomically.\n\nR5: a timed run with another build on the machine is not valid. The parts record the load each second (the load average and the other cargo/rustc processes); a run with another build process or a load average over half the cores is marked not valid, and its timed row gives no pass or fail. The Mac parts of 2026-12-21 (commit 4d390595) ran while other lanes built on the Mac and are not valid (R5: other builds ran); they also measured the latency from the scheduled tick, not from the arrival. Their numbers are information only. The valid S3 numbers come from the Linux machine. The refusal of the stale twin is a check of the result, not of time, so R5 does not change it.\n\nFrom Task 4c each Linux part is one round of one engine (`--round n`), run in turn (yrs 1, octo 1, yrs 2, ...); the row \"S3 largest append latency ... (linux, all parts)\" is made by `yjs-2d3 report s3` from the `S3RUN` lines of all the parts. The Linux parts of 2026-12-22 ran at commit 113375df with the patched engines (yrs with local changes 1-4, y-octo with spike patches (a) and (b)). The unpatched Linux parts of 2026-12-21 (commit 11de8418, the engines in blocks) stay in `parts/` as `unpatched-*.md`; `report` does not read them."
        }
        "s4" => {
            "# S4: writer latency under mixed load (spec section 20, row S4)\n\nPass when: p99 append latency <= 100 ms; the WAL size stays under the ceiling of `database.rs` (256 MiB).\n\nR5: a timed run with another build on the machine is not valid. The parts record the load each second; a run with another build process or a load average over half the cores is marked not valid, and its rows give no pass or fail. The Mac parts of 2026-12-21 (commit 4d390595) ran while other lanes built on the Mac and are not valid (R5: other builds ran); they also measured the latency from the scheduled tick, not from the arrival. Their numbers are information only. The valid numbers come from the Linux machine.\n\nNotes:\n- The WAL samples are the file size. With `journal_size_limit` = 256 MiB the file does not get smaller, so the samples are a high-water mark: they show the ceiling, not whether the checkpoints keep up.\n- The WAL never comes near the ceiling here, so S4 does not test that a Yjs-only commit does not start the stop round (checklist row 20): not tested.\n- The resident memory: the 100 rooms hold empty documents, so \"100 rooms\" does not measure risk 7 for large documents; only the one 17 MB room shows the size of a large room. \"database open, 0 rooms\" is a clean value in each Linux run (each run is its own process, `--run n`), but only in run 1 of a Mac `runs-123` part (runs 2 and 3 are in the same process).\n- The typing batch is about 200 bytes from the commit after 4d390595 (189 bytes before).\n- From Task 4c each Linux part is one run of one engine (`--run n`), run in turn; the row \"S4 worst p99 ... (linux, all parts)\" is made by `yjs-2d3 report s4` from the `S4RUN` lines. Each run has a stall analysis: the phases of each writer transaction, the WAL checkpoints (timed by a WAL hook that does SQLite's own auto-checkpoint), the compaction, the largest stalls with what ran then, and /proc/pressure each second.\n- The Linux parts of 2026-12-22 ran at commit 113375df with the patched engines (yrs with local changes 1-4, y-octo with spike patches (a) and (b)). The unpatched Linux parts of 2026-12-21 (commit 11de8418, the engines in blocks, no stall analysis) stay in `parts/` as `unpatched-*.md`; `report` does not read them."
        }
        "s3-slices" => crate::slices::INTRO,
        "s4-checkpoint" => checkpoint_intro.as_str(),
        "s6" => {
            "# S6: the cost of synchronous=FULL on the append path (spec section 20, row S6)\n\nPass when: a number for the owner; no change unless the owner decides. On macOS SQLite `FULL` uses `fsync`, which does not flush the disk cache: the Mac number is not the cost of power-loss safety. The ratio is computed from the time of each writer transaction (the commit), and also from the append latency from the arrival.\n\nR5: a timed run with another build on the machine is not valid. The parts record the load each second; a run with another build process or a load average over half the cores is marked not valid, and its row gives no ratio. The Mac parts of 2026-12-21 (commit 4d390595) ran while other lanes built on the Mac and are not valid (R5: other builds ran); they also had only the latency from the scheduled tick, which hides the commit time under the late wake-up of the threads. They give no usable ratio. The valid numbers come from the Linux machine."
        }
        _ => {
            eprintln!("report: unknown spike {spike}");
            return ExitCode::from(2);
        }
    };
    let summarize = |texts: &[String]| match spike {
        "s3" | "s4" => overall(spike, texts),
        "s3-slices" => crate::slices::overall(texts),
        "s4-checkpoint" => crate::checkpoint::overall(texts),
        _ => Vec::new(),
    };
    match report::assemble(spike, intro, summarize) {
        Ok(path) => {
            println!("{}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("report: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::overall;

    fn s3_line(engine: &str, round: u32, base: u64, import: u64, valid: u8, checks: u64) -> String {
        format!("x\nS3RUN\tlinux\t{engine}\t{round}\t{base}\t{import}\t30000\t30000\t{valid}\t{checks}\n")
    }

    #[test]
    fn s3_overall_takes_the_largest_of_all_rounds_per_engine() {
        let texts = vec![
            s3_line("yrs", 1, 10_000, 50_000, 1, 0),
            s3_line("octo", 1, 10_000, 20_000, 1, 0),
            s3_line("yrs", 2, 20_000, 95_000, 1, 0),
            s3_line("octo", 2, 10_000, 20_000, 1, 0),
            s3_line("yrs", 3, 15_000, 30_000, 1, 0),
            s3_line("octo", 3, 10_000, 20_000, 1, 0),
        ];
        let rows = overall("s3", &texts);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("\tocto\tpass"), "{rows:?}");
        // yrs: import max 95 ms > baseline max 20 ms + 70 ms, although round 2 alone would pass against round 1's.
        assert!(rows[1].contains("\tyrs\tFAIL (rounds 1,2,3: import max 95.000 ms, baseline max 20.000 ms"), "{rows:?}");
    }

    #[test]
    fn an_incomplete_set_of_rounds_gives_no_data() {
        let one = overall("s3", &[s3_line("yrs", 1, 10_000, 20_000, 1, 0)]);
        assert!(one[0].contains("\tyrs\tno data (incomplete: need 1,2,3 once each, have 1)"), "{one:?}");
        let twice = overall("s3", &[1, 1, 2, 3].map(|r| s3_line("yrs", r, 10_000, 20_000, 1, 0)));
        assert!(twice[0].contains("no data (incomplete: need 1,2,3 once each, have 1,1,2,3)"), "{twice:?}");
    }

    #[test]
    fn an_invalid_round_gives_no_verdict_and_a_failed_check_fails() {
        let invalid = overall("s3", &[1, 2, 3].map(|r| s3_line("yrs", r, 10_000, 20_000, u8::from(r != 2), 0)));
        assert!(invalid[0].contains("\tyrs\tnot valid (R5: 1 of 3 runs)"), "{invalid:?}");
        let failed = overall("s3", &[s3_line("yrs", 1, 10_000, 20_000, 0, 2)]);
        assert!(failed[0].contains("\tyrs\tFAIL (failed checks or errors: 2)"), "{failed:?}");
    }

    #[test]
    fn s4_overall_takes_the_worst_p99_and_wal() {
        let texts = vec![
            "S4RUN\tlinux\tyrs\t1\t40000\t300000\t1000\t1\t0\n".to_string(),
            "S4RUN\tlinux\tyrs\t2\t120000\t600000\t2000\t1\t0\n".to_string(),
            "S4RUN\tlinux\tyrs\t3\t50000\t300000\t1000\t1\t0\n".to_string(),
        ];
        let rows = overall("s4", &texts);
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].starts_with(
                "VERDICT\tS4 worst p99 <= 100 ms and WAL < 256 MiB (linux, all parts)\tyrs\tFAIL (runs 1,2,3: worst p99 120.000 ms"
            ),
            "{rows:?}"
        );
    }
}
