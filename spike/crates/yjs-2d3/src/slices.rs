//! Task 4g (ruling 29): S3 again, with the import in smaller slices, on y-octo with the production limits
//! (`octo-prod`).
//!
//! The workload is S3's (`load.rs`): the 17 MB workbook state in one room, 10 typing tasks, one import of 15,000 cells
//! (about 5 MB) at 20 s into the measured window, the latency from the arrival at the queue to the return of the
//! commit. The one change is the import: the same content as k Yjs transactions of one import client, so k updates
//! (slices), each at most the slice size. Each slice is its own append: under the room lock, the apply of the slice and
//! its send to the writer; after the lock, its commit. The lock is free between two slices, so typing batches go
//! between them. The full-state read (one encode) stays under the lock of the first slice, before its apply. The first
//! slice has `expect_seq` (the `If-Match` check of spec 16.4); the later slices have none, because the typing appends
//! move the document sequence. After the last commit, the stale twin of S3 goes straight to the writer with the first
//! slice's `expect_seq` and must be refused with no row.
//!
//! Arms, in turn in each round, after the round's baseline run (no import): the control (the import as one update, as
//! S3), slices of 1 MiB, slices of 256 KiB (`yjs.maxUpdateBytes`). One round is one process (`--round n`), so each round
//! has its own baseline in a new process. A timed round starts only with no other build and a load average of at most
//! 12.0 (`YJS_2D3_REQUIRE_IDLE=1`).
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use ferrobase_data::Schema;

use crate::client::{MapClient, keys_of};
use crate::engine::{Engine, OctoProd};
use crate::load::{
    BATCH_INTERVAL, IMPORT_CELLS, S3_DOC, S3_TYPISTS, WORKBOOK_CELLS, cell_key, cell_text, finish, import_update, open_spike_db, part_name,
    s3_import_at, s3_warm, s3_window, typing, workbook_state,
};
use crate::machine_load::{self, Record, Sampler};
use crate::report::{self, Stats, mib, micros, ms, ms_of};
use crate::room::{Job, Room, RoomEngine, WriterStats, YjsWriter, submit_raw};
use crate::scratch::Scratch;
use crate::store::{self, Appended, Batch};

/// The largest 1-minute load average at the start of a timed round (Task 4g, ruling 6).
const START_LOAD_MAX: f64 = 12.0;
/// The bound of today: the batch window (20 ms) plus 50 ms beyond the baseline.
const BOUND_MICROS: u64 = 70_000;
/// The prefix of the line that gives the numbers of one arm of one round to `report s3-slices`:
/// `S3SLICESRUN\t<machine>\t<engine>\t<arm>\t<round>\t<baseline max>\t<import max>\t<baseline count>\t<import count>\t
/// <slices>\t<largest lock held>\t<largest commit of one slice>\t<total import time>\t<slice-1 encode>\t<valid>\t
/// <failed checks of the arm>\t<failed checks of the round's baseline>` (microseconds; valid 0 or 1). The baseline's
/// checks have their own field, so a failed baseline is counted once, not once for each arm.
const SLICES_RUN: &str = "S3SLICESRUN\t";
/// The numbers after the machine, the engine and the arm in a `S3SLICESRUN` line.
const SLICES_RUN_NUMBERS: usize = 13;

/// One arm: its name and its slice size (`None`: the import as one update, as S3).
#[derive(Clone, Copy)]
struct Arm {
    name: &'static str,
    slice_bytes: Option<usize>,
}

const ARMS: [Arm; 3] = [
    Arm { name: "control", slice_bytes: None },
    Arm { name: "1mib", slice_bytes: Some(1_048_576) },
    Arm { name: "256kib", slice_bytes: Some(262_144) },
];

/// The arm order of a round (review I1: a warm process helps the later arms, so each arm is first in one round):
/// round 1 control, 1mib, 256kib; round 2 1mib, 256kib, control; round 3 256kib, control, 1mib.
fn arm_order(round: u32) -> [usize; 3] {
    let first = usize::try_from(round.saturating_sub(1)).unwrap_or(0) % ARMS.len();
    [first, (first + 1) % ARMS.len(), (first + 2) % ARMS.len()]
}

/// The import of `count` cells from `first` (the text of `salt`) by client `client`, as Yjs transactions whose updates
/// are each at most `limit` bytes. `whole_len` (the size of the same import as one update) gives the first guess of the
/// cells per transaction; when a slice is over `limit`, the slices are made again with 10% fewer cells.
fn slices_of(
    base: &[u8],
    whole_len: usize,
    (client, first, count, salt): (u64, usize, usize, &str),
    limit: usize,
) -> Result<Vec<Vec<u8>>, String> {
    let per_cell = whole_len.div_ceil(count.max(1)).max(1);
    let mut cells = (limit * 9 / 10 / per_cell).max(1);
    for _ in 0..30 {
        let doc = MapClient::new(client);
        doc.apply(base)?;
        let mut slices = Vec::new();
        let mut at = first;
        while at < first + count {
            let n = cells.min(first + count - at);
            slices.push(doc.set_many("cells", (at..at + n).map(|i| (cell_key(i), cell_text(i, salt)))));
            at += n;
        }
        if slices.iter().all(|s| s.len() <= limit) {
            return Ok(slices);
        }
        if cells == 1 {
            break;
        }
        cells = (cells * 9 / 10).max(1);
    }
    Err(format!("no slicing gives updates of at most {limit} bytes"))
}

/// One slice of an import.
struct SliceTimes {
    bytes: usize,
    lock_wait: Duration,
    apply: Duration,
    lock_held: Duration,
    /// From the release of the room lock to the return of the slice's commit.
    commit: Duration,
    result: Appended,
}

struct SlicedImport {
    /// The full-state read under the lock of the first slice.
    encode: Duration,
    state_bytes: usize,
    slices: Vec<SliceTimes>,
    /// From the first slice's arrival (before its lock) to the return of the last slice's commit.
    total: Duration,
    twin: Appended,
    twin_time: Duration,
}

/// The import task, at `at`: for each slice, under the room lock, the apply and the send (the first slice also reads
/// the full state first and sends with `expect_seq`); after the lock, the wait for its commit. A slice that does not
/// commit stops the import: the slices before it stay in the document. Then the stale twin straight to the writer.
fn sliced_import<E: Engine>(
    room: &Room<E>,
    writer: &mpsc::Sender<Job>,
    slices: Vec<Vec<u8>>,
    twin: Vec<u8>,
    at: Instant,
) -> Result<SlicedImport, String> {
    let now = Instant::now();
    if at > now {
        std::thread::sleep(at - now);
    }
    let arrived = Instant::now();
    let (mut encode, mut state_bytes, mut first_expect, mut times) = (Duration::ZERO, 0, None, Vec::new());
    for slice in slices {
        let asked = Instant::now();
        let mut state = room.lock()?;
        let locked = Instant::now();
        let expect = if first_expect.is_none() {
            state_bytes = state.doc.encode_state().map_err(|e| format!("encode: {}", e.code()))?.len();
            encode = locked.elapsed();
            first_expect = Some(state.seq);
            Some(state.seq)
        } else {
            None
        };
        let apply_started = Instant::now();
        state.doc.apply(&slice).map_err(|e| format!("slice apply: {}", e.code()))?;
        let apply = apply_started.elapsed();
        state.seq += 1;
        let bytes = slice.len();
        let (reply, answer) = mpsc::channel();
        writer
            .send(Job::Append(Batch { document: room.id.clone(), data: slice, expect_seq: expect }, reply, Instant::now()))
            .map_err(|_| "the writer task is gone")?;
        drop(state);
        let released = Instant::now();
        let result = answer.recv().map_err(|_| "the writer task dropped a slice")??;
        let committed = Instant::now();
        let stop = !matches!(result, Appended::Committed(_));
        times.push(SliceTimes {
            bytes,
            lock_wait: locked - asked,
            apply,
            lock_held: released - locked,
            commit: committed - released,
            result,
        });
        if stop {
            break;
        }
    }
    let total = arrived.elapsed();
    let expect = first_expect.ok_or("the import has no slice")?;
    let twin_started = Instant::now();
    let twin = submit_raw(writer, Batch { document: room.id.clone(), data: twin, expect_seq: Some(expect) })?;
    Ok(SlicedImport { encode, state_bytes, slices: times, total, twin, twin_time: twin_started.elapsed() })
}

struct SlicedRun {
    stats: Stats,
    tick: Stats,
    commits: Stats,
    record: Record,
    sent: u64,
    errors: Vec<String>,
    import: Option<SlicedImport>,
    writer: WriterStats,
    checks: Vec<String>,
}

/// One run of S3 with the import as `updates` (the slices and the twin), or a baseline run with `None`.
fn sliced_run<E: RoomEngine>(
    scratch: &Scratch,
    base: &[u8],
    updates: Option<(&[Vec<u8>], &[u8])>,
    label: &str,
) -> Result<SlicedRun, String> {
    let dir = scratch.fresh(label)?.join("db");
    let db = open_spike_db(&dir, Schema::default())?;
    store::create_tables(&db)?;
    store::create_document(&db, S3_DOC, "r1")?;
    store::compact(&db, S3_DOC, 0, base.to_vec(), None)?;
    let doc = E::load(Some(base), &[]).map_err(|e| format!("load: {}", e.code()))?;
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
            ferrobase_spawn::thread("s3s-typing")
                .spawn(move || typing(&room, &sender, 1000 + t, start + offset, measure_from, end))
                .map_err(|e| format!("start a typing task: {}", e.kind()))?,
        );
    }
    let import_handle = match updates {
        Some((slices, twin)) => {
            let (room, sender, slices, twin) = (room.clone(), writer.sender(), slices.to_vec(), twin.to_vec());
            Some(
                ferrobase_spawn::thread("s3s-import")
                    .spawn(move || sliced_import(&room, &sender, slices, twin, measure_from + s3_import_at()))
                    .map_err(|e| format!("start the import task: {}", e.kind()))?,
            )
        }
        None => None,
    };
    let (mut all, mut all_tick, mut sent, mut errors) = (Vec::new(), Vec::new(), 0, Vec::new());
    for handle in handles {
        let typed = handle.join().map_err(|_| "a typing task panicked")?;
        all.extend(typed.latencies);
        all_tick.extend(typed.tick_latencies);
        sent += typed.sent;
        errors.extend(typed.errors);
    }
    let import = match import_handle {
        Some(handle) => Some(handle.join().map_err(|_| "the import task panicked")??),
        None => None,
    };
    let record = sampler.stop()?;
    let writer_stats = writer.stop()?;
    let mut checks = Vec::new();
    let state = store::read_document(&db, S3_DOC)?.ok_or("no data: the document row is gone")?;
    checks.extend(state.problems());
    let room_seq = room.lock()?.seq;
    if state.seq != room_seq {
        checks.push(format!("database seq {} but room seq {room_seq}", state.seq));
    }
    if let (Some(import), Some((slices, _))) = (&import, updates) {
        if import.slices.len() != slices.len() || import.slices.iter().any(|s| !matches!(s.result, Appended::Committed(_))) {
            let results: Vec<String> = import.slices.iter().map(|s| format!("{:?}", s.result)).collect();
            checks.push(format!(
                "not every slice committed: {} of {} sent, results {}",
                import.slices.len(),
                slices.len(),
                results.join(", ")
            ));
        }
        if !matches!(import.twin, Appended::Stale(_)) {
            checks.push(format!("the stale twin gave {:?}", import.twin));
        }
        let reloaded = E::load(state.checkpoint.as_ref().map(|(_, s)| s.as_slice()), &state.log_bytes_only())
            .map_err(|e| format!("reload: {}", e.code()))?;
        let cells = reloaded.map_of("cells").map_err(|e| e.code().to_string())?;
        let holds = |i: usize, salt: &str| cells.get(cell_key(i)).and_then(serde_json::Value::as_str) == Some(cell_text(i, salt).as_str());
        // Every cell (review M1): the import's cells hold the import, the other cells the base (not the twin).
        let not_imported = (0..IMPORT_CELLS).filter(|&i| !holds(i, "import")).count();
        if not_imported > 0 {
            checks.push(format!("the reloaded document does not hold the whole import: {not_imported} of {IMPORT_CELLS} cells differ"));
        }
        let not_base = (IMPORT_CELLS..WORKBOOK_CELLS).filter(|&i| !holds(i, "base")).count();
        if not_base > 0 {
            checks.push(format!("the reloaded document holds the stale twin or lost the base: {not_base} cells differ"));
        }
        if keys_of(&cells).len() != WORKBOOK_CELLS {
            checks.push("the reloaded document has another count of cells".into());
        }
    }
    db.close().map_err(|e| format!("close: {e}"))?;
    Ok(SlicedRun {
        stats: Stats::of(&all),
        tick: Stats::of(&all_tick),
        commits: Stats::of(&writer_stats.commit_micros),
        record,
        sent,
        errors,
        import,
        writer: writer_stats,
        checks,
    })
}

fn table_row(label: &str, run: &SlicedRun) -> String {
    format!(
        "| {label} | {} | {} | {} | {} | {} | {} / {} / {} | {} | {} | {} / {} / {} | {} | {} |\n",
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
        if run.record.not_valid().is_some() { "NOT VALID" } else { "valid" }
    )
}

/// The largest of `f` over the slices, as microseconds.
fn largest(import: &SlicedImport, f: fn(&SliceTimes) -> Duration) -> u64 {
    import.slices.iter().map(|s| micros(f(s))).max().unwrap_or(0)
}

fn import_line(label: &str, import: &SlicedImport) -> String {
    let first = import.slices.first();
    format!(
        "- {label}: slices {} (largest {} bytes); slice 1: lock wait {}, state read (encode) {} ({} bytes), apply {}; largest lock held {}; largest apply {}; largest lock wait {}; largest commit of one slice {}; total import time (first arrival to last commit) {}; results {}; stale twin {:?} in {}",
        import.slices.len(),
        import.slices.iter().map(|s| s.bytes).max().unwrap_or(0),
        first.map_or_else(|| "-".to_string(), |s| ms_of(s.lock_wait)),
        ms_of(import.encode),
        import.state_bytes,
        first.map_or_else(|| "-".to_string(), |s| ms_of(s.apply)),
        ms(largest(import, |s| s.lock_held)),
        ms(largest(import, |s| s.apply)),
        ms(largest(import, |s| s.lock_wait)),
        ms(largest(import, |s| s.commit)),
        ms_of(import.total),
        if import.slices.iter().all(|s| matches!(s.result, Appended::Committed(_))) {
            "all committed".to_string()
        } else {
            import.slices.iter().map(|s| format!("{:?}", s.result)).collect::<Vec<_>>().join(", ")
        },
        import.twin,
        ms_of(import.twin_time)
    )
}

fn s3_slices<E: RoomEngine>(rounds: &[u32]) -> Result<(), String> {
    let part = part_name(E::NAME, "round", rounds);
    // Review I2, M2: a timed round runs only on Linux and always passes the start gate; only `--smoke` runs elsewhere.
    if !report::smoke() {
        if report::machine_kind() != "linux" {
            return Err(format!("refused: a timed round of s3-slices {part} runs only on Linux (use --smoke here)"));
        }
        machine_load::require_start(&format!("s3-slices {part}"), START_LOAD_MAX)?;
    }
    let scratch = Scratch::new(&format!("s3-slices-{part}"))?;
    let mut text = report::part_header("S3 slices", &part, scratch.path());
    let started = Instant::now();
    let base = workbook_state(WORKBOOK_CELLS);
    let whole = import_update(&base, 88, 0, IMPORT_CELLS, "import")?;
    let twin = import_update(&base, 89, IMPORT_CELLS, IMPORT_CELLS, "twin")?;
    let mut arms: Vec<(Arm, Vec<Vec<u8>>)> = Vec::new();
    for arm in ARMS {
        let slices = match arm.slice_bytes {
            None => vec![whole.clone()],
            Some(limit) => slices_of(&base, whole.len(), (88, 0, IMPORT_CELLS, "import"), limit)?,
        };
        arms.push((arm, slices));
    }
    text.push_str(&format!(
        "Engine {} (the production `ReadLimits`). State: {} bytes ({}); import {} cells, as one update {} bytes ({}); twin {} bytes.\n",
        E::NAME,
        base.len(),
        mib(base.len() as u64),
        IMPORT_CELLS,
        whole.len(),
        mib(whole.len() as u64),
        twin.len()
    ));
    for (arm, slices) in &arms {
        let sizes: Vec<usize> = slices.iter().map(Vec::len).collect();
        text.push_str(&format!(
            "- arm {}: {} slices, largest {} bytes, smallest {} bytes, total {} bytes\n",
            arm.name,
            slices.len(),
            sizes.iter().max().unwrap_or(&0),
            sizes.iter().min().unwrap_or(&0),
            sizes.iter().sum::<usize>()
        ));
    }
    text.push_str(&format!("Made in {}.\n\n", ms_of(started.elapsed())));
    text.push_str(
        "A sliced import is no longer one atomic append: an import that fails after its first slice leaves the slices before the failure in the document.\n\n\
         Latency from the arrival at the queue (the call of `Room::send`) to the commit return; \"tick max\" is from the scheduled tick; \"commit\" is the time of each writer transaction.\n\n\
         | run | appends measured | p50 | p99 | max | tick max | commit p50 / p99 / max | sent | errors | writer transactions / batches / largest | over 50 ms | machine load |\n|---|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    let (mut detail, mut round_lines, mut load_lines, mut run_lines, mut verdicts) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut all_checks, mut order_lines) = (Vec::new(), Vec::new());
    for &round in rounds {
        let label = format!("baseline-{round}");
        let baseline = sliced_run::<E>(&scratch, &base, None, &label)?;
        text.push_str(&table_row(&label, &baseline));
        load_lines.push(format!("- {label}: {}", baseline.record.line()));
        let base_failed = baseline.checks.len() + baseline.errors.len();
        all_checks.extend(baseline.checks.iter().chain(baseline.errors.iter()).map(|c| format!("{label}: {c}")));
        let order = arm_order(round);
        let names: Vec<&str> = order.iter().map(|&i| arms[i].0.name).collect();
        let mut encodes = Vec::new();
        for (arm, slices) in order.iter().map(|&i| &arms[i]) {
            let label = format!("{}-{round}", arm.name);
            let run = sliced_run::<E>(&scratch, &base, Some((slices, &twin)), &label)?;
            text.push_str(&table_row(&label, &run));
            load_lines.push(format!("- {label}: {}", run.record.line()));
            let checks: Vec<String> = run.checks.iter().chain(run.errors.iter()).map(|c| format!("{label}: {c}")).collect();
            all_checks.extend(checks.iter().cloned());
            let import = run.import.as_ref().ok_or("an import run has no import")?;
            detail.push(import_line(&label, import));
            encodes.push(format!("{} {}", arm.name, ms_of(import.encode)));
            let bound = baseline.stats.max + BOUND_MICROS;
            round_lines.push(format!(
                "- round {round}, arm {}: import max {} {} its baseline max {} + 70 ms",
                arm.name,
                ms(run.stats.max),
                if run.stats.max <= bound { "<=" } else { ">" },
                ms(baseline.stats.max)
            ));
            let valid = baseline.record.not_valid().is_none() && run.record.not_valid().is_none();
            let failed = base_failed + checks.len();
            run_lines.push(format!(
                "{SLICES_RUN}{}\t{}\t{}\t{round}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{base_failed}",
                report::machine_kind(),
                E::NAME,
                arm.name,
                baseline.stats.max,
                run.stats.max,
                baseline.stats.count,
                run.stats.count,
                import.slices.len(),
                largest(import, |s| s.lock_held),
                largest(import, |s| s.commit),
                micros(import.total),
                micros(import.encode),
                u8::from(valid),
                checks.len()
            ));
            let numbers = format!("import max {}, baseline max {}", ms(run.stats.max), ms(baseline.stats.max));
            let verdict = if failed > 0 {
                format!("FAIL (failed checks: arm {}, baseline {base_failed})", checks.len())
            } else if baseline.stats.count < 10_000 || run.stats.count < 10_000 {
                format!("no data (fewer than 10,000 appends); {numbers}")
            } else if run.stats.max <= bound {
                format!("pass: {numbers} + 70 ms")
            } else {
                format!("FAIL: {numbers} + 70 ms")
            };
            // A failed check is a fail of the result, whatever the load.
            let value = if failed == 0 { machine_load::gate(&[&baseline.record, &run.record], &verdict, &numbers) } else { verdict };
            verdicts.push(report::verdict(
                &format!("S3 slices, arm {}, round {round}: import max vs its baseline max + 70 ms", arm.name),
                E::NAME,
                &value,
            ));
        }
        order_lines.push(format!(
            "- round {round}: arm order {} (after baseline-{round}); slice-1 state read (encode) under the lock: {}",
            names.join(", "),
            encodes.join(", ")
        ));
    }
    text.push('\n');
    for line in order_lines.iter().chain(detail.iter()).chain(round_lines.iter()) {
        text.push_str(line);
        text.push('\n');
    }
    text.push('\n');
    for line in &load_lines {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&format!("\nChecks: {}\n", if all_checks.is_empty() { "none failed".to_string() } else { all_checks.join("; ") }));
    text.push_str(&format!("\nWall time {:.0} s.\n\n", started.elapsed().as_secs_f64()));
    // The all-runs rule of each arm (all the rounds of all the parts) is made by `yjs-2d3 report s3-slices`.
    for line in run_lines.iter().chain(verdicts.iter()) {
        text.push_str(line.trim_end());
        text.push('\n');
    }
    report::write_part("s3-slices", &part, &text)?;
    Ok(())
}

pub fn run(engine: &str, rounds: &[u32]) -> ExitCode {
    // Ruling 29: y-octo with the production limits only; yrs does not run.
    let result = if engine == OctoProd::NAME {
        s3_slices::<OctoProd>(rounds)
    } else {
        Err(format!("unknown engine {engine}: s3-slices runs only {}", OctoProd::NAME))
    };
    finish("s3-slices", result)
}

pub const INTRO: &str = "# S3 with the import in smaller slices (plan Task 4g, ruling 29; spec 20 row S3)\n\nThe workload is S3's (a 17 MB state, 10 typing tasks, one 5 MB import, one document behind one lock; the latency from the arrival at the queue to the return of the commit), on y-octo with the production limits (`octo-prod`). The import is made as k Yjs transactions of the same content (slices); each slice is its own append (the apply under the room lock, the commit after the lock); the full-state read stays one encode under the lock of the first slice; the first slice has `expectSeq`, the later ones none. A sliced import is no longer one atomic append: an import that fails after its first slice leaves a part of it in the document.\n\nArms in turn in each round, after its baseline: the control (the import as one update, as S3), slices of 1 MiB, slices of 256 KiB, in a rotated order (round 1 control, 1mib, 256kib; round 2 1mib, 256kib, control; round 3 256kib, control, 1mib), so that the warm process does not help the same arm in each round; each part gives its order and the slice-1 encode time of each arm. Timed rounds run only on Linux. Each round is one process with its own baseline run. Bound of today: baseline + 70 ms (the batch window 20 ms plus 50 ms). Two rules (spec 26, block S3): the own-baseline rule (each round's import max against the same round's baseline max + 70 ms) and the all-runs rule (the largest import max of the three rounds against the largest baseline max + 70 ms). R5: a run with another build process or a load average over half the cores is not valid; a timed round starts only with no other build and a load average of at most 12.0.";

/// The rows of each arm over all the parts (`S3SLICESRUN` lines): the all-runs rule, the own-baseline rule of each
/// round, and the ranges of the slice numbers. A row gives a verdict only when rounds 1, 2 and 3 are each there once and
/// valid; a failed check makes it FAIL.
pub fn overall(texts: &[String]) -> Vec<String> {
    // (machine, engine, arm) -> the numbers of each line.
    let mut groups: std::collections::BTreeMap<(String, String, String), Vec<Vec<u64>>> = std::collections::BTreeMap::new();
    for line in texts.iter().flat_map(|t| t.lines()) {
        let Some(rest) = line.strip_prefix(SLICES_RUN) else { continue };
        let fields: Vec<&str> = rest.split('\t').collect();
        let numbers: Option<Vec<u64>> = fields.iter().skip(3).map(|f| f.parse().ok()).collect();
        if let (Some(machine), Some(engine), Some(arm), Some(numbers)) = (fields.first(), fields.get(1), fields.get(2), numbers)
            && numbers.len() == SLICES_RUN_NUMBERS
        {
            groups.entry(((*machine).to_string(), (*engine).to_string(), (*arm).to_string())).or_default().push(numbers);
        }
    }
    let mut rows = Vec::new();
    for ((machine, engine, arm), runs) in groups {
        // [round, base max, import max, base count, import count, slices, lock max, commit max, total, encode, valid,
        //  arm checks, baseline checks]; a group holds each round once, so each baseline counts once.
        let mut ids: Vec<u64> = runs.iter().map(|r| r[0]).collect();
        ids.sort_unstable();
        let ids_text = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        let invalid = runs.iter().filter(|r| r[10] == 0).count();
        let (arm_checks, base_checks): (u64, u64) = (runs.iter().map(|r| r[11]).sum(), runs.iter().map(|r| r[12]).sum());
        let checks = arm_checks + base_checks;
        let base_max = runs.iter().map(|r| r[1]).max().unwrap_or(0);
        let import_max = runs.iter().map(|r| r[2]).max().unwrap_or(0);
        let enough = runs.iter().all(|r| r[3] >= 10_000 && r[4] >= 10_000);
        let own_fails: Vec<String> = runs.iter().filter(|r| r[2] > r[1] + BOUND_MICROS).map(|r| r[0].to_string()).collect();
        let range = |i: usize| {
            let (low, high) = (runs.iter().map(|r| r[i]).min().unwrap_or(0), runs.iter().map(|r| r[i]).max().unwrap_or(0));
            format!("{} to {}", ms(low), ms(high))
        };
        let numbers = format!(
            "rounds {ids_text}: import max {}, baseline max {}; own-baseline fails in rounds [{}]; slices {}; largest lock held {}; largest commit of one slice {}; total import time {}; slice-1 encode {}",
            ms(import_max),
            ms(base_max),
            own_fails.join(","),
            runs.first().map_or(0, |r| r[5]),
            range(6),
            range(7),
            range(8),
            range(9)
        );
        let verdict = if !enough {
            "no data (fewer than 10,000 appends)".to_string()
        } else if import_max <= base_max + BOUND_MICROS && own_fails.is_empty() {
            format!("pass, both rules ({numbers})")
        } else if import_max <= base_max + BOUND_MICROS {
            format!("FAIL, own-baseline rule; all-runs rule passes ({numbers})")
        } else if own_fails.is_empty() {
            format!("FAIL, all-runs rule; own-baseline rule passes ({numbers})")
        } else {
            format!("FAIL, both rules ({numbers})")
        };
        let value = if checks > 0 {
            format!("FAIL (failed checks or errors: {checks}: arm {arm_checks}, baselines {base_checks}); {numbers}")
        } else if ids != [1, 2, 3] {
            format!("no data (incomplete: need 1,2,3 once each, have {ids_text}); numbers, information only: {numbers}")
        } else if invalid > 0 {
            format!("not valid (R5: {invalid} of {} runs); numbers, information only: {numbers}", runs.len())
        } else {
            verdict
        };
        rows.push(format!("VERDICT\tS3 slices, arm {arm}: import max vs baseline max + 70 ms ({machine}, all parts)\t{engine}\t{value}"));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::{arm_order, overall, slices_of};
    use crate::client::MapClient;
    use crate::load::{import_update, workbook_state};

    #[test]
    fn slices_stay_under_the_limit_and_give_the_same_map_as_the_whole_import() {
        let base = workbook_state(600);
        let whole = import_update(&base, 88, 0, 400, "import").expect("whole import");
        let limit = 16 * 1024;
        let slices = slices_of(&base, whole.len(), (88, 0, 400, "import"), limit).expect("slices");
        assert!(slices.len() > 1, "{} slices", slices.len());
        assert!(slices.iter().all(|s| s.len() <= limit));
        let sliced = MapClient::new(5);
        sliced.apply(&base).expect("base");
        for slice in &slices {
            sliced.apply(slice).expect("slice");
        }
        let one = MapClient::new(6);
        one.apply(&base).expect("base");
        one.apply(&whole).expect("whole");
        assert_eq!(sliced.map_json("cells"), one.map_json("cells"));
        assert_ne!(one.map_json("cells"), MapClient::new(7).map_json("cells"));
    }

    #[test]
    fn each_arm_is_first_in_one_round() {
        assert_eq!(arm_order(1), [0, 1, 2]);
        assert_eq!(arm_order(2), [1, 2, 0]);
        assert_eq!(arm_order(3), [2, 0, 1]);
    }

    fn line(arm: &str, round: u32, base: u64, import: u64, valid: u8, checks: u64) -> String {
        format!(
            "x\nS3SLICESRUN\tlinux\tocto-prod\t{arm}\t{round}\t{base}\t{import}\t30000\t30000\t5\t9000\t20000\t300000\t30000\t{valid}\t{checks}\t0\n"
        )
    }

    #[test]
    fn overall_gives_each_arm_both_rules() {
        let texts: Vec<String> =
            [1, 2, 3].iter().flat_map(|&r| [line("control", r, 5_000, 76_000, 1, 0), line("1mib", r, 5_000, 30_000, 1, 0)]).collect();
        let rows = overall(&texts);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows[0].contains("arm 1mib") && rows[0].contains("\tocto-prod\tpass, both rules"), "{rows:?}");
        assert!(rows[1].contains("arm control") && rows[1].contains("\tFAIL, both rules"), "{rows:?}");
        // Round 2's own baseline is larger: the own-baseline rule passes there, the all-runs rule does not fail.
        let mixed =
            overall(&[line("1mib", 1, 5_000, 80_000, 1, 0), line("1mib", 2, 20_000, 80_000, 1, 0), line("1mib", 3, 20_000, 30_000, 1, 0)]);
        assert!(mixed[0].contains("FAIL, own-baseline rule; all-runs rule passes") && mixed[0].contains("rounds [1]"), "{mixed:?}");
    }

    #[test]
    fn incomplete_invalid_and_failed_rounds_give_no_pass() {
        let one = overall(&[line("1mib", 1, 5_000, 30_000, 1, 0)]);
        assert!(one[0].contains("no data (incomplete"), "{one:?}");
        let invalid = overall(&[1, 2, 3].map(|r| line("1mib", r, 5_000, 30_000, u8::from(r != 3), 0)));
        assert!(invalid[0].contains("not valid (R5: 1 of 3 runs)"), "{invalid:?}");
        let failed = overall(&[line("1mib", 1, 5_000, 30_000, 1, 2)]);
        assert!(failed[0].contains("FAIL (failed checks or errors: 2: arm 2, baselines 0)"), "{failed:?}");
        // A failed baseline counts once in each arm's row (its own field), not once more for each arm.
        let base_failed =
            "x\nS3SLICESRUN\tlinux\tocto-prod\t1mib\t1\t5000\t30000\t30000\t30000\t5\t9000\t20000\t300000\t30000\t1\t0\t1\n".to_string();
        let rows = overall(&[base_failed]);
        assert!(rows[0].contains("FAIL (failed checks or errors: 1: arm 0, baselines 1)"), "{rows:?}");
    }
}
