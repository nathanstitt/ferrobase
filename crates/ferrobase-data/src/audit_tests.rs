//! Unit tests of the new form of `audit` (audit-read Task 2): an event row (op `event`, with `kind`, `detail` and
//! `package`) never passes a record or parent branch of `_auditTarget`; the cap skips a row with no record, and the age
//! cut removes it; the cap orders the rows of one ms by `_seq`; the uninstall removes the events of the package. Only
//! the core writes an event (Task 5 adds that path), so these tests insert the rows under an [`AuditPass`] here, in the
//! crate: no public helper can write `audit`.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use super::{AuditEntry, AuditPass, AuditReaders, AuditSet, TrimCut, Watermark, trim_step};
use crate::{Authority, CollectionName, Database, Durability, Op, Options, PackageName, Row, RowId, Schema, Value, test_id, test_user};

/// The compiled core schema, as the server embeds it: the source of the collection `audit`.
const COMPILED: &str = include_str!("../../ferrobase/core/schema.compiled.json");

/// The core migration of `audit`: its up part makes the table and its indexes.
const MIGRATION: &str = include_str!("../../ferrobase/core/migrations/0008_audit.sql");

/// `users` with `superuser`, and the two tables of `demo`: `memo` and `child` (its parent `memo_id` into `memo`).
const DDL: &str = r#"CREATE TABLE "users" ("id" TEXT PRIMARY KEY NOT NULL, "superuser" INTEGER NOT NULL DEFAULT 0 CHECK ("superuser" IN (0, 1)),
        "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE TABLE "demo_memo" ("id" TEXT PRIMARY KEY NOT NULL, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE TABLE "demo_child" ("id" TEXT PRIMARY KEY NOT NULL, "memo_id" TEXT NOT NULL REFERENCES "demo_memo" ("id") ON DELETE CASCADE,
        "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE TABLE "demo_doc" ("id" TEXT PRIMARY KEY NOT NULL, "data" TEXT, "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE TABLE "_secrets" ("key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL) STRICT;"#;

/// `memo`, `child` and `doc` (a json field `data`): each signed-in user reads each row.
const DEMO: &str = r#"{"formatVersion":6,"collections":{
    "doc":{"fields":{"data":{"type":"json","required":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
    "memo":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
    "child":{"fields":{"title":{"type":"text","required":false},"memo_id":{"type":"relation","target":"memo","onDelete":"cascade","required":true}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#;

/// An event row: the columns of an event, its collection and record (or null) bound.
const EVENT: &str = "INSERT INTO audit (id, at, op, collection, record, actor_kind, kind, detail, package) \
    VALUES (?1, ?2, 'event', ?3, ?4, 'system', 'demo.test', '{}', ?5)";

/// An event row with a parent value too, as the parent branch reads it.
const EVENT_WITH_PARENT: &str = "INSERT INTO audit (id, at, op, collection, record, parent, actor_kind, kind, detail, package) \
    VALUES (?1, ?2, 'event', ?3, ?4, ?6, 'system', 'demo.test', '{}', ?5)";

/// A record row with a given `_seq`.
const RECORD_ROW: &str = "INSERT INTO audit (id, at, op, collection, record, actor_kind, changes, _seq) \
    VALUES (?1, ?2, 'update', ?3, ?4, 'system', '{}', ?5)";

fn name(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn schema() -> Schema {
    let compiled: serde_json::Value = serde_json::from_str(COMPILED).unwrap();
    let users = serde_json::json!({
        "fields": {"superuser": {"type": "bool", "required": true, "default": false}},
        "indexes": [],
        "rules": {"read": {}, "create": null, "update": null, "delete": null}
    });
    let core = serde_json::json!({
        "formatVersion": compiled["formatVersion"],
        "collections": {"users": users, "audit": compiled["collections"]["audit"]}
    });
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core.to_string()).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), DEMO).unwrap()).unwrap();
    let entry = |field: &str, parent: Option<&str>| AuditEntry {
        fields: vec![field.into()],
        redact: Vec::new(),
        parent: parent.map(str::to_string),
        readers: AuditReaders::Rule,
    };
    schema.set_audit(AuditSet::new([
        (name("demo/memo"), entry("title", None)),
        (name("demo/child"), entry("title", Some("memo_id"))),
        (name("demo/doc"), entry("data", None)),
    ]));
    schema.validate().unwrap();
    schema
}

fn row(pairs: &[(&str, Value)], id: &str) -> Row {
    let mut row: Row = pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
    row.insert("id".into(), Value::Text(test_id(id)));
    row
}

fn insert(collection: &str, id: &str, pairs: &[(&str, Value)]) -> Op {
    Op::Insert { collection: name(collection), row: row(pairs, id) }
}

/// A database of [`schema`] with bob (a member) and dave (a superuser), and no audit row.
fn open() -> (Database, tempfile::TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let up = MIGRATION.split("-- down").next().unwrap_or_default().to_string();
    db.with_writer(move |conn| {
        conn.execute_batch(DDL)?;
        conn.execute_batch(&up)
    })
    .unwrap()
    .unwrap();
    let users = vec![insert("users", "bob", &[]), insert("users", "dave", &[("superuser", Value::Bool(true))])];
    db.write_as(&Authority::Full, users).unwrap();
    (db, dir)
}

/// Runs the fixed statement `sql` of `audit` on the writer, under the pass that only the core holds.
fn write_audit(db: &Database, sql: &'static str, values: Vec<rusqlite::types::Value>) {
    db.with_writer(move |conn| {
        let _pass = AuditPass::enter();
        conn.execute(sql, rusqlite::params_from_iter(values))
    })
    .unwrap()
    .unwrap();
}

fn text(value: &str) -> rusqlite::types::Value {
    rusqlite::types::Value::Text(value.into())
}

const NULL: rusqlite::types::Value = rusqlite::types::Value::Null;

fn int(value: i64) -> rusqlite::types::Value {
    rusqlite::types::Value::Integer(value)
}

/// The ops of the audit rows of `collection` that `who` reads, sorted.
fn ops_read(db: &Database, who: &str, collection: &str) -> Vec<String> {
    let user = test_user(test_id(who), "member");
    let filter = crate::condition_from_str(&format!(r#"{{"collection":{{"_eq":"{collection}"}}}}"#)).unwrap();
    let rows = db.query(&user, &name("audit"), Some(&filter)).unwrap().rows;
    let mut ops: Vec<String> = rows
        .iter()
        .map(|row| match row.get("op") {
            Some(Value::Text(op)) => op.clone(),
            other => panic!("an audit row has an op: {other:?}"),
        })
        .collect();
    ops.sort();
    ops
}

/// The ids of all audit rows, sorted (a read with no rule).
fn ids(db: &Database) -> Vec<String> {
    db.read_for_tests(|conn| {
        let mut statement = conn.prepare("SELECT id FROM audit ORDER BY id")?;
        statement.query_map([], |r| r.get(0))?.collect()
    })
    .unwrap()
}

/// E1: an event that names a record that bob reads is not read through the record branch; an event that names a deleted
/// record is not read through the parent branch. A superuser reads both events.
#[test]
fn an_event_passes_no_record_branch_and_no_parent_branch() {
    let (db, _dir) = open();
    db.write_as(&Authority::Full, vec![insert("demo/memo", "m1", &[("title", Value::Text("m".into()))])]).unwrap();
    let child = [("title", Value::Text("c".into())), ("memo_id", Value::Text(test_id("m1")))];
    db.write_as(&Authority::Full, vec![insert("demo/child", "c1", &child)]).unwrap();
    write_audit(&db, EVENT, vec![text("e1"), int(1), text("demo/memo"), text(&test_id("m1")), text("demo")]);
    // The event names the parent of c1, so only the exclusion keeps it out of the parent branch.
    let parent = text(&test_id("m1"));
    write_audit(&db, EVENT_WITH_PARENT, vec![text("e2"), int(1), text("demo/child"), text(&test_id("c1")), text("demo"), parent]);
    let delete = Op::Delete { collection: name("demo/child"), id: RowId::from(test_id("c1").as_str()) };
    db.write_as(&Authority::Full, vec![delete]).unwrap();

    assert_eq!(ops_read(&db, "bob", "demo/memo"), ["create"], "the record branch");
    assert_eq!(ops_read(&db, "bob", "demo/child"), ["create", "delete"], "the parent branch (c1 is deleted)");
    assert_eq!(ops_read(&db, "dave", "demo/memo"), ["create", "event"], "the twin: a superuser reads the event");
    assert_eq!(ops_read(&db, "dave", "demo/child"), ["create", "delete", "event"]);
}

/// C1: an event with no collection and no record does not break a step of the cap, and the cap does not count it; the
/// age cut removes it.
#[test]
fn the_cap_skips_a_row_with_no_record_and_the_age_cut_removes_it() {
    let (db, _dir) = open();
    write_audit(&db, EVENT, vec![text("n1"), int(1), NULL, NULL, text("demo")]);
    write_audit(&db, EVENT, vec![text("n2"), int(1), text("demo/memo"), NULL, text("demo")]);
    db.write_as(&Authority::Full, vec![insert("demo/memo", "m1", &[("title", Value::Text("a".into()))])]).unwrap();
    let retitle = |title: &str| Op::Update {
        collection: name("demo/memo"),
        id: test_id("m1").into(),
        set: [("title".to_string(), Value::Text(title.into()))].into(),
    };
    db.write_as(&Authority::Full, vec![retitle("b")]).unwrap();
    db.write_as(&Authority::Full, vec![retitle("c")]).unwrap();
    assert_eq!(ids(&db).len(), 5);

    let cap = TrimCut::Cap { after: Watermark::default(), keep: 1 };
    let result = db.system_write(Vec::new(), move |tx| trim_step(tx, cap, 1000));
    assert!(result.is_ok(), "a row with no record does not break the cap: {result:?}");
    let (_, step) = result.unwrap();
    assert_eq!((step.deleted, step.examined, step.more), (2, 1, false), "{step:?}");
    let left = ids(&db);
    assert!(left.contains(&"n1".to_string()) && left.contains(&"n2".to_string()), "the cap keeps the events: {left:?}");
    assert_eq!(left.len(), 3);

    let (_, step) = db.system_write(Vec::new(), |tx| trim_step(tx, TrimCut::Age { before: i64::MAX }, 1000)).unwrap();
    assert_eq!(step.deleted, 3);
    assert_eq!(ids(&db), Vec::<String>::new(), "the age cut removes the events too");
}

/// C2: two rows of one record in one ms: the cap keeps the row of the later commit (`_seq`), not the row with the
/// greater id (the ids of one ms have no order).
#[test]
fn the_cap_orders_the_rows_of_one_ms_by_their_commit() {
    let (db, _dir) = open();
    let record = test_id("m1");
    write_audit(&db, RECORD_ROW, vec![text("z-first"), int(5), text("demo/memo"), text(&record), int(1)]);
    write_audit(&db, RECORD_ROW, vec![text("a-second"), int(5), text("demo/memo"), text(&record), int(2)]);
    let cap = TrimCut::Cap { after: Watermark::default(), keep: 1 };
    let (_, step) = db.system_write(Vec::new(), move |tx| trim_step(tx, cap, 1000)).unwrap();
    assert_eq!(step.deleted, 1);
    assert_eq!(ids(&db), ["a-second"], "the row of the later commit stays");
}

/// U1: `owned_on` counts the events of the package (also one of no collection) once each, with the rows of its
/// collections; `uninstall_on` deletes them. An event of another package stays.
#[test]
fn an_uninstall_removes_the_events_of_the_package() {
    let (db, _dir) = open();
    db.write_as(&Authority::Full, vec![insert("demo/memo", "m1", &[("title", Value::Text("m".into()))])]).unwrap();
    write_audit(&db, EVENT, vec![text("p1"), int(1), NULL, NULL, text("demo")]);
    write_audit(&db, EVENT, vec![text("p2"), int(1), text("demo/memo"), text(&test_id("m1")), text("demo")]);
    write_audit(&db, EVENT, vec![text("p3"), int(1), NULL, NULL, text("other")]);
    let demo = PackageName::parse("demo").unwrap();
    let collections = vec![name("demo/memo"), name("demo/child")];
    let (package, current) = (demo.clone(), collections.clone());
    let owned = db.read_for_tests(move |conn| Ok(crate::uninstall::owned_on(conn, &package, &current))).unwrap().unwrap();
    assert_eq!(owned.core_rows.get("audit"), Some(&3), "the create of m1, p1 and p2: {:?}", owned.core_rows);
    let report = db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            let report = crate::uninstall::uninstall_on(&tx, &demo, &collections, &[], 0).unwrap();
            tx.commit().unwrap();
            report
        })
        .unwrap();
    assert_eq!(report.deleted.get("audit"), Some(&3), "{:?}", report.deleted);
    assert_eq!(ids(&db), ["p3"], "only the event of `other` stays");
}

/// T1: the age cut reads the index on (`at`, `_seq`), which gives its order with no sort.
#[test]
fn the_age_cut_reads_the_index_on_at_and_seq() {
    let (db, _dir) = open();
    let plan: Vec<String> = db
        .with_writer(|conn| -> rusqlite::Result<Vec<String>> {
            // The authorizer judges the delete at prepare, so the plan needs the pass too. The text is the static
            // statement of the trim, not a value.
            let _pass = AuditPass::enter();
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {}", super::TRIM_AGE))?;
            statement.query_map(rusqlite::params![0, 1000], |r| r.get::<_, String>(3))?.collect()
        })
        .unwrap()
        .unwrap();
    assert!(plan.iter().any(|line| line.contains("ix_audit:at,_seq")), "{plan:?}");
    assert!(!plan.iter().any(|line| line.contains("TEMP B-TREE")), "{plan:?}");
}

/// G118 (ruling R3): a stored json text longer than `MAX_VALUE_BYTES` is recorded as `{"_truncated": <length of the
/// text>}`, with no parse of the value. Raw SQL writes the text with spaces, so its length is not the length of the
/// compact form.
#[test]
fn the_audit_log_truncates_a_large_stored_json_without_a_value() {
    let (db, _dir) = open();
    let data = format!("[{}1]", "1, ".repeat(600));
    assert!(data.len() > super::MAX_VALUE_BYTES);
    let stored = (test_id("d1"), data.clone());
    db.with_writer(move |conn| conn.execute(r#"INSERT INTO "demo_doc" ("id", "data") VALUES (?1, ?2)"#, stored)).unwrap().unwrap();
    let delete = Op::Delete { collection: name("demo/doc"), id: RowId::from(test_id("d1").as_str()) };
    db.write_as(&Authority::Full, vec![delete]).unwrap();

    let changes: String = db
        .read_for_tests(|conn| {
            conn.query_row("SELECT changes FROM audit WHERE op = 'delete' AND collection = 'demo/doc'", [], |r| r.get(0))
        })
        .unwrap();
    let changes: serde_json::Value = serde_json::from_str(&changes).unwrap();
    assert_eq!(changes, serde_json::json!({ "data": [{ "_truncated": data.len() }, null] }));
}
