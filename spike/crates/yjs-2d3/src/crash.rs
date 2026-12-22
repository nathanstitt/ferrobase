//! S1 (ruling 4): crash recovery of the five store operations on the real writer.
//!
//!   yjs-2d3 s1 <op>                       (the parent: 1,000 self-kill runs and 200 parent-kill runs of one operation)
//!   yjs-2d3 s1-child <op> <db dir> <k>    (the child: the workload; SIGKILL to itself at its k-th counted step)
//!
//! `<op>`: `append` (two documents in one append transaction), `compact` (an append each round, a compaction each
//! third round), `apply` (an append with the right `expect_seq`, then one with a stale one), `version` (an append and
//! a version row), `notified` (an append and the `notified_seq` update).
//!
//! The child opens a new database, makes the tables and two documents (not counted), prints `ready`, then runs rounds
//! of its operation. The counted steps are before each store call, inside the transaction after each statement (on
//! the writer thread, before COMMIT), after the call returned, and after the ack line. An ack line is printed only
//! after the commit returned (checklist row 6).
//!
//! Self-kill runs: k = 1..=1000. Parent-kill runs: the parent sends SIGKILL after the j-th ack line it read, j =
//! 1..=200, so a kill can also come inside COMMIT. One child at a time; each is waited for and its pipe read to the end
//! (checklist row 16). A child that ends before its kill point (it prints `done`) is not counted.
//!
//! After each run the parent checks that the child ended by SIGKILL, opens the database with `Database::open`, and
//! checks: `PRAGMA integrity_check` is `ok`; each document row against its rows (`DocState::problems`: the checkpoint
//! and the prune both there or both not, the log with no gap, the counters, `notified_seq <= seq`); the document loads
//! in yrs and in y-octo and holds each acknowledged key; and the checks of the operation. A kill is not a power loss: S1
//! proves nothing about `synchronous=NORMAL` (checklist row 18).
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, BufReader};
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::Instant;

use ferrobase_data::{Database, Options, Schema};

use crate::client::{MapClient, keys_of};
use crate::engine::{Engine, OctoLimited, Yrs};
use crate::report;
use crate::scratch::Scratch;
use crate::store::{self, Appended, Batch, Steps};

pub const OPS: [&str; 5] = ["append", "compact", "apply", "version", "notified"];
/// The mutation check: `compact` with [`store::compact_split_mutation`] (a deliberate fault that S1 must find).
pub const MUTATION_OP: &str = "compact-split";

/// The operation that a name runs, and whether it is the mutation.
fn base_op(op: &str) -> (&str, bool) {
    if op == MUTATION_OP { ("compact", true) } else { (op, false) }
}
const SELF_KILLS: u64 = 1_000;
const PARENT_KILLS: u64 = 200;
const ROUNDS: u64 = 400;
const D1: &str = "01JZSPIKES1DOC0000000000D1";
const D2: &str = "01JZSPIKES1DOC0000000000D2";
const SIGKILL: i32 = 9;

// ---------------------------------------------------------------------------------------------------------------
// The child

fn committed(result: Result<Vec<Appended>, String>, want: usize) -> Result<Vec<i64>, String> {
    let results = result?;
    let seqs: Vec<i64> = results.iter().filter_map(|r| if let Appended::Committed(seq) = r { Some(*seq) } else { None }).collect();
    if seqs.len() == want { Ok(seqs) } else { Err(format!("an append did not commit: {results:?}")) }
}

fn child_rounds(op: &str, db: &Database, steps: &Arc<Steps>) -> Result<(), String> {
    let (op, mutation) = base_op(op);
    let client = MapClient::new(501);
    let other = MapClient::new(502);
    // Its updates are refused (stale), so they never join the history of `client`.
    let stale = MapClient::new(503);
    let server = Yrs::new_server_doc();
    let mut seq = 0_i64;
    let some = || Some(steps.clone());
    for i in 1..=ROUNDS {
        let key = format!("a{i}");
        let update = client.set("m", &key, "v");
        match op {
            "append" => {
                let second = other.set("m", &format!("b{i}"), "v");
                steps.step();
                let batches = vec![
                    Batch { document: D1.into(), data: update, expect_seq: None },
                    Batch { document: D2.into(), data: second, expect_seq: None },
                ];
                committed(store::append(db, batches, some()), 2)?;
                steps.step();
                println!("ack key {D1} {key}");
                println!("ack key {D2} b{i}");
                steps.step();
            }
            "compact" | "version" | "notified" => {
                server.apply(&update).map_err(|e| format!("server apply: {}", e.code()))?;
                steps.step();
                seq = committed(store::append(db, vec![Batch { document: D1.into(), data: update, expect_seq: None }], some()), 1)?[0];
                steps.step();
                println!("ack key {D1} {key}");
                steps.step();
                if op == "compact" && i % 3 == 0 {
                    let state = server.encode_state().map_err(|e| format!("encode: {}", e.code()))?;
                    steps.step();
                    if mutation {
                        store::compact_split_mutation(db, D1, seq, state, some())?;
                    } else {
                        store::compact(db, D1, seq, state, some())?;
                    }
                    steps.step();
                    println!("ack compact {seq}");
                    steps.step();
                } else if op == "version" {
                    let state = server.encode_state().map_err(|e| format!("encode: {}", e.code()))?;
                    steps.step();
                    store::write_version(db, &format!("v{i}"), D1, seq, state, some())?;
                    steps.step();
                    println!("ack version v{i} {seq} {key}");
                    steps.step();
                } else if op == "notified" {
                    steps.step();
                    store::set_notified(db, D1, seq, some())?;
                    steps.step();
                    println!("ack notified {seq}");
                    steps.step();
                }
            }
            "apply" => {
                steps.step();
                seq = committed(store::append(db, vec![Batch { document: D1.into(), data: update, expect_seq: Some(seq) }], some()), 1)?[0];
                steps.step();
                println!("ack key {D1} {key}");
                steps.step();
                let refused = stale.set("m", &format!("s{i}"), "v");
                let result = store::append(db, vec![Batch { document: D1.into(), data: refused, expect_seq: Some(seq - 1) }], some())?;
                steps.step();
                if result != vec![Appended::Stale(seq)] {
                    return Err(format!("a stale expect_seq gave {result:?}"));
                }
                println!("refused s{i}");
                steps.step();
            }
            _ => return Err("unknown operation".into()),
        }
    }
    Ok(())
}

pub fn child(op: &str, dir: &Path, kill_at: u64) -> ExitCode {
    let steps = Steps::new(kill_at);
    let db = match Database::open(dir, Schema::default(), Options::default()) {
        Ok(db) => db,
        Err(e) => {
            println!("error open: {e}");
            return ExitCode::from(3);
        }
    };
    let setup =
        store::create_tables(&db).and_then(|()| store::create_document(&db, D1, "r1")).and_then(|()| store::create_document(&db, D2, "r2"));
    if let Err(e) = setup {
        println!("error setup: {e}");
        return ExitCode::from(3);
    }
    println!("ready");
    match child_rounds(op, &db, &steps) {
        Ok(()) => {
            println!("done steps={}", steps.count());
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("error {e}");
            ExitCode::from(4)
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The parent

#[derive(Default)]
struct Acks {
    keys: BTreeMap<String, BTreeSet<String>>,
    compact: Option<i64>,
    /// id -> (seq, key that the state must hold)
    versions: BTreeMap<String, (i64, String)>,
    notified: Option<i64>,
    ready: bool,
    done: bool,
    errors: Vec<String>,
    count: u64,
}

impl Acks {
    fn read(&mut self, line: &str) {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.first() == Some(&"ack") {
            self.count += 1;
        }
        match words.as_slice() {
            ["ready"] => self.ready = true,
            ["done", ..] => self.done = true,
            ["ack", "key", doc, key] => {
                self.keys.entry((*doc).to_string()).or_default().insert((*key).to_string());
            }
            ["ack", "compact", seq] => self.compact = seq.parse().ok().max(self.compact),
            ["ack", "version", id, seq, key] => {
                self.versions.insert((*id).to_string(), (seq.parse().unwrap_or(-1), (*key).to_string()));
            }
            ["ack", "notified", seq] => self.notified = seq.parse().ok().max(self.notified),
            ["refused", _] => {}
            ["error", ..] => self.errors.push(line.to_string()),
            _ => self.errors.push(format!("unknown child line: {line}")),
        }
    }
}

/// A run's outcome: not counted (the child ended before its kill point), or counted with its failures.
enum Outcome {
    NotCounted,
    Counted { by_signal: bool, failures: Vec<String>, seen: Vec<&'static str> },
}

fn load_check<E: Engine>(state: &store::DocState, keys: Option<&BTreeSet<String>>, no_prefix: Option<char>, failures: &mut Vec<String>) {
    let checkpoint = state.checkpoint.as_ref().map(|(_, data)| data.as_slice());
    let doc = match E::load(checkpoint, &state.log_bytes_only()) {
        Ok(doc) => doc,
        Err(e) => {
            failures.push(format!("{}: the document does not load ({})", E::NAME, e.code()));
            return;
        }
    };
    if doc.has_pending().unwrap_or(true) {
        failures.push(format!("{}: the loaded document has a pending update", E::NAME));
    }
    let have = match doc.map_of("m") {
        Ok(map) => keys_of(&map),
        Err(e) => {
            failures.push(format!("{}: read of the map ({})", E::NAME, e.code()));
            return;
        }
    };
    if let Some(keys) = keys {
        let missing = keys.difference(&have).count();
        if missing > 0 {
            failures.push(format!("{}: {missing} acknowledged update(s) missing", E::NAME));
        }
    }
    if let Some(prefix) = no_prefix
        && have.iter().any(|k| k.starts_with(prefix))
    {
        failures.push(format!("{}: a refused (stale) update is in the document", E::NAME));
    }
}

fn state_holds<E: Engine>(state: &[u8], key: &str) -> Result<bool, String> {
    let doc = E::load(Some(state), &[]).map_err(|e| e.code().to_string())?;
    Ok(keys_of(&doc.map_of("m").map_err(|e| e.code().to_string())?).contains(key))
}

/// The checks after a run. `seen` gets the states that the run left, so the result shows which recovery paths the
/// kill points reached (a check that passes only because its state never came is no proof).
fn check(op: &str, dir: &Path, acks: &Acks, seen: &mut Vec<&'static str>) -> Vec<String> {
    let (op, _) = base_op(op);
    let mut failures = Vec::new();
    let db = match Database::open(dir, Schema::default(), Options::default()) {
        Ok(db) => db,
        Err(e) => return vec![format!("the database does not open: {e}")],
    };
    match store::integrity_check(&db) {
        Ok(text) if text == "ok" => {}
        Ok(text) => failures.push(format!("integrity_check: {text}")),
        Err(e) => failures.push(e),
    }
    let docs: &[&str] = if op == "append" { &[D1, D2] } else { &[D1] };
    let mut d1 = None;
    for doc in docs {
        let state = match store::read_document(&db, doc) {
            Ok(Some(state)) => state,
            Ok(None) => {
                failures.push("a document row is gone".into());
                continue;
            }
            Err(e) => {
                failures.push(e);
                continue;
            }
        };
        failures.extend(state.problems());
        let keys = acks.keys.get(*doc);
        let no_prefix = (op == "apply").then_some('s');
        load_check::<Yrs>(&state, keys, no_prefix, &mut failures);
        load_check::<OctoLimited>(&state, keys, no_prefix, &mut failures);
        if *doc == D1 {
            d1 = Some(state);
        }
    }
    let Some(d1) = d1 else {
        failures.push("no data: the first document was not read".into());
        return failures;
    };
    let acked_appends = acks.keys.get(D1).map_or(0, BTreeSet::len);
    let acked_appends = i64::try_from(acked_appends).unwrap_or(i64::MAX);
    seen.push(if d1.seq > acked_appends {
        "an append committed but its ack was not printed (kill between COMMIT and the ack)"
    } else {
        "every committed append was acknowledged"
    });
    match op {
        "compact" => {
            if acks.compact.is_some_and(|acked| d1.checkpoint_seq < acked) {
                failures.push("an acknowledged compaction is gone".into());
            }
            seen.push(match (d1.checkpoint.is_some(), acks.compact) {
                (false, _) => "no checkpoint yet",
                (true, Some(acked)) if d1.checkpoint_seq > acked => "a compaction committed but was not acknowledged",
                (true, _) => "the last checkpoint was acknowledged",
            });
            if !d1.log.is_empty() && d1.checkpoint.is_some() {
                seen.push("a checkpoint and log rows after it");
            }
        }
        "version" => match store::versions(&db, D1) {
            Ok(rows) => {
                let found: BTreeMap<&str, (i64, &[u8])> =
                    rows.iter().map(|(id, seq, state)| (id.as_str(), (*seq, state.as_slice()))).collect();
                for (id, (seq, key)) in &acks.versions {
                    match found.get(id.as_str()) {
                        None => failures.push("an acknowledged version is gone".into()),
                        Some((row_seq, _)) if row_seq != seq => failures.push("a version row has another seq".into()),
                        Some((_, state)) => {
                            for (name, holds) in [("yrs", state_holds::<Yrs>(state, key)), ("octo", state_holds::<OctoLimited>(state, key))]
                            {
                                if holds != Ok(true) {
                                    failures.push(format!("{name}: an acknowledged version does not hold its update ({holds:?})"));
                                }
                            }
                        }
                    }
                }
                if rows.iter().any(|(_, seq, _)| *seq > d1.seq) {
                    failures.push("a version row is past the document sequence".into());
                }
                seen.push(if rows.len() > acks.versions.len() {
                    "a version row committed but was not acknowledged"
                } else {
                    "every version row was acknowledged"
                });
            }
            Err(e) => failures.push(e),
        },
        "notified" => {
            if acks.notified.is_some_and(|acked| d1.notified_seq < acked) {
                failures.push("an acknowledged notified_seq update is gone".into());
            }
            if d1.notified_seq < d1.seq {
                // The trigger did not finish: the document must be in the list that runs it again.
                match store::pending_triggers(&db) {
                    Ok(list) if list.iter().any(|id| id == D1) => {
                        seen.push("seq > notified_seq: the document is in the list of pending triggers")
                    }
                    Ok(_) => failures.push("seq > notified_seq but the document is not in the list of pending triggers".into()),
                    Err(e) => failures.push(e),
                }
            } else {
                seen.push("notified_seq = seq: the trigger update is complete");
            }
        }
        _ => {}
    }
    if let Err(e) = db.close() {
        failures.push(format!("close: {e}"));
    }
    failures
}

/// One run: `kill_at` k for a self-kill, or `parent_kill` j (kill after the j-th ack line).
fn one_run(exe: &Path, op: &str, dir: &Path, kill_at: u64, parent_kill: Option<u64>) -> Result<Outcome, String> {
    let mut child = Command::new(exe)
        .arg("s1-child")
        .arg(op)
        .arg(dir)
        .arg(kill_at.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start the child: {}", e.kind()))?;
    let mut acks = Acks::default();
    let mut killed = false;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            acks.read(&line);
            if let Some(j) = parent_kill
                && !killed
                && acks.count >= j
            {
                // A child that has ended already makes this an error; its status tells.
                let _ = child.kill();
                killed = true;
            }
        }
    }
    let status = child.wait().map_err(|e| format!("wait for the child: {}", e.kind()))?;
    if acks.done && status.success() {
        return Ok(Outcome::NotCounted);
    }
    let by_signal = status.signal() == Some(SIGKILL);
    let mut failures = Vec::new();
    if !by_signal {
        failures.push(format!("the child did not end by SIGKILL: {status}"));
    }
    failures.extend(acks.errors.iter().cloned());
    if !acks.ready {
        failures.push("the child was killed before its setup ended (a kill point in the setup)".into());
        return Ok(Outcome::Counted { by_signal, failures, seen: Vec::new() });
    }
    let mut seen = Vec::new();
    failures.extend(check(op, dir, &acks, &mut seen));
    Ok(Outcome::Counted { by_signal, failures, seen })
}

#[derive(Default)]
struct Tally {
    runs: u64,
    by_signal: u64,
    failed: u64,
    not_counted: u64,
    reasons: BTreeMap<String, (u64, String)>,
    seen: BTreeMap<&'static str, u64>,
}

impl Tally {
    fn add(&mut self, outcome: Outcome, label: &str) {
        match outcome {
            Outcome::NotCounted => self.not_counted += 1,
            Outcome::Counted { by_signal, failures, seen } => {
                for state in seen {
                    *self.seen.entry(state).or_default() += 1;
                }
                self.runs += 1;
                self.by_signal += u64::from(by_signal);
                if !failures.is_empty() {
                    self.failed += 1;
                }
                // Grouped by the reason with its numbers left out; the first run and its full text are kept.
                for reason in failures {
                    let kind: String = reason.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
                    let entry = self.reasons.entry(kind).or_insert((0, format!("{label}: {reason}")));
                    entry.0 += 1;
                }
            }
        }
    }
}

pub fn run(op: &str) -> ExitCode {
    if !OPS.contains(&op) && op != MUTATION_OP {
        eprintln!("s1: unknown operation {op}; one of {OPS:?} or {MUTATION_OP}");
        return ExitCode::from(2);
    }
    match run_op(op) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("s1 {op}: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_op(op: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {}", e.kind()))?;
    let scratch = Scratch::new(&format!("s1-{op}"))?;
    let header = report::part_header("S1", op, scratch.path());
    let started = Instant::now();
    let mut self_kill = Tally::default();
    let mut parent_kill = Tally::default();
    for k in 1..=SELF_KILLS {
        let run = scratch.fresh("run")?;
        let outcome = one_run(&exe, op, &run.join("db"), k, None)?;
        self_kill.add(outcome, &format!("k={k}"));
    }
    for j in 1..=PARENT_KILLS {
        let run = scratch.fresh("run")?;
        let outcome = one_run(&exe, op, &run.join("db"), 0, Some(j))?;
        parent_kill.add(outcome, &format!("j={j}"));
    }
    let elapsed = started.elapsed();
    let mut text = header;
    text.push_str(&format!("Operation `{op}`. Wall time {:.1} s.\n\n", elapsed.as_secs_f64()));
    text.push_str("| kind | runs counted | ended by SIGKILL | runs with a failure | not counted (ended before the kill point) |\n|---|---|---|---|---|\n");
    for (kind, tally) in [("self-kill at step k = 1..=1000", &self_kill), ("parent kill after ack j = 1..=200", &parent_kill)] {
        text.push_str(&format!("| {kind} | {} | {} | {} | {} |\n", tally.runs, tally.by_signal, tally.failed, tally.not_counted));
    }
    text.push('\n');
    for (kind, tally) in [("self-kill", &self_kill), ("parent kill", &parent_kill)] {
        if tally.reasons.is_empty() {
            text.push_str(&format!("{kind}: no failure.\n"));
        }
        for (reason, (count, first)) in &tally.reasons {
            text.push_str(&format!("{kind}: FAILURE `{reason}` in {count} runs; the first: {first}\n"));
        }
    }
    text.push_str("\nStates that the runs left (the recovery paths that the kill points reached):\n\n");
    for (kind, tally) in [("self-kill", &self_kill), ("parent kill", &parent_kill)] {
        for (state, count) in &tally.seen {
            text.push_str(&format!("- {kind}: {state}: {count} runs\n"));
        }
    }
    let failed = self_kill.failed + parent_kill.failed;
    let counted = self_kill.runs + parent_kill.runs;
    let signal = self_kill.by_signal + parent_kill.by_signal;
    let mutation = base_op(op).1;
    let value = if counted == 0 {
        "no data".to_string()
    } else if mutation {
        // The mutation must be found: failures here are the expected result.
        if failed > 0 {
            format!("detected: {failed} of {counted} runs fail (the deliberate split compaction is found)")
        } else {
            format!("NOT detected: 0 of {counted} runs fail (S1 does not find a split compaction)")
        }
    } else if failed == 0 && signal == counted {
        format!("pass ({counted} runs, {signal} by SIGKILL, 0 failures)")
    } else {
        format!("FAIL ({counted} runs, {signal} by SIGKILL, {failed} with a failure)")
    };
    // S1 is store-level: one result for both engines (each reload is checked in yrs and in y-octo).
    text.push('\n');
    let row = if mutation {
        "S1 mutation check: compaction split into two transactions (must be detected)".to_string()
    } else {
        format!("S1 {op}")
    };
    text.push_str(&report::verdict(&row, "yrs + y-octo (reload in both)", &value));
    report::write_part("s1", op, &text)?;
    Ok(())
}
