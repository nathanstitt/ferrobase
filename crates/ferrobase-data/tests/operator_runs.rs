//! The run record of operator functions (G16 Task 5): the rev count, the caps of the JSON fields, the page by reader
//! and group, the start marking, and the trim.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};

use ferrobase_data::operator_runs::{
    NewRun, RUN_ERROR_BYTES, RUN_PROGRESS_BYTES, RUN_RESULT_BYTES, RUN_STEP_BYTES, RUNS_KEEP_COUNT, RUNS_KEEP_DAYS, RunChange,
    RunCredential, RunLinks, RunReader, RunRow, RunState, visible,
};
use ferrobase_data::package_ops::OpState;
use ferrobase_data::{Database, Durability, Options, PackageName, Schema, TestClock, new_ulid};
use serde_json::json;

use crate::support;

const NOW: i64 = 1_796_860_800_000;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

struct Fx {
    db: Database,
    clock: Arc<TestClock>,
    dir: tempfile::TempDir,
}

fn open_in(dir: &Path, clock: Arc<TestClock>, ddl: bool) -> Database {
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let options = Options { clock, durability: Durability::Off, ..Options::default() };
    let db = Database::open(&dir.join("data"), schema.clone(), options).unwrap();
    if ddl {
        let ddl = support::ddl(&schema);
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    }
    db
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = Arc::new(TestClock::at(NOW));
    let db = open_in(dir.path(), clock.clone(), true);
    Fx { db, clock, dir }
}

fn new_run(group: &str, actor: &str, state: RunState) -> NewRun {
    NewRun {
        group: group.into(),
        function: "work".into(),
        actor: actor.into(),
        credential: RunCredential::Session,
        state,
        links: RunLinks::default(),
    }
}

/// The error code of a write, or `ok`: a refusal test then fails on its assertion, not on an unwrap.
fn code_of(result: Result<RunRow, ferrobase_data::WriteError>) -> String {
    result.map_or_else(|error| error.code().to_string(), |_| "ok".to_string())
}

fn ids(rows: &[RunRow]) -> BTreeSet<String> {
    rows.iter().map(|row| row.id.clone()).collect()
}

fn of(actor: &str, exact: &[&str], prefixes: &[&str]) -> RunReader {
    RunReader::Of {
        actor: actor.into(),
        exact: exact.iter().map(|group| (*group).to_string()).collect(),
        prefixes: prefixes.iter().map(|prefix| (*prefix).to_string()).collect(),
    }
}

#[test]
fn a_run_begins_at_rev_1_and_each_change_adds_one() {
    let fx = open();
    let begun = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    assert!(ferrobase_data::is_ulid(&begun.id), "{}", begun.id);
    assert_eq!((begun.rev, begun.state, begun.ended_at), (1, RunState::Running, None));
    assert_eq!((begun.group.as_str(), begun.function.as_str(), begun.actor.as_str()), ("backups", "work", "u1"));
    assert_eq!((begun.credential, begun.created_at, begun.updated_at), (RunCredential::Session, NOW, NOW));
    assert_eq!(fx.db.run(&begun.id).unwrap().as_ref(), Some(&begun), "the stored row is the row that begin gave");

    fx.clock.advance(Duration::from_millis(10));
    let change = RunChange { step: Some("build".into()), progress: Some(json!({"done": 1})), ..RunChange::default() };
    let second = fx.db.run_change(&begun.id, &change).unwrap();
    assert_eq!((second.rev, second.state, second.step.as_deref()), (2, RunState::Running, Some("build")));
    assert_eq!((second.progress, second.updated_at, second.ended_at), (Some(json!({"done": 1})), NOW + 10, None));

    fx.clock.advance(Duration::from_millis(10));
    let end = RunChange { state: Some(RunState::Done), result: Some(json!({"files": 3})), ..RunChange::default() };
    let third = fx.db.run_change(&begun.id, &end).unwrap();
    assert_eq!((third.rev, third.state, third.ended_at), (3, RunState::Done, Some(NOW + 20)));
    assert_eq!((third.step.as_deref(), third.progress.clone()), (Some("build"), Some(json!({"done": 1}))), "a None field keeps its value");
    assert_eq!(third.result, Some(json!({"files": 3})));
    assert_eq!(fx.db.run(&begun.id).unwrap(), Some(third.clone()));

    let again = RunChange { step: Some("late".into()), ..RunChange::default() };
    assert_eq!(code_of(fx.db.run_change(&begun.id, &again)), "run_ended");
    assert_eq!(fx.db.run(&begun.id).unwrap(), Some(third), "the refusal changed nothing");
    assert_eq!(code_of(fx.db.run_change("01JZZZZZZZZZZZZZZZZZZZZZZZ", &again)), "run_not_found");
    assert_eq!(fx.db.run("01JZZZZZZZZZZZZZZZZZZZZZZZ").unwrap(), None);
}

#[test]
fn the_json_fields_have_their_caps() {
    let fx = open();
    let run = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    // A JSON string of n characters is n + 2 bytes of JSON text (the two quotes).
    let text_of = |bytes: usize| json!("a".repeat(bytes - 2));

    let over = RunChange { progress: Some(text_of(RUN_PROGRESS_BYTES + 1)), ..RunChange::default() };
    assert_eq!(code_of(fx.db.run_change(&run.id, &over)), "run_too_large");
    let over = RunChange { result: Some(text_of(RUN_RESULT_BYTES + 1)), ..RunChange::default() };
    assert_eq!(code_of(fx.db.run_change(&run.id, &over)), "run_too_large");
    assert_eq!(fx.db.run(&run.id).unwrap().map(|row| row.rev), Some(1), "a refusal adds no rev");

    let at = RunChange { progress: Some(text_of(RUN_PROGRESS_BYTES)), ..RunChange::default() };
    assert_eq!(fx.db.run_change(&run.id, &at).unwrap().rev, 2, "a progress at the cap is ok");
    let at = RunChange { result: Some(text_of(RUN_RESULT_BYTES)), ..RunChange::default() };
    let row = fx.db.run_change(&run.id, &at).unwrap();
    assert_eq!(row.rev, 3, "a result at the cap is ok");
    assert_eq!(row.result, Some(text_of(RUN_RESULT_BYTES)));
}

#[test]
fn the_page_is_newest_first_by_reader_and_group() {
    let fx = open();
    let begin = |group: &str, actor: &str| {
        fx.clock.advance(Duration::from_millis(1));
        fx.db.run_begin(&new_run(group, actor, RunState::Running)).unwrap()
    };
    let a = [begin("backups", "a"), begin("backups", "a")];
    let b = [begin("packages", "b"), begin("packages", "b")];
    let c = [begin("settings:mail", "c")];
    let all: Vec<RunRow> = a.iter().chain(&b).chain(&c).cloned().collect();
    let page = |group: Option<&str>, reader: &RunReader| fx.db.runs_page(group, None, 100, reader).unwrap();

    let cases = [
        (of("a", &[], &[]), ids(&a)),
        (of("b", &["backups"], &[]), ids(&a).union(&ids(&b)).cloned().collect()),
        (of("c", &[], &["settings:"]), ids(&c)),
        (of("d", &[], &["settings:"]), ids(&c)),
        (of("d", &[], &["settings"]), ids(&c)),
        (of("d", &["settings"], &["pack"]), ids(&b)),
        (of("d", &[], &[]), BTreeSet::new()),
        (of("", &[""], &[""]), BTreeSet::new()),
        (RunReader::All, ids(&all)),
    ];
    for (reader, want) in &cases {
        let (rows, next) = page(None, reader);
        assert_eq!(ids(&rows), *want, "{reader:?}");
        assert_eq!(next, None, "{reader:?}: one page");
        let shown: BTreeSet<String> = all.iter().filter(|row| visible(row, reader)).map(|row| row.id.clone()).collect();
        assert_eq!(shown, *want, "{reader:?}: `visible` keeps the rule of the page");
    }

    let (rows, _) = page(Some("packages"), &RunReader::All);
    assert_eq!(ids(&rows), ids(&b), "the group filter");
    let (rows, _) = page(Some("packages"), &of("a", &[], &[]));
    assert!(rows.is_empty(), "the group filter and the reader together");

    let mut seen = Vec::new();
    let mut before = None;
    let mut pages = 0;
    loop {
        let (rows, next) = fx.db.runs_page(None, before.as_deref(), 2, &RunReader::All).unwrap();
        pages += 1;
        assert!(rows.len() <= 2);
        seen.extend(rows.iter().map(|row| row.id.clone()));
        if next.is_none() {
            break;
        }
        assert_eq!(next.as_ref(), rows.last().map(|row| &row.id), "next is the last id of the page");
        before = next;
    }
    assert_eq!(pages, 3, "5 runs in pages of 2");
    let mut newest_first: Vec<String> = all.iter().map(|row| row.id.clone()).collect();
    newest_first.reverse();
    assert_eq!(seen, newest_first, "newest first, each run once");
}

#[test]
fn the_start_marks_active_runs() {
    let fx = open();
    let queued = fx.db.run_begin(&new_run("backups", "u1", RunState::Queued)).unwrap();
    let running = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    let ended = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    let ended = fx.db.run_change(&ended.id, &RunChange { state: Some(RunState::Failed), ..RunChange::default() }).unwrap();
    // A row that breaks the rule "active state when no end time": the marking does not change it, so it does not
    // give its id.
    let broken = new_ulid(u64::try_from(NOW).unwrap(), [9; 10]);
    let insert = broken.clone();
    fx.db
        .with_writer(move |conn| {
            conn.execute(
                "INSERT INTO _operator_runs (id, group_name, function, actor, credential, state, rev, created_at, \
                 updated_at, ended_at) VALUES (?1, 'backups', 'work', 'u1', 'system', 'running', 1, ?2, ?2, ?2)",
                rusqlite::params![insert, NOW],
            )
        })
        .unwrap()
        .unwrap();
    fx.clock.advance(Duration::from_millis(7));

    let marked: BTreeSet<String> = fx.db.interrupt_runs().unwrap().into_iter().collect();
    assert_eq!(marked, ids(&[queued.clone(), running.clone()]), "not the broken row {broken}");
    for begun in [&queued, &running] {
        let row = fx.db.run(&begun.id).unwrap().unwrap();
        assert_eq!((row.state, row.error.as_deref()), (RunState::Interrupted, Some("interrupted")), "{}", begun.id);
        assert_eq!((row.rev, row.ended_at, row.updated_at), (2, Some(NOW + 7), NOW + 7));
    }
    assert_eq!(fx.db.run(&ended.id).unwrap(), Some(ended), "an ended run stays as it was");
    assert!(fx.db.interrupt_runs().unwrap().is_empty(), "nothing is active now");
}

#[test]
fn a_run_of_a_committed_op_copies_its_mark() {
    let fx = open();
    let committed = fx.db.op_begin("install", &json!({"changes": []}), "cli").unwrap();
    fx.db.op_set(&committed, OpState::Running, "committed").unwrap();
    assert_eq!(fx.db.interrupt_ops().unwrap(), std::slice::from_ref(&committed));
    assert_eq!(fx.db.op(&committed).unwrap().unwrap().state, OpState::DoneWithErrors);
    let done = fx.db.op_begin("install", &json!({"changes": []}), "cli").unwrap();
    fx.db.op_end(&done, OpState::Done, None).unwrap();
    let active = fx.db.op_begin("install", &json!({"changes": []}), "cli").unwrap();

    let linked = |op: &str| {
        let mut new = new_run("packages", "u1", RunState::Running);
        new.links.package_op = Some(op.to_string());
        fx.db.run_begin(&new).unwrap().id
    };
    let after_commit = linked(&committed);
    let after_done = linked(&done);
    let to_active = linked(&active);
    let to_unknown = linked("01JZZZZZZZZZZZZZZZZZZZZZZZ");

    let marked: BTreeSet<String> = fx.db.interrupt_runs().unwrap().into_iter().collect();
    let want: BTreeSet<String> = [&after_commit, &after_done, &to_active, &to_unknown].into_iter().cloned().collect();
    assert_eq!(marked, want);
    let state = |id: &str| {
        let row = fx.db.run(id).unwrap().unwrap();
        (row.state, row.error)
    };
    assert_eq!(state(&after_commit), (RunState::DoneWithErrors, Some("interrupted_after_commit".into())));
    assert_eq!(state(&after_done), (RunState::Done, None));
    assert_eq!(state(&to_active), (RunState::Interrupted, Some("interrupted".into())), "an op that has not ended");
    assert_eq!(state(&to_unknown), (RunState::Interrupted, Some("interrupted".into())));
    assert_eq!(fx.db.run(&after_commit).unwrap().unwrap().links.package_op.as_deref(), Some(committed.as_str()));
}

#[test]
fn a_run_survives_a_reopen() {
    let fx = open();
    let begun = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    let begun = fx.db.run_change(&begun.id, &RunChange { step: Some("copy".into()), ..RunChange::default() }).unwrap();
    fx.db.close().unwrap();
    drop(fx.db);

    let db = open_in(fx.dir.path(), fx.clock.clone(), false);
    assert_eq!(db.run(&begun.id).unwrap(), Some(begun.clone()), "the same row after the reopen");
    assert_eq!(db.interrupt_runs().unwrap(), std::slice::from_ref(&begun.id));
    assert_eq!(db.run(&begun.id).unwrap().map(|row| row.state), Some(RunState::Interrupted));
}

#[test]
fn the_trim_keeps_90_days_and_10000_runs() {
    let fx = open();
    let end = |id: &str| fx.db.run_change(id, &RunChange { state: Some(RunState::Done), ..RunChange::default() }).unwrap();
    let old_ended = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    end(&old_ended.id);
    let old_active = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    fx.clock.advance(Duration::from_millis(2 * DAY_MS));
    let young_ended = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    end(&young_ended.id);
    fx.clock.advance(Duration::from_millis(u64::try_from(RUNS_KEEP_DAYS).unwrap() * DAY_MS - DAY_MS));

    let trigger = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    assert_eq!(fx.db.run(&old_ended.id).unwrap(), None, "an ended run of 91 days goes");
    assert!(fx.db.run(&young_ended.id).unwrap().is_some(), "an ended run of 89 days stays");
    assert!(fx.db.run(&old_active.id).unwrap().is_some(), "an active run never goes");
    assert!(fx.db.run(&trigger.id).unwrap().is_some());

    // The count cut: RUNS_KEEP_COUNT + 2 ended rows, made in one transaction. They go in from the largest id to the
    // smallest, so the order of the starts is not the order of the ids (a clock that stepped back).
    let now = fx.db.now_ms();
    let made: Vec<String> = (0..RUNS_KEEP_COUNT + 2)
        .map(|n| {
            let mut random = [0_u8; 10];
            random[6..].copy_from_slice(&n.to_be_bytes());
            new_ulid(u64::try_from(now).unwrap(), random)
        })
        .collect();
    let rows = made.clone();
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction()?;
            for id in rows.iter().rev() {
                tx.execute(
                    "INSERT INTO _operator_runs (id, group_name, function, actor, credential, state, rev, created_at, \
                     updated_at, ended_at) VALUES (?1, 'backups', 'work', 'u1', 'system', 'done', 1, ?2, ?2, ?2)",
                    rusqlite::params![id, now],
                )?;
            }
            tx.commit()
        })
        .unwrap()
        .unwrap();
    fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    let last = made.len() - 1;
    for gone in &made[last - 1..] {
        assert_eq!(fx.db.run(gone).unwrap(), None, "{gone}: among the first ended runs past the count");
    }
    for kept in [&made[0], &made[last - 2]] {
        assert!(fx.db.run(kept).unwrap().is_some(), "{kept}");
    }
    assert!(fx.db.run(&old_active.id).unwrap().is_some(), "an active run never goes, also past the count");
    assert_eq!(fx.db.run(&young_ended.id).unwrap(), None, "an older ended run past the count goes");
}

#[test]
fn a_run_moves_only_forward() {
    let fx = open();
    let state = |state| RunChange { state: Some(state), ..RunChange::default() };
    let run = fx.db.run_begin(&new_run("backups", "u1", RunState::Queued)).unwrap();
    assert_eq!(fx.db.run_change(&run.id, &state(RunState::Queued)).unwrap().rev, 2, "queued to queued");
    assert_eq!(fx.db.run_change(&run.id, &state(RunState::Running)).unwrap().rev, 3, "queued to running");
    assert_eq!(fx.db.run_change(&run.id, &state(RunState::Running)).unwrap().rev, 4, "running to running");
    assert_eq!(code_of(fx.db.run_change(&run.id, &state(RunState::Queued))), "run_bad_state", "running back to queued");
    assert_eq!(fx.db.run(&run.id).unwrap().map(|row| (row.state, row.rev)), Some((RunState::Running, 4)), "no change");
    assert_eq!(fx.db.run_change(&run.id, &state(RunState::Done)).unwrap().state, RunState::Done);
    for next in [RunState::Queued, RunState::Running, RunState::Failed] {
        assert_eq!(code_of(fx.db.run_change(&run.id, &state(next))), "run_ended", "out of an end state to {next:?}");
    }
}

#[test]
fn the_step_and_the_error_have_their_caps() {
    let fx = open();
    let run = fx.db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    let over = RunChange { step: Some("s".repeat(RUN_STEP_BYTES + 1)), ..RunChange::default() };
    assert_eq!(code_of(fx.db.run_change(&run.id, &over)), "run_too_large");
    let over = RunChange { error: Some("e".repeat(RUN_ERROR_BYTES + 1)), ..RunChange::default() };
    assert_eq!(code_of(fx.db.run_change(&run.id, &over)), "run_too_large");
    assert_eq!(fx.db.run(&run.id).unwrap().map(|row| row.rev), Some(1), "a refusal adds no rev");

    let at = RunChange { step: Some("s".repeat(RUN_STEP_BYTES)), error: Some("e".repeat(RUN_ERROR_BYTES)), ..RunChange::default() };
    let row = fx.db.run_change(&run.id, &at).unwrap();
    assert_eq!(
        (row.rev, row.step.map(|step| step.len()), row.error.map(|error| error.len())),
        (2, Some(RUN_STEP_BYTES), Some(RUN_ERROR_BYTES))
    );
}

/// A clock that steps back makes an id that sorts before the ids of older runs. The page keeps the order of the starts.
#[test]
fn the_page_keeps_the_start_order_after_a_clock_step_back() {
    let dir = ferrobase_testlog::private_tempdir();
    let first = {
        let db = open_in(dir.path(), Arc::new(TestClock::at(NOW + 60_000)), true);
        let run = db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
        db.close().unwrap();
        run
    };
    let db = open_in(dir.path(), Arc::new(TestClock::at(NOW)), false);
    let second = db.run_begin(&new_run("backups", "u1", RunState::Running)).unwrap();
    assert!(second.id < first.id, "the newer run has the smaller id");

    let (rows, next) = db.runs_page(None, None, 1, &RunReader::All).unwrap();
    assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), [second.id.as_str()], "the newest start first");
    assert_eq!(next.as_deref(), Some(second.id.as_str()));
    let (rows, next) = db.runs_page(Some("backups"), next.as_deref(), 1, &RunReader::All).unwrap();
    assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), [first.id.as_str()], "then the older start");
    assert_eq!(next, None);
}
