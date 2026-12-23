//! The uninstall of a package removes the audit rows of its collections (design
//! `docs/specs/2026-12-22-audit-core-design.md`, plan Task 8): `owned_on` counts them, `uninstall_on` deletes them in
//! the caller's transaction, and the rows of another package stay.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::support;

use ferrobase_data::{
    AuditEntry, AuditSet, Authority, CollectionName, Database, Op, Options, PackageName, Row, Schema, Value, test_id,
    uninstall::{owned_on, uninstall_on},
};

/// The core collection `audit`, as `crates/ferrobase/core/schema.compiled.json` has it (its read rule aside).
const CORE: &str = r#"{"formatVersion":6,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete"],"required":true},"collection":{"type":"text","required":true},"record":{"type":"text","required":true},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":true}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

/// One collection `items` with a field `title`; each user may write it.
const ITEMS: &str = r#"{"formatVersion":6,"collections":{
    "items":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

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
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&package("demo"), ITEMS).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&package("other"), ITEMS).unwrap()).unwrap();
    let entry = || AuditEntry { fields: vec!["title".into()], parent: None };
    schema.set_audit(AuditSet::new([(address("demo/items"), entry()), (address("other/items"), entry())]));
    schema.validate().unwrap();
    schema
}

struct Fx {
    db: Database,
    _dir: tempfile::TempDir,
}

/// Two audit rows of `demo/items` (a create and an update of `d1`) and one of `other/items` (a create of `o1`).
fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| {
        conn.execute_batch(&ddl)?;
        conn.execute_batch(SECRETS)
    })
    .unwrap()
    .unwrap();
    db.write_as(&Authority::Full, vec![insert("demo/items", "d1", "one"), insert("other/items", "o1", "uno")]).unwrap();
    let set: Row = [("title".to_string(), Value::Text("two".into()))].into();
    db.write_as(&Authority::Full, vec![Op::Update { collection: address("demo/items"), id: test_id("d1").into(), set }]).unwrap();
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
