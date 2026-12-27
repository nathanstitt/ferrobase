//! The uninstall of a package removes the audit rows of its collections (design
//! `docs/specs/2026-12-22-audit-core-design.md`, plan Task 8): `owned_on` counts them, `uninstall_on` deletes them in
//! the caller's transaction, and the rows of another package stay.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::audit_fixture;
use crate::support;

use ferrobase_data::{
    AuditEntry, AuditSet, Authority, CollectionName, Database, Op, Options, PackageName, Row, Schema, Value, test_id,
    uninstall::{owned_on, uninstall_on},
};

/// One collection `items` with a field `title`; each user may write it.
const ITEMS: &str = r#"{"formatVersion":7,"collections":{
    "items":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

/// `items` and `gone`, each with a field `title`; each user may write them.
const ITEMS_AND_GONE: &str = r#"{"formatVersion":7,"collections":{
    "items":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "gone":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

/// `_secrets` as the auth crate makes it on a real server: `uninstall_on` deletes the package's secrets.
const SECRETS: &str = r#"CREATE TABLE "_secrets" ("key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL) STRICT;"#;

fn package(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn address(text: &str) -> CollectionName {
    CollectionName::parse(text).unwrap()
}

/// `demo/items` and `other/items`, both registered with `title`.
fn schema() -> Schema {
    schema_of(&[("demo", ITEMS), ("other", ITEMS)], &["demo/items", "other/items"])
}

/// The core schema and each `(package, compiled schema)` of `packages`; each collection of `audited` is registered with
/// `title`.
fn schema_of(packages: &[(&str, &str)], audited: &[&str]) -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &audit_fixture::core_audit()).unwrap();
    for (name, compiled) in packages {
        schema.merge(Schema::from_compiled(&package(name), compiled).unwrap()).unwrap();
    }
    let entry =
        || AuditEntry { fields: vec!["title".into()], redact: Vec::new(), parent: None, readers: ferrobase_data::AuditReaders::Rule };
    schema.set_audit(AuditSet::new(audited.iter().map(|collection| (address(collection), entry()))));
    schema.validate().unwrap();
    schema
}

struct Fx {
    db: Database,
    _dir: tempfile::TempDir,
}

/// Two audit rows of `demo/items` (a create and an update of `d1`) and one of `other/items` (a create of `o1`).
fn open() -> Fx {
    let fx = open_with(schema());
    fx.db.write_as(&Authority::Full, vec![insert("demo/items", "d1", "one"), insert("other/items", "o1", "uno")]).unwrap();
    let set: Row = [("title".to_string(), Value::Text("two".into()))].into();
    fx.db.write_as(&Authority::Full, vec![Op::Update { collection: address("demo/items"), id: test_id("d1").into(), set }]).unwrap();
    fx
}

/// A database of `schema` with its tables and `_secrets`, and no row.
fn open_with(schema: Schema) -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let ddl = support::ddl(&schema);
    let db = Database::open(&dir.path().join("data"), schema, options).unwrap();
    db.with_writer(move |conn| {
        conn.execute_batch(&ddl)?;
        conn.execute_batch(SECRETS)
    })
    .unwrap()
    .unwrap();
    Fx { db, _dir: dir }
}

fn insert(collection: &str, short: &str, title: &str) -> Op {
    let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("title".to_string(), Value::Text(title.into()))].into();
    Op::Insert { collection: address(collection), row }
}

impl Fx {
    /// The `(collection, op, record)` of each stored audit row, sorted.
    fn audit_rows(&self) -> Vec<(String, String, String)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT collection, op, record FROM audit ORDER BY collection, op, record")?;
                statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
            })
            .unwrap()
    }
}

fn row(collection: &str, op: &str, short: &str) -> (String, String, String) {
    (collection.to_string(), op.to_string(), test_id(short))
}

/// `owned_on` counts the audit rows of the package's collections; `uninstall_on` deletes them and reports the count;
/// the row of `other` stays.
#[test]
fn an_uninstall_removes_the_audit_rows_of_the_package() {
    let fx = open();
    let all = vec![row("demo/items", "create", "d1"), row("demo/items", "update", "d1"), row("other/items", "create", "o1")];
    assert_eq!(fx.audit_rows(), all, "the rows before the uninstall");
    let collections = vec![address("demo/items")];
    let owned = fx.db.read_for_tests(move |conn| Ok(owned_on(conn, &package("demo"), &collections))).unwrap().unwrap();
    assert_eq!(owned.core_rows.get("audit"), Some(&2), "{:?}", owned.core_rows);
    let report = fx
        .db
        .with_writer(|conn| {
            let tx = conn.transaction().unwrap();
            let report = uninstall_on(&tx, &package("demo"), &[address("demo/items")], &[], 0).unwrap();
            tx.commit().unwrap();
            report
        })
        .unwrap();
    assert_eq!(report.deleted.get("audit"), Some(&2), "{:?}", report.deleted);
    assert_eq!(fx.audit_rows(), [row("other/items", "create", "o1")], "only the row of `other` stays");
}

/// The delete is in the caller's transaction: a rolled-back uninstall leaves each audit row.
#[test]
fn a_rolled_back_uninstall_keeps_the_audit_rows() {
    let fx = open();
    let before = fx.audit_rows();
    let deleted = fx
        .db
        .with_writer(|conn| {
            let tx = conn.transaction().unwrap();
            let report = uninstall_on(&tx, &package("demo"), &[address("demo/items")], &[], 0).unwrap();
            drop(tx);
            report.deleted.get("audit").copied()
        })
        .unwrap();
    assert_eq!(deleted, Some(2), "the uninstall deleted the rows in its transaction");
    assert_eq!(fx.audit_rows(), before, "the rollback keeps them");
}

/// The rows go by the address range of the package, not by its current collections: a row of `demo/gone` (a collection
/// that an earlier version of `demo` dropped, so not in the list) is counted and goes, and a row of `demox/items` (a
/// package whose name starts with `demo`) stays.
#[test]
fn an_uninstall_removes_the_rows_of_a_dropped_collection_and_keeps_another_package_with_the_prefix() {
    let schema = schema_of(&[("demo", ITEMS_AND_GONE), ("demox", ITEMS)], &["demo/items", "demo/gone", "demox/items"]);
    let fx = open_with(schema);
    let writes = vec![insert("demo/items", "d1", "one"), insert("demo/gone", "g1", "gone"), insert("demox/items", "x1", "ex")];
    fx.db.write_as(&Authority::Full, writes).unwrap();
    let current = vec![address("demo/items")];
    let owned = fx.db.read_for_tests(move |conn| Ok(owned_on(conn, &package("demo"), &current))).unwrap().unwrap();
    assert_eq!(owned.core_rows.get("audit"), Some(&2), "{:?}", owned.core_rows);
    let report = fx
        .db
        .with_writer(|conn| {
            let tx = conn.transaction().unwrap();
            let report = uninstall_on(&tx, &package("demo"), &[address("demo/items")], &[], 0).unwrap();
            tx.commit().unwrap();
            report
        })
        .unwrap();
    assert_eq!(report.deleted.get("audit"), Some(&2), "{:?}", report.deleted);
    assert_eq!(fx.audit_rows(), [row("demox/items", "create", "x1")], "only the row of `demox` stays");
}

/// A package whose current schema has no collection, with an audit row of a collection that an earlier version dropped:
/// `uninstall_on` deletes the row and moves the number up in the caller's transaction, so a cursor from before the
/// uninstall gets a full read.
#[test]
fn an_uninstall_with_no_collection_but_audit_rows_raises_in_its_transaction() {
    let fx = open_with(schema_of(&[("demo", ITEMS_AND_GONE)], &["demo/gone"]));
    fx.db.write_as(&Authority::Full, vec![insert("demo/gone", "g1", "gone")]).unwrap();
    let seq =
        |conn: &rusqlite::Connection| conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get::<_, i64>(0)).unwrap();
    let (before, after, report) = fx
        .db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            let before = seq(&tx);
            let report = uninstall_on(&tx, &package("demo"), &[], &[], 0).unwrap();
            let after = seq(&tx);
            tx.commit().unwrap();
            (before, after, report)
        })
        .unwrap();
    assert_eq!(report.deleted.get("audit"), Some(&1), "{:?}", report.deleted);
    assert!(after > before, "the number moves up in the transaction: {before} then {after}");
    assert_eq!(fx.audit_rows(), Vec::new());
}
