//! The drain of a delete (`drain: true` on a `setNull` relation): a delete of a row that more rows point to than one
//! chunk is accepted, then the rows are nulled one chunk for each commit, then the row is deleted. Each test runs the
//! steps itself (`Database::drain_step`), but the last two, which wait on the commit watch for the drain runner. No
//! test sleeps.
use crate::scripted;
use crate::support;

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_data::{
    Authority, Busy, CollectionName, Commit, DRAIN_STEP_TRIES, Database, DrainStep, HookCall, HookError, HookInput, HookReply, HookSession,
    HookTable, Op, Options, Origin, PackageName, Row, RowId, Schema, ServerCode, User, Value, WriteError, test_id,
};
use scripted::{Script, Scripted, Seen};

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a limit of the code.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The chunk of the tests.
const CHUNK: usize = 10;

/// `links` lose their folder in chunks; `items` go with their folder, and `notes` lose their item in chunks; a `holds`
/// row keeps its folder. `folder_delete` is the delete rule of `folders`.
fn schema_json(folder_delete: &str) -> String {
    let open = r#"{ "read": {}, "create": {}, "update": {}, "delete": {} }"#;
    format!(
        r#"{{
    "formatVersion": 7,
    "collections": {{
        "folders": {{
            "fields": {{ "name": {{ "type": "text", "required": false }} }},
            "indexes": [],
            "rules": {{ "read": {{}}, "create": {{}}, "update": {{}}, "delete": {folder_delete} }}
        }},
        "links": {{
            "fields": {{
                "folder": {{ "type": "relation", "target": "folders", "required": false, "onDelete": "setNull", "drain": true }},
                "label": {{ "type": "text", "required": false }}
            }},
            "indexes": [{{ "fields": ["folder"], "unique": false }}],
            "rules": {open}
        }},
        "items": {{
            "fields": {{ "folder": {{ "type": "relation", "target": "folders", "required": true, "onDelete": "cascade" }} }},
            "indexes": [],
            "rules": {open}
        }},
        "notes": {{
            "fields": {{ "item": {{ "type": "relation", "target": "items", "required": false, "onDelete": "setNull", "drain": true }} }},
            "indexes": [],
            "rules": {open}
        }},
        "holds": {{
            "fields": {{ "folder": {{ "type": "relation", "target": "folders", "required": true, "onDelete": "restrict" }} }},
            "indexes": [],
            "rules": {open}
        }}
    }}
}}"#
    )
}

fn schema_with(folder_delete: &str) -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema_json(folder_delete)).unwrap()
}

fn schema() -> Schema {
    schema_with("{}")
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn id(short: &str) -> RowId {
    test_id(short).into()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

/// An insert of the row `short` of `collection`, with the relation `field` to the row `to`.
fn add(collection: &str, short: &str, relation: Option<(&str, &str)>) -> Op {
    let mut row: Row = [("id".to_string(), text(&test_id(short)))].into();
    if let Some((field, to)) = relation {
        row.insert(field.into(), text(&test_id(to)));
    }
    Op::Insert { collection: name(collection), row }
}

fn delete_folder() -> Op {
    Op::Delete { collection: name("folders"), id: id("f1") }
}

struct Fx {
    db: Arc<Database>,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    dir: tempfile::TempDir,
}

/// The options of the tests: a chunk of [`CHUNK`] rows, and no drain runner unless `runner`.
fn options(runner: bool) -> Options {
    Options { drain_chunk_rows: CHUNK, drain_runner: runner, durability: ferrobase_data::Durability::Off, ..Options::default() }
}

/// Opens the data directory `dir` with `schema`; `on_commit` records each commit in `commits`. `tables`: make the
/// tables of the schema (a new data directory).
fn open_at(dir: &Path, schema: Schema, mut options: Options, commits: &Arc<Mutex<Vec<Arc<Commit>>>>, tables: bool) -> Arc<Database> {
    let sink = commits.clone();
    options.on_commit = Box::new(move |commit| sink.lock().unwrap().push(commit));
    let ddl = support::ddl(&schema);
    let db = Database::open(&dir.join("data"), schema, options).unwrap();
    if tables {
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    }
    Arc::new(db)
}

/// A new database with the folder `f1`.
fn open_with(schema: Schema, options: Options) -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let db = open_at(dir.path(), schema, options, &commits, true);
    db.write_as(&Authority::Full, vec![add("folders", "f1", None)]).unwrap();
    Fx { db, commits, dir }
}

fn open() -> Fx {
    open_with(schema(), options(false))
}

/// Adds the links `l<from>` to `l<to - 1>` of the folder `f1`.
fn add_links(fx: &Fx, from: usize, to: usize) {
    let ops = (from..to).map(|n| add("links", &format!("l{n}"), Some(("folder", "f1")))).collect();
    fx.db.write_as(&Authority::Full, ops).unwrap();
}

fn stored(db: &Database, collection: &str, short: &str) -> Option<Row> {
    db.get_record(&Authority::Full, &name(collection), &id(short)).unwrap()
}

/// The number of the rows `<prefix>0` to `<prefix><count - 1>` of `collection` whose `field` is null, with the
/// `_version` of each row.
fn nulled(db: &Database, collection: &str, prefix: &str, field: &str, count: usize) -> (usize, Vec<i64>) {
    let rows: Vec<Row> = (0..count).map(|n| stored(db, collection, &format!("{prefix}{n}")).expect("the row is there")).collect();
    let versions = rows
        .iter()
        .map(|row| match row.get("_version") {
            Some(Value::Int(version)) => *version,
            other => panic!("no version: {other:?}"),
        })
        .collect();
    (rows.iter().filter(|row| matches!(row.get(field), None | Some(Value::Null))).count(), versions)
}

/// The number of rows of `_drains`.
fn waiting(db: &Database) -> i64 {
    db.with_writer(|conn| conn.query_row("SELECT count(*) FROM _drains", [], |row| row.get(0))).unwrap().unwrap()
}

/// The number of row changes of each commit from the commit `from` on (an index of the recorded commits).
fn sizes(fx: &Fx, from: usize) -> Vec<usize> {
    fx.commits.lock().unwrap()[from..].iter().map(|commit| commit.changes.len()).collect()
}

fn commit_count(fx: &Fx) -> usize {
    fx.commits.lock().unwrap().len()
}

/// Runs the steps until one is not `Nulled`, and returns each.
fn run_steps(db: &Database) -> Vec<DrainStep> {
    let mut steps = Vec::new();
    loop {
        let step = db.drain_step().unwrap();
        let again = matches!(step, DrainStep::Nulled { .. });
        steps.push(step);
        if !again {
            return steps;
        }
    }
}

#[test]
fn a_delete_under_one_chunk_is_atomic() {
    let fx = open();
    add_links(&fx, 0, CHUNK);
    let before = commit_count(&fx);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    assert_eq!(stored(&fx.db, "folders", "f1"), None);
    assert_eq!(sizes(&fx, before), vec![CHUNK + 1], "one commit with the folder and its links");
    assert_eq!(nulled(&fx.db, "links", "l", "folder", CHUNK), (CHUNK, vec![2; CHUNK]));
    assert_eq!(waiting(&fx.db), 0);
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Idle);
}

#[test]
fn a_delete_over_one_chunk_is_accepted_and_leaves_the_row() {
    let fx = open();
    add_links(&fx, 0, 25);
    let before = commit_count(&fx);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    assert!(stored(&fx.db, "folders", "f1").is_some(), "the folder stays until the last step");
    assert_eq!(nulled(&fx.db, "links", "l", "folder", 25), (0, vec![1; 25]), "the accept changes no link");
    assert_eq!(waiting(&fx.db), 1);
    assert!(sizes(&fx, before).iter().all(|changes| *changes == 0), "the accept sends no row change: {:?}", sizes(&fx, before));
}

#[test]
fn the_steps_null_one_chunk_for_each_commit_then_delete() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    let before = commit_count(&fx);
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Nulled { rows: CHUNK });
    assert_eq!(nulled(&fx.db, "links", "l", "folder", 25).0, CHUNK);
    assert!(stored(&fx.db, "folders", "f1").is_some());
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Nulled { rows: CHUNK });
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Deleted);
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Idle);
    // The last commit has the folder and the 5 links that were left.
    assert_eq!(sizes(&fx, before), vec![CHUNK, CHUNK, 6]);
    assert_eq!(stored(&fx.db, "folders", "f1"), None);
    assert_eq!(nulled(&fx.db, "links", "l", "folder", 25), (25, vec![2; 25]), "each link changed one time");
    assert_eq!(waiting(&fx.db), 0);
    let folder = test_id("f1");
    let tombstones: i64 = fx
        .db
        .with_writer(move |conn| {
            conn.query_row("SELECT count(*) FROM _tombstones WHERE collection = 'demo/folders' AND id = ?1", [folder], |row| row.get(0))
        })
        .unwrap()
        .unwrap();
    assert_eq!(tombstones, 1);
}

#[test]
fn each_commit_of_a_drain_has_the_origin_of_the_delete() {
    let fx = open();
    add_links(&fx, 0, 25);
    let origin = Origin::new("the-delete".into(), Some(alice()));
    fx.db.write_keyed_with(&Authority::User(alice()), origin, None, vec![delete_folder()], None).unwrap();
    let before = commit_count(&fx);
    assert_eq!(run_steps(&fx.db).last(), Some(&DrainStep::Deleted));
    let commits = fx.commits.lock().unwrap();
    assert_eq!(commits.len() - before, 3);
    for commit in &commits[before..] {
        assert_eq!(commit.origin.request_id, "the-delete");
        assert_eq!(commit.origin.caller.as_ref().map(|user| user.id.to_string()), Some(test_id("alice")));
    }
}

#[test]
fn a_nested_path_is_drained() {
    let fx = open();
    fx.db.write_as(&Authority::Full, (0..3).map(|n| add("items", &format!("i{n}"), Some(("folder", "f1")))).collect()).unwrap();
    let notes = (0..25).map(|n| add("notes", &format!("n{n}"), Some(("item", &format!("i{}", n % 3))))).collect();
    fx.db.write_as(&Authority::Full, notes).unwrap();
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    assert!(stored(&fx.db, "folders", "f1").is_some());
    assert_eq!(waiting(&fx.db), 1);
    let before = commit_count(&fx);
    let steps = run_steps(&fx.db);
    assert_eq!(steps, vec![DrainStep::Nulled { rows: CHUNK }, DrainStep::Nulled { rows: CHUNK }, DrainStep::Deleted]);
    // The last commit: the folder, its 3 items, and the 5 notes that were left.
    assert_eq!(sizes(&fx, before), vec![CHUNK, CHUNK, 9]);
    assert_eq!(stored(&fx.db, "folders", "f1"), None);
    assert!((0..3).all(|n| stored(&fx.db, "items", &format!("i{n}")).is_none()));
    assert_eq!(nulled(&fx.db, "notes", "n", "item", 25), (25, vec![2; 25]));
}

#[test]
fn rows_that_arrive_during_the_drain_are_nulled_too() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Nulled { rows: CHUNK });
    add_links(&fx, 25, 28);
    assert_eq!(run_steps(&fx.db), vec![DrainStep::Nulled { rows: CHUNK }, DrainStep::Deleted]);
    assert_eq!(stored(&fx.db, "folders", "f1"), None);
    assert_eq!(nulled(&fx.db, "links", "l", "folder", 28), (28, vec![2; 28]));
}

#[test]
fn a_second_delete_of_a_draining_row_adds_nothing() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    let before = commit_count(&fx);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    assert_eq!(waiting(&fx.db), 1);
    assert_eq!(commit_count(&fx), before, "the second delete changes nothing, so it is no commit");
    assert_eq!(run_steps(&fx.db).last(), Some(&DrainStep::Deleted));
}

#[test]
fn a_restrict_in_the_last_step_fails_the_drain() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![add("holds", "h1", Some(("folder", "f1")))]).unwrap();
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    let steps = run_steps(&fx.db);
    assert_eq!(
        steps,
        vec![DrainStep::Nulled { rows: CHUNK }, DrainStep::Nulled { rows: CHUNK }, DrainStep::Failed { code: "conflict".into() }]
    );
    assert!(stored(&fx.db, "folders", "f1").is_some(), "the folder stays");
    // The chunks that committed stay; the last step rolled back with its 5 links.
    assert_eq!(nulled(&fx.db, "links", "l", "folder", 25).0, 2 * CHUNK);
    assert_eq!(waiting(&fx.db), 0);
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Idle);
}

#[test]
fn a_drain_continues_after_a_new_open() {
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    {
        let db = open_at(dir.path(), schema(), options(false), &commits, true);
        let links = (0..25).map(|n| add("links", &format!("l{n}"), Some(("folder", "f1"))));
        db.write_as(&Authority::Full, std::iter::once(add("folders", "f1", None)).chain(links).collect()).unwrap();
        db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
        assert_eq!(db.drain_step().unwrap(), DrainStep::Nulled { rows: CHUNK });
        db.close().unwrap();
    }
    let db = open_at(dir.path(), schema(), options(false), &commits, false);
    assert_eq!(waiting(&db), 1);
    assert_eq!(run_steps(&db), vec![DrainStep::Nulled { rows: CHUNK }, DrainStep::Deleted]);
    assert_eq!(stored(&db, "folders", "f1"), None);
    assert_eq!(nulled(&db, "links", "l", "folder", 25), (25, vec![2; 25]));
}

#[test]
fn a_drain_of_a_collection_that_the_schema_lost_is_dropped() {
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    {
        let db = open_at(dir.path(), schema(), options(false), &commits, true);
        let links = (0..25).map(|n| add("links", &format!("l{n}"), Some(("folder", "f1"))));
        db.write_as(&Authority::Full, std::iter::once(add("folders", "f1", None)).chain(links).collect()).unwrap();
        db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
        db.close().unwrap();
    }
    let other = r#"{ "formatVersion": 7, "collections": { "spares": {
        "fields": {}, "indexes": [], "rules": { "read": {}, "create": {}, "update": {}, "delete": {} } } } }"#;
    let other = Schema::from_compiled(&PackageName::parse("demo").unwrap(), other).unwrap();
    let db = open_at(dir.path(), other, options(false), &commits, false);
    assert_eq!(db.drain_step().unwrap(), DrainStep::Dropped);
    assert_eq!(waiting(&db), 0);
    assert_eq!(db.drain_step().unwrap(), DrainStep::Idle);
}

#[test]
fn a_delete_rule_refusal_starts_no_drain() {
    let fx = open_with(schema_with("null"), options(false));
    add_links(&fx, 0, 25);
    let error = fx.db.write_as(&Authority::User(alice()), vec![delete_folder()]).unwrap_err();
    assert_eq!(error.code(), "rule_denied", "{error}");
    assert_eq!(waiting(&fx.db), 0);
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Idle);
}

#[test]
fn a_stale_version_starts_no_drain() {
    let fx = open();
    add_links(&fx, 0, 25);
    let error = fx
        .db
        .write_checked(
            &Authority::Full,
            Origin::new(String::new(), None),
            vec![delete_folder()],
            vec![Some(7)],
            None,
            ferrobase_data::Decided::default(),
        )
        .unwrap_err();
    assert!(matches!(error, WriteError::Stale { .. }), "{error}");
    assert_eq!(waiting(&fx.db), 0);
}

/// A `beforeCommit` hook of `links` (index 0) that does nothing.
fn links_hook() -> (HookTable, Vec<Script>) {
    let table = HookTable { before_commit: vec![(0, name("links"))], ..HookTable::default() };
    let done: Script = Arc::new(|_, _, _, _| Ok(HookReply::Done));
    (table, vec![done])
}

/// The number of changes that each `beforeCommit` call of `seen` got.
fn hook_sizes(seen: &Seen) -> Vec<usize> {
    seen.calls()
        .into_iter()
        .map(|(call, _, _): (HookCall, _, _)| match call.input {
            HookInput::BeforeCommit { changes } => changes.len(),
            other => panic!("expected a beforeCommit call, got {other:?}"),
        })
        .collect()
}

#[test]
fn a_before_commit_hook_of_the_child_runs_for_each_step() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    let seen = Seen::default();
    let session = || {
        let (table, scripts) = links_hook();
        Some(Scripted::with_seen(table, scripts, &seen))
    };
    assert_eq!(fx.db.drain_step_with(session()).unwrap(), DrainStep::Nulled { rows: CHUNK });
    assert_eq!(fx.db.drain_step_with(session()).unwrap(), DrainStep::Nulled { rows: CHUNK });
    assert_eq!(fx.db.drain_step_with(session()).unwrap(), DrainStep::Deleted);
    assert_eq!(hook_sizes(&seen), vec![CHUNK, CHUNK, 5]);
}

/// Server code whose sessions have the hook of [`links_hook`] and add their calls to `seen`.
struct Code {
    seen: Seen,
}

impl ServerCode for Code {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        let (table, scripts) = links_hook();
        Ok(Some(Scripted::with_seen(table, scripts, &self.seen)))
    }

    fn guard(
        &self,
        _session: &mut dyn HookSession,
        _user: &User,
        _origin: &Origin,
        _ops: &[Op],
        _old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        Ok(())
    }
}

/// Waits on the commit watch until the folder `f1` is gone.
async fn folder_gone(db: &Database) {
    let mut commits = db.commit_wake();
    loop {
        commits.borrow_and_update();
        if stored(db, "folders", "f1").is_none() {
            return;
        }
        tokio::time::timeout(HANG_GUARD, commits.changed()).await.expect("the drain did not end").expect("the writer is gone");
    }
}

#[tokio::test]
async fn the_runner_runs_the_steps_by_itself_with_the_sessions_of_the_server_code() {
    let fx = open_with(schema(), options(true));
    let seen = Seen::default();
    let code: Arc<dyn ServerCode> = Arc::new(Code { seen: seen.clone() });
    fx.db.attach_seat_code(Arc::new(move || Some(code.clone())));
    add_links(&fx, 0, 25);
    let before = commit_count(&fx);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    folder_gone(&fx.db).await;
    assert_eq!(nulled(&fx.db, "links", "l", "folder", 25), (25, vec![2; 25]));
    // The accept (no row change), two chunks, and the delete.
    assert_eq!(sizes(&fx, before), vec![0, CHUNK, CHUNK, 6]);
    assert_eq!(hook_sizes(&seen), vec![CHUNK, CHUNK, 5]);
}

#[tokio::test]
async fn the_runner_continues_a_drain_that_an_earlier_run_left() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    fx.db.close().unwrap();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let db = open_at(fx.dir.path(), schema(), options(true), &commits, false);
    // The runner waits for the code source: with none attached, no step runs.
    assert_eq!(nulled(&db, "links", "l", "folder", 25).0, 0);
    assert_eq!(waiting(&db), 1);
    db.attach_seat_code(Arc::new(|| None));
    folder_gone(&db).await;
    assert_eq!(nulled(&db, "links", "l", "folder", 25), (25, vec![2; 25]));
}

/// The built-in `users`, and `pets` that lose their owner in chunks.
const CORE: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "users": {
            "fields": { "name": { "type": "text", "required": true, "default": "" } },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        },
        "pets": {
            "fields": { "owner": { "type": "relation", "target": "users", "required": false, "onDelete": "setNull", "drain": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The delete of a user is one transaction with its offboard, so it never drains.
#[test]
fn a_delete_of_a_user_does_not_drain() {
    let schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let db = open_at(dir.path(), schema, options(false), &commits, true);
    let (users, pets) = (CollectionName::parse("users").unwrap(), CollectionName::parse("pets").unwrap());
    let user: Row = [("id".to_string(), text(&test_id("u1")))].into();
    let mut ops = vec![Op::Insert { collection: users.clone(), row: user }];
    ops.extend((0..25).map(|n| Op::Insert {
        collection: pets.clone(),
        row: [("id".to_string(), text(&test_id(&format!("p{n}")))), ("owner".to_string(), text(&test_id("u1")))].into(),
    }));
    db.write_as(&Authority::Full, ops).unwrap();
    db.write_as(&Authority::Full, vec![Op::Delete { collection: users.clone(), id: id("u1") }]).unwrap();
    assert_eq!(db.get_record(&Authority::Full, &users, &id("u1")).unwrap(), None, "the user is deleted in the transaction of the delete");
    assert_eq!(waiting(&db), 0);
    let pet = db.get_record(&Authority::Full, &pets, &id("p0")).unwrap().expect("the pet stays");
    assert!(matches!(pet.get("owner"), None | Some(Value::Null)), "{pet:?}");
}

/// A drain whose row another write deleted is done: a row that is made again with the same id is a new row, which the
/// stale drain must not delete.
#[test]
fn a_stale_drain_does_not_delete_a_row_that_is_made_again() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Nulled { rows: CHUNK });
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Nulled { rows: CHUNK });
    // At most one chunk is left, so this delete is one transaction. The drain still waits.
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    assert!(stored(&fx.db, "folders", "f1").is_none());
    fx.db.write_as(&Authority::Full, vec![add("folders", "f1", None)]).unwrap();
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Deleted, "the drain is done: its row was deleted");
    assert!(stored(&fx.db, "folders", "f1").is_some(), "the new folder stays");
    assert_eq!(waiting(&fx.db), 0);
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Idle);
}

/// A step that fails with a storage error keeps the drain, so that an error that passes does not lose the delete. An
/// error that does not pass must not hold the later drains for ever: after [`DRAIN_STEP_TRIES`] such steps the drain
/// fails.
#[test]
fn a_storage_error_of_each_step_fails_the_drain_after_the_tries() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db
        .with_writer(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER links_stop BEFORE UPDATE ON demo_links BEGIN SELECT RAISE(ABORT, 'the test stops each update'); END;",
            )
        })
        .unwrap()
        .unwrap();
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    for attempt in 1..DRAIN_STEP_TRIES {
        let step = fx.db.drain_step();
        assert!(matches!(step, Err(WriteError::Storage(_))), "try {attempt}: {step:?}");
        assert_eq!(waiting(&fx.db), 1, "try {attempt}: the drain stays");
    }
    assert_eq!(fx.db.drain_step().unwrap(), DrainStep::Failed { code: "storage".into() });
    assert_eq!(waiting(&fx.db), 0);
    assert!(stored(&fx.db, "folders", "f1").is_some(), "the folder stays");
}

/// In read-only mode no step runs and the drain stays; after it, the steps continue.
#[test]
fn a_step_in_read_only_mode_is_refused_and_the_drain_stays() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(fx.db.enter_read_only()).unwrap();
    let step = fx.db.drain_step();
    assert!(matches!(step, Err(WriteError::ReadOnly)), "{step:?}");
    fx.db.leave_read_only();
    assert_eq!(waiting(&fx.db), 1);
    assert_eq!(run_steps(&fx.db).last(), Some(&DrainStep::Deleted));
    assert!(stored(&fx.db, "folders", "f1").is_none());
}

/// A `beforeCommit` hook that refuses a step fails the drain with the code of the refusal.
#[test]
fn a_hook_refusal_of_a_step_fails_the_drain() {
    let fx = open();
    add_links(&fx, 0, 25);
    fx.db.write_as(&Authority::Full, vec![delete_folder()]).unwrap();
    let table = HookTable { before_commit: vec![(0, name("links"))], ..HookTable::default() };
    let refuse: Script = Arc::new(|_, _, _, _| Err(HookError::Rejected { reason: "no".into(), message: "no".into(), field: None }));
    let step = fx.db.drain_step_with(Some(Scripted::with_seen(table, vec![refuse], &Seen::default()))).unwrap();
    assert!(matches!(step, DrainStep::Failed { .. }), "{step:?}");
    assert_eq!(waiting(&fx.db), 0);
    assert!(stored(&fx.db, "folders", "f1").is_some(), "the folder stays");
    assert_eq!(nulled(&fx.db, "links", "l", "folder", 25).0, 0, "the step rolled back: no link is null");
}

/// The built-in `users` with a `setNull` relation to `teams`: `users` is the child of the one-statement set-null.
const USERS_CHILD: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "teams": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "users": {
            "fields": {
                "name": { "type": "text", "required": true, "default": "" },
                "team": { "type": "relation", "target": "teams", "required": false, "onDelete": "setNull" }
            },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        }
    }
}"#;

/// Review Focus 4: a delete of a row that a `setNull` field of `users` points to changes the user in the transaction
/// of the delete: the field is null and the version is raised by 1.
#[test]
fn a_set_null_with_users_as_the_child_changes_the_user() {
    let schema = Schema::from_compiled(&PackageName::builtin(), USERS_CHILD).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let db = open_at(dir.path(), schema, options(false), &commits, true);
    let (users, teams) = (CollectionName::parse("users").unwrap(), CollectionName::parse("teams").unwrap());
    let team: Row = [("id".to_string(), text(&test_id("t1")))].into();
    let user: Row = [("id".to_string(), text(&test_id("u1"))), ("team".to_string(), text(&test_id("t1")))].into();
    db.write_as(
        &Authority::Full,
        vec![Op::Insert { collection: teams.clone(), row: team }, Op::Insert { collection: users.clone(), row: user }],
    )
    .unwrap();
    db.write_as(&Authority::Full, vec![Op::Delete { collection: teams, id: id("t1") }]).unwrap();
    let user = db.get_record(&Authority::Full, &users, &id("u1")).unwrap().expect("the user stays");
    assert!(matches!(user.get("team"), None | Some(Value::Null)), "{user:?}");
    assert_eq!(user.get("_version"), Some(&Value::Int(2)), "{user:?}");
    let last = commits.lock().unwrap().last().cloned().expect("a commit");
    assert_eq!(last.changes.len(), 2, "the delete of the team and the change of the user");
}
