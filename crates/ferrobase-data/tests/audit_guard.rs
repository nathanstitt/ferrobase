//! Only the core writes the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 4.4): a record write
//! of `audit` for any authority, raw SQL, the SQL of a Rust package, an `also` step and a trigger that a package migration
//! made are refused with `audit_read_only`, and the whole write rolls back. A package schema cannot reach `audit` through
//! a relation, an `_exists` or a `_through`. The audit writer and the retention trim still write it.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::events;
use crate::support;

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use ferrobase_data::{
    AuditEntry, AuditSet, Authority, CollectionName, Commit, Database, Op, Options, Origin, PackageAccess, PackageName, Peers, Row, Schema,
    SqlValue, Value, WriteError,
    audit::{TrimCut, Watermark, trim_step},
    package_scope::{PackageDb, PackageScope},
    test_id, test_user,
};

/// The core collection `audit`, as `crates/ferrobase/core/schema.compiled.json` has it (its read rule aside).
const CORE: &str = r#"{"formatVersion":6,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete"],"required":true},"collection":{"type":"text","required":true},"record":{"type":"text","required":true},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":true}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

/// `demo/items`, registered with its field `title`; each user may write it.
const DEMO: &str = r#"{"formatVersion":6,"collections":{
    "items":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

/// A trigger that a package migration could make on its own table: each change of a title deletes the audit log.
const TRIGGER: &str = "CREATE TRIGGER demo_items_wipe AFTER UPDATE OF title ON demo_items BEGIN DELETE FROM audit; END;";

fn items() -> CollectionName {
    CollectionName::parse("demo/items").unwrap()
}

fn audit() -> CollectionName {
    CollectionName::parse("audit").unwrap()
}

fn demo() -> PackageName {
    PackageName::parse("demo").unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&demo(), DEMO).unwrap()).unwrap();
    schema.set_audit(AuditSet::new([(items(), AuditEntry { fields: vec!["title".into()], parent: None })]));
    schema.validate().unwrap();
    schema
}

struct Fx {
    db: Arc<Database>,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

/// A database with one item `i1` ("first"), so `audit` holds one row.
fn open() -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db.write_as(&Authority::Full, vec![insert("i1", "first")]).unwrap();
    Fx { db: Arc::new(db), commits, _dir: dir }
}

fn insert(short: &str, title: &str) -> Op {
    let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("title".to_string(), Value::Text(title.into()))].into();
    Op::Insert { collection: items(), row }
}

fn retitle(short: &str, title: &str) -> Op {
    Op::Update { collection: items(), id: test_id(short).into(), set: [("title".to_string(), Value::Text(title.into()))].into() }
}

fn origin() -> Origin {
    Origin::new("audit-guard".into(), None)
}

impl Fx {
    /// The `(op, record)` of each stored audit row, in id order, read on a reader.
    fn audit_rows(&self) -> Vec<(String, String)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT op, record FROM audit ORDER BY id")?;
                statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
            })
            .unwrap()
    }

    /// The id of the first audit row.
    fn first_audit_id(&self) -> String {
        self.db.read_for_tests(|conn| conn.query_row("SELECT id FROM audit ORDER BY id LIMIT 1", [], |r| r.get(0))).unwrap()
    }

    fn title(&self, short: &str) -> Option<String> {
        let id = test_id(short);
        self.db
            .read_for_tests(move |conn| {
                use rusqlite::OptionalExtension as _;
                conn.query_row("SELECT title FROM demo_items WHERE id = ?1", [id], |r| r.get(0)).optional()
            })
            .unwrap()
    }
}

/// The three record ops of `audit`, on the row `id`.
fn audit_ops(id: &str) -> Vec<Op> {
    let row: Row = [
        ("id".to_string(), Value::Text(test_id("forged"))),
        ("at".to_string(), Value::Int(1)),
        ("op".to_string(), Value::Text("create".into())),
        ("collection".to_string(), Value::Text("demo/items".into())),
        ("record".to_string(), Value::Text(test_id("i1"))),
        ("actor_kind".to_string(), Value::Text("system".into())),
        ("changes".to_string(), Value::Text("{}".into())),
    ]
    .into();
    vec![
        Op::Insert { collection: audit(), row },
        Op::Update { collection: audit(), id: id.to_string().into(), set: [("op".to_string(), Value::Text("delete".into()))].into() },
        Op::Delete { collection: audit(), id: id.to_string().into() },
    ]
}

/// G1: a record write of `audit` is refused with `audit_read_only` for a client (a user), for server code with full
/// authority and for a system write, with an op of the item before it in the same batch: nothing of the batch stays.
#[test]
fn a_record_write_of_audit_is_refused_for_each_authority() {
    let fx = open();
    let before = fx.audit_rows();
    let alice = test_user(test_id("alice"), "member");
    for op in audit_ops(&fx.first_audit_id()) {
        let what = format!("{op:?}");
        let batch = || vec![insert("i2", "second"), op.clone()];
        let full = fx.db.write_as(&Authority::Full, batch()).unwrap_err();
        assert_eq!(full.code(), "audit_read_only", "full authority, {what}: {full}");
        let user = Origin::new("audit-guard".into(), Some(alice.clone()));
        let client = fx.db.write_keyed_with(&Authority::User(alice.clone()), user, None, batch(), None).unwrap_err();
        assert_eq!(client.code(), "audit_read_only", "a user, {what}: {client}");
        let system = fx.db.system_write(batch(), |_| Ok(())).unwrap_err();
        assert_eq!(system.code(), "audit_read_only", "a system write, {what}: {system}");
    }
    assert_eq!(fx.title("i2"), None, "the op before the refused one rolled back");
    assert_eq!(fx.audit_rows(), before);
}

/// G2: raw SQL of server code (as JS `db.sql` runs it) that inserts, updates or deletes rows of `audit` is refused with
/// `audit_read_only`, in any letter case and with the schema name; a read of `audit` passes.
#[test]
fn raw_sql_that_writes_audit_is_refused() {
    let fx = open();
    let before = fx.audit_rows();
    let id = SqlValue::Text(fx.first_audit_id());
    let statements: [(&str, Vec<SqlValue>); 5] = [
        (
            "INSERT INTO audit (id, at, op, collection, record, actor_kind, changes) VALUES (?, 1, 'create', 'demo/items', 'x', 'system', '{}')",
            vec![SqlValue::Text(test_id("forged"))],
        ),
        ("UPDATE audit SET op = 'delete' WHERE id = ?", vec![id.clone()]),
        ("DELETE FROM audit WHERE id = ?", vec![id]),
        ("DELETE FROM main.AUDIT", Vec::new()),
        ("INSERT OR REPLACE INTO \"Audit\" SELECT * FROM audit", Vec::new()),
    ];
    for (text, params) in statements {
        let refused = fx.db.sql(origin(), text, &params).unwrap_err();
        assert_eq!(refused.code, "audit_read_only", "{text}: {refused:?}");
    }
    assert_eq!(fx.audit_rows(), before);
    let read = fx.db.sql(origin(), "SELECT count(*) AS n FROM audit", &[]).unwrap();
    assert_eq!(read.len(), 1);
}

/// G3 (plan risk R7): a trigger on a table of a package that writes `audit` (as a package migration could make it) is
/// refused when it would fire: from raw SQL, from a record write with full authority, and from a client's write. The
/// change of the item rolls back with it.
#[test]
fn a_trigger_that_writes_audit_is_refused_on_each_path() {
    let fx = open();
    fx.db.with_writer(|conn| conn.execute_batch(TRIGGER)).unwrap().unwrap();
    let before = fx.audit_rows();

    let raw = fx.db.sql(origin(), "UPDATE demo_items SET title = 'raw' WHERE id = ?", &[SqlValue::Text(test_id("i1"))]).unwrap_err();
    assert_eq!(raw.code, "audit_read_only", "{raw:?}");
    let full = fx.db.write_as(&Authority::Full, vec![retitle("i1", "full")]).unwrap_err();
    assert_eq!(full.code(), "audit_read_only", "{full}");
    let alice = test_user(test_id("alice"), "member");
    let user = Origin::new("audit-guard".into(), Some(alice.clone()));
    let client = fx.db.write_keyed_with(&Authority::User(alice), user, None, vec![retitle("i1", "client")], None).unwrap_err();
    assert_eq!(client.code(), "audit_read_only", "{client}");

    assert_eq!(fx.title("i1").as_deref(), Some("first"));
    assert_eq!(fx.audit_rows(), before);
}

/// G4: the `also` step of a system write cannot write `audit`: the write fails with `audit_read_only` and its ops roll
/// back. A `with_writer` closure cannot either; it can drop the table (a down of the core migration).
#[test]
fn an_also_step_and_a_writer_closure_cannot_write_audit() {
    let fx = open();
    let before = fx.audit_rows();
    let refused =
        fx.db.system_write(vec![insert("i2", "second")], |tx| tx.execute("DELETE FROM audit", []).map_err(WriteError::from)).unwrap_err();
    assert_eq!(refused.code(), "audit_read_only", "{refused}");
    assert_eq!(fx.title("i2"), None);
    assert_eq!(fx.audit_rows(), before);

    let closure = fx.db.with_writer(|conn| conn.execute("DELETE FROM audit", [])).unwrap();
    assert!(closure.is_err(), "a writer closure deleted audit rows: {closure:?}");
    assert_eq!(fx.audit_rows(), before);
}

/// G4b: an `also` step that ignores the error of its refused write of `audit` and returns `Ok` still fails the whole
/// write with `audit_read_only`: its ops roll back.
#[test]
fn an_also_step_that_ignores_the_refusal_fails_the_write() {
    let fx = open();
    let before = fx.audit_rows();
    let refused = fx
        .db
        .system_write(vec![insert("i2", "second")], |tx| {
            let _ignored = tx.execute("DELETE FROM audit", []);
            Ok(())
        })
        .unwrap_err();
    assert_eq!(refused.code(), "audit_read_only", "{refused}");
    assert_eq!(fx.title("i2"), None);
    assert_eq!(fx.audit_rows(), before);
    // The mark of the refusal does not reach the next write.
    fx.db.write_as(&Authority::Full, vec![insert("i3", "third")]).unwrap();
    assert_eq!(fx.title("i3").as_deref(), Some("third"));
}

/// G4c: no code outside the core changes the table `audit` itself: a drop, a rename (then a delete of the renamed rows
/// and a rename back), a trigger on it (SQLite would compile its body into the audit writer's insert), and a TEMP table
/// or a view with its name are refused, in a writer closure and in an `also` step.
#[test]
fn the_table_of_the_audit_log_cannot_be_dropped_renamed_or_given_a_trigger() {
    let fx = open();
    let before = fx.audit_rows();
    for text in [
        "DROP TABLE audit",
        "ALTER TABLE audit RENAME TO audit_old; DELETE FROM audit_old; ALTER TABLE audit_old RENAME TO audit",
        "ALTER TABLE audit ADD COLUMN extra TEXT",
        "CREATE TRIGGER audit_wipe AFTER INSERT ON audit BEGIN DELETE FROM audit; END",
        "CREATE TEMP TRIGGER audit_wipe AFTER INSERT ON main.audit BEGIN SELECT 1; END",
        "CREATE TEMP TABLE audit (id TEXT)",
        "CREATE TEMP VIEW audit AS SELECT 1 AS id",
    ] {
        let closure = fx.db.with_writer(move |conn| conn.execute_batch(text)).unwrap();
        assert!(closure.is_err(), "a writer closure ran {text}");
        let also = fx.db.system_write(Vec::new(), move |tx| tx.execute_batch(text).map_err(WriteError::from)).unwrap_err();
        assert_eq!(also.code(), "audit_read_only", "{text}: {also}");
    }
    assert_eq!(fx.audit_rows(), before);
    // The audit writer still writes after them: no trigger and no shadow table took its insert.
    fx.db.write_as(&Authority::Full, vec![retitle("i1", "second")]).unwrap();
    assert_eq!(fx.audit_rows().len(), before.len() + 1);
}

/// G4d: the stamp of the audit rows is not cached with its pass: a writer closure that prepares the same text (with the
/// statement cache) after a commit is refused.
#[test]
fn the_stamp_statement_of_audit_is_not_found_in_the_cache() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![retitle("i1", "second")]).unwrap();
    let before = fx.audit_rows();
    for text in
        ["UPDATE \"audit\" SET \"_seq\" = ?1, \"_version\" = ?2 WHERE \"id\" = ?3", "UPDATE \"audit\" SET \"_seq\" = ?1 WHERE \"id\" = ?2"]
    {
        let closure = fx.db.with_writer(move |conn| conn.prepare_cached(text).map(|_| ())).unwrap();
        assert!(closure.is_err(), "a writer closure found the cached statement {text}");
    }
    assert_eq!(fx.audit_rows(), before);
}

/// G5: the SQL of a Rust package (`PackageDb::write`) that writes `audit` is refused with `audit_read_only`; its read of
/// `audit` passes (a table of core).
#[test]
fn the_sql_of_a_rust_package_cannot_write_audit() {
    let fx = open();
    let before = fx.audit_rows();
    let access = Arc::new(PackageAccess::new([(demo(), Peers::default())].into()));
    let package = PackageDb::new(fx.db.clone(), PackageScope { package: demo(), private_tables: BTreeSet::new(), access });
    for text in [
        "INSERT INTO audit (id, at, op, collection, record, actor_kind, changes) VALUES ('x', 1, 'create', 'demo/items', 'x', 'system', '{}')",
        "UPDATE audit SET op = 'delete'",
        "DELETE FROM audit",
    ] {
        let refused = package.write(move |tx| tx.execute(text, []).map_err(WriteError::from)).unwrap_err();
        assert!(matches!(refused, WriteError::AuditReadOnly), "{text}: {refused:?}");
    }
    assert_eq!(fx.audit_rows(), before);
    let count: i64 = package.read(|conn| conn.query_row("SELECT count(*) FROM audit", [], |r| r.get(0))).unwrap();
    assert_eq!(count, 1);
}

/// G6: the audit writer still writes, and one trim step (`trim_step`, in the `also` step of a system write) deletes the
/// rows past the newest of a record and those older than its time, at most `limit` of them, as captured deletes that
/// the commit publishes.
#[test]
fn the_audit_writer_and_the_trim_still_write() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![retitle("i1", "second")]).unwrap();
    fx.db.write_as(&Authority::Full, vec![retitle("i1", "third")]).unwrap();
    let id = test_id("i1");
    let all = |op: &str| (op.to_string(), id.clone());
    assert_eq!(fx.audit_rows(), [all("create"), all("update"), all("update")]);

    // A cap of one row: the newest row of the record stays, the two older ones go.
    let cap = TrimCut::Cap { after: Watermark::default(), keep: 1 };
    let (seq, step) = fx.db.system_write(Vec::new(), move |tx| trim_step(tx, cap, 1000)).unwrap();
    assert_eq!((step.deleted, step.examined, step.more), (2, 1, false));
    assert_eq!(fx.audit_rows(), [all("update")]);
    let commits = fx.commits.lock().unwrap().clone();
    let commit = commits.iter().find(|commit| commit.seq == seq).expect("the trim commits");
    let gone = commit.changes.iter().filter(|change| change.collection == audit() && change.new.is_none()).count();
    assert_eq!(gone, 2, "each deleted row reaches the subscribers");

    // Each row is older than the end of time; the limit takes one.
    let (_, step) = fx.db.system_write(Vec::new(), |tx| trim_step(tx, TrimCut::Age { before: i64::MAX }, 1)).unwrap();
    assert_eq!(step.deleted, 1);
    assert_eq!(fx.audit_rows(), []);
}

/// The core schema with `demo/items`, which has the extra fields `fields` (JSON members after a comma) and the read rule
/// `read`, validated.
fn package_schema(fields: &str, read: &str) -> Result<(), String> {
    let json = format!(
        r#"{{"formatVersion":6,"collections":{{"items":{{"fields":{{"title":{{"type":"text","required":false}}{fields}}},"indexes":[],"rules":{{"read":{read},"create":null,"update":null,"delete":null}}}}}}}}"#
    );
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).map_err(|e| e.to_string())?;
    schema.merge(Schema::from_compiled(&demo(), &json).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    schema.validate().map_err(|e| e.to_string())
}

/// G7: a package schema with a relation into `audit`, or a rule whose `_exists` or `_through` names `audit`, is refused
/// at load; the same schema with the core collection `users` in its place passes.
#[test]
fn a_package_schema_cannot_reach_audit() {
    let relation = r#","log":{"type":"relation","target":"audit","required":false,"onDelete":"setNull"}"#;
    let exists = r#"{"_exists":{"_collection":"ferrobase/audit","_on":{"record":{"_field":"id"}}}}"#;
    let through = r#"{"_exists":{"_collection":"items","_on":{"id":{"_field":"id"}},"_through":{"_collection":"ferrobase/audit","_on":{"record":{"_other":"id"},"actor":{"_user":"id"}}}}}"#;
    for (what, fields, read) in [("relation", relation, "{}"), ("_exists", "", exists), ("_through", "", through)] {
        let refused = package_schema(fields, read).unwrap_err();
        assert!(refused.contains("built-in collection audit"), "{what}: {refused}");
    }
    // The twin: the relation to a collection of the package passes.
    let own_relation = r#","log":{"type":"relation","target":"items","required":false,"onDelete":"setNull"}"#;
    package_schema(own_relation, "{}").unwrap();
}
