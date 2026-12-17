//! The record of seeding (plan 4d, Task 5, rulings 25 to 27 and 44): `_seed_runs` and `_seeded`, the clean-up, and the
//! seed requests of a transaction.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
#[path = "support/scripted.rs"]
#[allow(dead_code, reason = "this binary uses a part of the scripted session")]
mod scripted;
mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ferrobase_data::package_scope::PackageScope;
use ferrobase_data::seeded::{CleanReport, SeedRunRow, SeededRow};
use ferrobase_data::{
    Clock, CollectionName, Database, HookTable, Op, Options, Origin, PackageAccess, PackageName, Row, RowId, Schema, SqlScope, TxHandle,
    TxReply, TxRequest, Value, WriteError, test_id,
};
use scripted::Scripted;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "refs": {
            "fields": { "note": { "type": "relation", "target": "notes", "required": false, "onDelete": "restrict" } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

struct FixedClock;

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        NOW
    }

    /// No test of this file runs the job runner, so nothing waits on this clock.
    fn sleep_until(&self, _at_ms: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(std::future::pending())
    }
}

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn refs() -> CollectionName {
    CollectionName::parse("demo/refs").unwrap()
}

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let options = Options { clock: Arc::new(FixedClock), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

fn row(pairs: &[(&str, &str)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), Value::Text((*value).to_string()))).collect()
}

fn insert(collection: &CollectionName, pairs: &[(&str, &str)]) -> Op {
    Op::Insert { collection: collection.clone(), row: row(pairs) }
}

/// The id of a row, as a ULID that the schema accepts.
fn id(name: &str) -> String {
    test_id(name)
}

/// The seeded row `name` of `collection`, as the clean-up and the stale list name it.
fn seeded_row(collection: &str, name: &str) -> SeededRow {
    SeededRow { package: "demo".to_string(), collection: collection.to_string(), id: id(name) }
}

/// The mark of the row `name`, as `Fx::marks` gives it.
fn mark_of(collection: &str, name: &str, run: i64) -> (String, String, i64) {
    (collection.to_string(), id(name), run)
}

impl Fx {
    /// Creates the notes whose ids are `id(name)` for each name.
    fn put_notes(&self, names: &[&str]) {
        let ops = names.iter().map(|name| insert(&notes(), &[("id", &id(name)), ("title", "t")])).collect();
        self.db.system_write(ops, |_| Ok(())).unwrap();
    }

    /// Marks the row `name` of `collection` for (`demo`, `test`).
    fn mark(&self, collection: &str, name: &str, run: i64) {
        self.db.mark_seeded("demo", "test", collection, &id(name), run).unwrap();
    }

    /// The ids of the notes, in order.
    fn note_ids(&self) -> Vec<String> {
        self.db
            .with_writer(|conn| {
                let mut statement = conn.prepare("SELECT id FROM demo_notes ORDER BY id").unwrap();
                statement.query_map([], |r| r.get(0)).unwrap().collect::<Result<Vec<String>, _>>().unwrap()
            })
            .unwrap()
    }

    /// The (collection, id, run) of each row of `_seeded` of (`demo`, `test`), in order.
    fn marks(&self) -> Vec<(String, String, i64)> {
        self.db
            .with_writer(|conn| {
                let mut statement = conn
                    .prepare("SELECT collection, id, run FROM _seeded WHERE package = 'demo' AND env = 'test' ORDER BY collection, id")
                    .unwrap();
                statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
            })
            .unwrap()
    }

    fn seq(&self) -> i64 {
        self.db.with_writer(|conn| conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).unwrap()).unwrap()
    }

    fn tombstoned(&self, name: &str) -> bool {
        let wanted = id(name);
        self.db
            .with_writer(move |conn| {
                conn.query_row("SELECT count(*) FROM _tombstones WHERE collection = 'demo/notes' AND id = ?1", [wanted], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
                    > 0
            })
            .unwrap()
    }

    fn begin(&self) -> TxHandle {
        let origin = Origin { request_id: "seed".into(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        self.db.transaction(origin, Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap()
    }
}

fn run_row(env: &str, run: i64, state: &str, error: Option<&str>, ended: bool) -> SeedRunRow {
    SeedRunRow {
        env: env.to_string(),
        run,
        state: state.to_string(),
        started_at: NOW,
        ended_at: ended.then_some(NOW),
        error: error.map(str::to_string),
    }
}

/// K1: the runs of an environment count up, a run left `running` becomes `failed` at the next start of its environment only,
/// and the rows of an older run are the stale rows.
#[test]
fn runs_and_stale_rows() {
    let fx = open();
    assert_eq!(fx.db.begin_seed_run("test").unwrap(), 1);
    fx.db.end_seed_run("test", 1, None).unwrap();
    assert_eq!(fx.db.begin_seed_run("test").unwrap(), 2);
    assert_eq!(fx.db.begin_seed_run("demo").unwrap(), 1);

    fx.mark("demo/notes", "a", 1);
    fx.mark("demo/notes", "b", 1);
    fx.mark("demo/notes", "a", 2);
    assert_eq!(fx.db.stale_seeded("demo", "test", 2).unwrap(), [seeded_row("demo/notes", "b")]);
    assert!(fx.db.stale_seeded("demo", "demo", 2).unwrap().is_empty());
    assert!(fx.db.stale_seeded("demo", "test", 1).unwrap().is_empty(), "no row is below the first run");

    // The run 2 of `test` is still `running`: the next start of `test` ends it with `interrupted`; the run of `demo` stays.
    assert_eq!(fx.db.begin_seed_run("test").unwrap(), 3);
    fx.db.end_seed_run("test", 3, Some("a seed threw")).unwrap();
    assert_eq!(
        fx.db.seed_runs().unwrap(),
        [
            run_row("demo", 1, "running", None, false),
            run_row("test", 3, "failed", Some("a seed threw"), true),
            run_row("test", 2, "failed", Some("interrupted"), true),
            run_row("test", 1, "done", None, true),
        ]
    );
}

/// K1: the owners of a row are the (package, env) pairs that have it.
#[test]
fn the_owners_of_a_row() {
    let fx = open();
    fx.db.mark_seeded("demo", "test", "users", "u1", 1).unwrap();
    fx.db.mark_seeded("demo", "demo", "users", "u1", 1).unwrap();
    fx.db.mark_seeded("demo", "test", "users", "u2", 1).unwrap();
    assert_eq!(
        fx.db.seeded_owners("users", "u1").unwrap(),
        [("demo".to_string(), "demo".to_string()), ("demo".to_string(), "test".to_string())]
    );
    assert_eq!(fx.db.seeded_owners("users", "u2").unwrap(), [("demo".to_string(), "test".to_string())]);
    assert!(fx.db.seeded_owners("users", "nobody").unwrap().is_empty());
}

/// K4: the clean-up deletes the rows and their marks, leaves a row that no seed wrote, counts a row that is gone only by its
/// mark, and works in chunks of 500 rows.
#[test]
fn clean_deletes_rows_and_records() {
    let fx = open();
    fx.put_notes(&["a", "b", "c"]);
    fx.mark("demo/notes", "a", 1);
    fx.mark("demo/notes", "b", 1);
    let report = fx.db.clean_seeded("test", vec![seeded_row("demo/notes", "b")]).unwrap();
    assert_eq!(report, CleanReport { deleted: 1, ..CleanReport::default() });
    assert_eq!(fx.note_ids(), [id("a"), id("c")]);
    assert_eq!(fx.marks(), [mark_of("demo/notes", "a", 1)]);
    assert!(fx.tombstoned("b"), "the delete leaves a tombstone for the clients");
    assert!(!fx.tombstoned("c"));

    // A row that is already gone loses only its mark.
    fx.mark("demo/notes", "gone", 1);
    let report = fx.db.clean_seeded("test", vec![seeded_row("demo/notes", "gone")]).unwrap();
    assert_eq!(report, CleanReport::default());
    assert_eq!(fx.marks(), [mark_of("demo/notes", "a", 1)]);
}

/// K4 (review 1): the clean-up deletes only a row that (package, env) marked. A row with no mark (a row of a user) and a row
/// that only another environment marked stay, with their data and their marks, and are counted; the rows beside them in the
/// same chunk are deleted. The twin: the marked row goes.
#[test]
fn clean_never_deletes_a_row_that_its_env_did_not_mark() {
    let fx = open();
    fx.put_notes(&["mine", "users", "other-env"]);
    fx.mark("demo/notes", "mine", 1);
    fx.db.mark_seeded("demo", "demo", "demo/notes", &id("other-env"), 1).unwrap();
    let rows = vec![seeded_row("demo/notes", "mine"), seeded_row("demo/notes", "users"), seeded_row("demo/notes", "other-env")];
    let report = fx.db.clean_seeded("test", rows).unwrap();
    assert_eq!(report, CleanReport { deleted: 1, skipped: 2, ..CleanReport::default() });
    let mut left = vec![id("users"), id("other-env")];
    left.sort();
    assert_eq!(fx.note_ids(), left);
    assert_eq!(fx.db.seeded_owners("demo/notes", &id("other-env")).unwrap(), [("demo".to_string(), "demo".to_string())]);
    assert!(fx.marks().is_empty(), "the mark of the deleted row went with it");
}

/// K1 (review 1): an unknown run is an error, and a run that ended is not ended again (a `failed` or `interrupted` run is
/// never set back to `done`).
#[test]
fn a_run_ends_once_and_only_when_it_exists() {
    let fx = open();
    assert!(fx.db.end_seed_run("test", 99, None).is_err(), "an unknown run");
    assert_eq!(fx.db.begin_seed_run("test").unwrap(), 1);
    fx.db.end_seed_run("test", 1, Some("a seed threw")).unwrap();
    assert!(fx.db.end_seed_run("test", 1, None).is_err(), "a failed run is not set to done");
    assert_eq!(fx.db.begin_seed_run("test").unwrap(), 2);
    assert_eq!(fx.db.begin_seed_run("test").unwrap(), 3);
    assert!(fx.db.end_seed_run("test", 2, None).is_err(), "an interrupted run is not set to done");
    assert_eq!(
        fx.db.seed_runs().unwrap()[1..],
        [run_row("test", 2, "failed", Some("interrupted"), true), run_row("test", 1, "failed", Some("a seed threw"), true)]
    );
}

/// K4: 1,001 stale rows are 3 commits.
#[test]
fn a_clean_up_commits_in_chunks_of_500() {
    let fx = open();
    let names: Vec<String> = (0..1001).map(|number| format!("n{number:04}")).collect();
    let borrowed: Vec<&str> = names.iter().map(String::as_str).collect();
    fx.put_notes(&borrowed);
    let marks: Vec<String> = names.iter().map(|name| id(name)).collect();
    fx.db
        .with_writer(move |conn| {
            let mut statement = conn
                .prepare("INSERT INTO _seeded (package, env, collection, id, run) VALUES ('demo', 'test', 'demo/notes', ?1, 1)")
                .unwrap();
            for id in &marks {
                statement.execute([id]).unwrap();
            }
        })
        .unwrap();
    let stale = fx.db.stale_seeded("demo", "test", 2).unwrap();
    assert_eq!(stale.len(), 1001);
    let before = fx.seq();
    let report = fx.db.clean_seeded("test", stale).unwrap();
    assert_eq!(report, CleanReport { deleted: 1001, ..CleanReport::default() });
    assert_eq!(fx.seq(), before + 3);
    assert!(fx.note_ids().is_empty());
    assert!(fx.marks().is_empty());
}

/// K4: a delete that the schema refuses keeps the row and its mark, and does not stop the rows beside it; a row of a collection
/// that the schema does not have is kept too.
#[test]
fn a_refused_delete_and_a_gone_collection_keep_their_rows() {
    let fx = open();
    fx.put_notes(&["d", "e"]);
    fx.db.system_write(vec![insert(&refs(), &[("id", &id("x")), ("note", &id("d"))])], |_| Ok(())).unwrap();
    fx.mark("demo/notes", "d", 1);
    fx.mark("demo/notes", "e", 1);
    fx.mark("demo/gone", "g1", 1);
    let rows = vec![seeded_row("demo/notes", "d"), seeded_row("demo/notes", "e"), seeded_row("demo/gone", "g1")];
    let report = fx.db.clean_seeded("test", rows).unwrap();
    assert_eq!(report.deleted, 1, "{report:?}");
    let kept: Vec<(&SeededRow, bool)> = report.kept.iter().map(|(row, reason)| (row, !reason.is_empty())).collect();
    // In the order of `SeededRow`: the collection `demo/gone` comes before `demo/notes`.
    assert_eq!(kept, [(&seeded_row("demo/gone", "g1"), true), (&seeded_row("demo/notes", "d"), true)]);
    assert!(report.kept[0].1.contains("demo/gone"), "{report:?}");
    assert!(report.kept[1].1.contains("restrict"), "{report:?}");
    assert_eq!(fx.note_ids(), [id("d")]);
    assert_eq!(fx.marks(), [mark_of("demo/gone", "g1", 1), mark_of("demo/notes", "d", 1)], "a kept row keeps its mark");
}

fn mark_request(id: &str, run: i64) -> TxRequest {
    TxRequest::SeedMark {
        package: PackageName::parse("demo").unwrap(),
        env: "test".to_string(),
        collection: notes(),
        id: RowId::from(id.to_string()),
        run,
    }
}

fn owned_request(package: &str, env: &str, id: &str) -> TxRequest {
    TxRequest::SeedOwned {
        package: PackageName::parse(package).unwrap(),
        env: env.to_string(),
        collection: notes(),
        id: RowId::from(id.to_string()),
    }
}

fn owned(tx: &TxHandle, request: TxRequest) -> bool {
    match tx.request(request) {
        TxReply::Allowed(owned) => owned,
        other => panic!("expected Allowed, got {other:?}"),
    }
}

/// K5 (Q8, B8): a transaction carries a request that the writer serves with a static statement on `_seeded`, and the raw SQL
/// of the same transaction still refuses the table.
#[test]
fn a_seed_request_writes_seeded_and_raw_sql_cannot() {
    let fx = open();
    let tx = fx.begin();
    assert!(!owned(&tx, owned_request("demo", "test", "n1")), "nothing is marked yet");
    assert_eq!(tx.request(mark_request("n1", 1)), TxReply::Done);
    assert!(owned(&tx, owned_request("demo", "test", "n1")), "the mark is part of the open transaction");
    assert!(!owned(&tx, owned_request("demo", "other", "n1")), "another environment does not own it");
    assert!(!owned(&tx, owned_request("extra", "test", "n1")), "another package does not own it");

    let package = PackageName::parse("demo").unwrap();
    let scope = SqlScope { package: package.clone(), access: Arc::new(PackageAccess::single(package)) };
    let statements =
        ["SELECT * FROM _seeded", "SELECT * FROM _seed_runs", "DELETE FROM _seeded", "INSERT INTO _seeded VALUES ('x', 'x', 'x', 'x', 1)"];
    for text in statements {
        let request = TxRequest::Sql { text: text.to_string(), params: Vec::new(), scope: Some(scope.clone()) };
        match tx.request(request) {
            TxReply::Failed(error) => assert_eq!(error.code, "forbidden_sql", "{text}"),
            other => panic!("{text} must be refused: {other:?}"),
        }
    }
    // The twin: a statement on a table of the package passes in the same transaction.
    let request = TxRequest::Sql { text: "SELECT count(*) AS n FROM demo_notes".to_string(), params: Vec::new(), scope: Some(scope) };
    assert!(matches!(tx.request(request), TxReply::SqlRows(_)));

    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(fx.marks(), [("demo/notes".to_string(), "n1".to_string(), 1)]);
}

/// K5: a transaction that is rolled back leaves no mark, and a transaction that only marks (a row put again with the same
/// values) still commits its mark.
#[test]
fn a_mark_belongs_to_its_transaction() {
    let fx = open();
    let tx = fx.begin();
    assert_eq!(tx.request(mark_request("n1", 1)), TxReply::Done);
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert!(fx.marks().is_empty(), "a rolled-back transaction left a mark");

    // The twin: the same with a commit; a second transaction that only raises the run commits too. A mark is no change of a
    // record: the commit takes no sequence number (no client gets a change).
    let before = fx.seq();
    let last = u64::try_from(before).unwrap();
    let tx = fx.begin();
    assert_eq!(tx.request(mark_request("n1", 1)), TxReply::Done);
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(last));
    assert_eq!(fx.marks(), [("demo/notes".to_string(), "n1".to_string(), 1)]);
    let tx = fx.begin();
    assert_eq!(tx.request(mark_request("n1", 2)), TxReply::Done);
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(last));
    assert_eq!(fx.marks(), [("demo/notes".to_string(), "n1".to_string(), 2)]);
    assert_eq!(fx.seq(), before);
}

/// The scope of the Rust package `demo`, as the seed run gives it to `seed_put`.
fn demo_scope() -> PackageScope {
    let package = PackageName::parse("demo").unwrap();
    PackageScope { package: package.clone(), private_tables: BTreeSet::new(), access: Arc::new(PackageAccess::single(package)) }
}

/// The work of a seed put of a note: an `INSERT` for a new row, an `UPDATE` of its title for a row that exists.
fn put_note(tx: &rusqlite::Transaction<'_>, exists: bool, id: &str, title: &str) -> Result<(), WriteError> {
    let sql = if exists { "UPDATE demo_notes SET title = ?2 WHERE id = ?1" } else { "INSERT INTO demo_notes (id, title) VALUES (?1, ?2)" };
    tx.execute(sql, [id, title]).map(drop).map_err(|error| WriteError::Storage(error.to_string()))
}

impl Fx {
    /// A seed put of the note `name` with `title` in the run `run`.
    fn seed_put(&self, name: &str, run: i64, title: &'static str) -> Result<(), WriteError> {
        let wanted = id(name);
        self.db.seed_put("test", run, &notes(), &wanted.clone(), demo_scope(), move |tx, exists| put_note(tx, exists, &wanted, title))
    }

    /// The `_version` and `_seq` of the note `name`.
    fn stamps(&self, name: &str) -> (i64, i64) {
        let wanted = id(name);
        self.db
            .with_writer(move |conn| {
                conn.query_row("SELECT _version, _seq FROM demo_notes WHERE id = ?1", [wanted], |r| Ok((r.get(0)?, r.get(1)?)))
            })
            .unwrap()
            .unwrap()
    }
}

/// A database whose commits are counted: each commit is a change that clients get.
fn open_counting() -> (Fx, Arc<AtomicUsize>) {
    let dir = tempfile::tempdir().unwrap();
    let commits = Arc::new(AtomicUsize::new(0));
    let counted = commits.clone();
    let options = Options {
        clock: Arc::new(FixedClock),
        durability: ferrobase_data::Durability::Off,
        on_commit: Box::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        }),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    (Fx { db: Arc::new(db), _dir: dir }, commits)
}

/// seed_put (the T5 ruling, as for `ctx.put`): a Rust put with the same values changes nothing but the mark: no new version,
/// no sequence number and no commit that a client gets. The twin: a put with a new value is a change.
#[test]
fn seed_put_with_the_same_values_changes_only_the_mark() {
    let (fx, commits) = open_counting();
    fx.seed_put("n1", 1, "first").unwrap();
    let (stamps, seq, count) = (fx.stamps("n1"), fx.seq(), commits.load(Ordering::SeqCst));
    assert_eq!(count, 1, "the insert is one commit");

    fx.seed_put("n1", 2, "first").unwrap();
    assert_eq!(fx.marks(), [mark_of("demo/notes", "n1", 2)], "the mark has the new run");
    assert_eq!(fx.stamps("n1"), stamps, "no new version and no new _seq");
    assert_eq!(fx.seq(), seq, "no new sequence number");
    assert_eq!(commits.load(Ordering::SeqCst), count, "no commit: no client gets a change");

    fx.seed_put("n1", 3, "second").unwrap();
    assert_eq!(fx.marks(), [mark_of("demo/notes", "n1", 3)]);
    assert_eq!(fx.seq(), seq + 1, "a new value is a new number");
    assert_eq!(fx.stamps("n1").1, seq + 1, "the row has the new _seq");
    assert_eq!(commits.load(Ordering::SeqCst), count + 1);
}

/// seed_put: the work must write the row that the put names. A work that writes another id, or no row, is refused and rolls
/// back: no row and no mark. The twin is the first put of the test above.
#[test]
fn seed_put_refuses_a_work_that_does_not_write_its_row() {
    let fx = open();
    let named = id("named");
    let other = id("other");
    let error =
        fx.db.seed_put("test", 1, &notes(), &named, demo_scope(), move |tx, exists| put_note(tx, exists, &other, "wrong id")).unwrap_err();
    assert_eq!(error.code(), "seed_put_no_row", "{error}");
    let error = fx.db.seed_put("test", 1, &notes(), &named, demo_scope(), |_, _| Ok(())).unwrap_err();
    assert_eq!(error.code(), "seed_put_no_row", "{error}");
    assert!(fx.note_ids().is_empty(), "the rows rolled back");
    assert!(fx.marks().is_empty(), "no mark");
}
