//! The redacted fields of the audit log (audit-read Task 4, ruling R4, security checklist item 6): a change of a field of
//! `redact` writes the marker `{"_redacted": true}` as its old and its new value, never the value, its nullness or its
//! length. A create and a delete write the marker for each redacted field, also for a null value.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::audit_fixture;
use crate::support;

use ferrobase_data::{
    AuditReaders, AuditRegistration, AuditSet, Authority, CollectionName, Database, Op, Options, PackageName, Row, RowId, Schema, Value,
    test_id,
};
use serde_json::json;

/// `demo/items`: `title` is recorded, `secret` (read by an admin only) is redacted, and `note` is not registered.
const DEMO: &str = r#"{"formatVersion":7,"collections":{
    "items":{"fields":{
        "title":{"type":"text","required":false},
        "secret":{"type":"text","required":false,"read":{"_user":{"role":{"_eq":"admin"}}}},
        "note":{"type":"text","required":false}
    },"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "vault":{"fields":{
        "secret":{"type":"text","required":false}
    },"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

fn items() -> CollectionName {
    CollectionName::parse("demo/items").unwrap()
}

/// The schema with `demo/items` registered through the checks of a registration: a redacted field may have a read rule.
fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &audit_fixture::core_audit()).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), DEMO).unwrap()).unwrap();
    let registration = AuditRegistration {
        package: PackageName::parse("demo").unwrap(),
        collection: "items".into(),
        fields: vec!["title".into()],
        redact: vec!["secret".into()],
        parent: None,
        readers: AuditReaders::Rule,
    };
    let vault = AuditRegistration { collection: "vault".into(), fields: Vec::new(), ..registration.clone() };
    let set = AuditSet::checked(&schema, &[registration, vault]).expect("a redacted field with a read rule is accepted");
    schema.set_audit(set);
    schema.validate().unwrap();
    schema
}

fn open() -> (Database, tempfile::TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    (db, dir)
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn insert(short: &str, pairs: &[(&str, &str)]) -> Op {
    let mut row: Row = [("id".to_string(), text(&test_id(short)))].into();
    row.extend(pairs.iter().map(|(field, value)| ((*field).to_string(), text(value))));
    Op::Insert { collection: items(), row }
}

fn set(short: &str, field: &str, value: Value) -> Op {
    Op::Update { collection: items(), id: RowId::from(test_id(short)), set: [(field.to_string(), value)].into() }
}

/// The `changes` text of each audit row of the commit `seq`, as stored.
fn changes_at(db: &Database, seq: u64) -> Vec<String> {
    let seq = i64::try_from(seq).unwrap();
    db.with_writer(move |conn| {
        let mut statement = conn.prepare("SELECT changes FROM audit WHERE _seq = ?1 ORDER BY record").unwrap();
        statement.query_map([seq], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    })
    .unwrap()
}

/// The one audit row of the commit `seq`, as JSON. Its text has none of `hidden`.
fn one_change(db: &Database, seq: u64, hidden: &[&str]) -> serde_json::Value {
    let [stored] = changes_at(db, seq).try_into().expect("one audit row");
    for value in hidden {
        assert!(!stored.contains(value), "the audit row holds the redacted value {value:?}: {stored}");
    }
    serde_json::from_str(&stored).unwrap()
}

fn marker() -> serde_json::Value {
    json!([{ "_redacted": true }, { "_redacted": true }])
}

/// X5 (fix round 1): a registration with only redacted fields writes a row of the marker on a create, an update and a
/// delete.
#[test]
fn a_registration_with_only_redacted_fields_writes_the_marker() {
    let (db, _dir) = open();
    let vault = CollectionName::parse("demo/vault").unwrap();
    let row: Row = [("id".to_string(), text(&test_id("v1"))), ("secret".to_string(), text("hunter2"))].into();
    let seq = db.write_as(&Authority::Full, vec![Op::Insert { collection: vault.clone(), row }]).unwrap();
    assert_eq!(one_change(&db, seq, &["hunter2"]), json!({ "secret": marker() }));
    let values = [("secret".to_string(), text("other"))].into();
    let update = Op::Update { collection: vault.clone(), id: RowId::from(test_id("v1")), set: values };
    let seq = db.write_as(&Authority::Full, vec![update]).unwrap();
    assert_eq!(one_change(&db, seq, &["hunter2", "other"]), json!({ "secret": marker() }));
    let seq = db.write_as(&Authority::Full, vec![Op::Delete { collection: vault, id: RowId::from(test_id("v1")) }]).unwrap();
    assert_eq!(one_change(&db, seq, &["other"]), json!({ "secret": marker() }));
}

/// X1: an update of a redacted field with a read rule writes a row with the marker and no value; an update of a
/// recorded field writes its values and no key of the redacted field.
#[test]
fn an_update_of_a_redacted_field_writes_the_marker_and_no_value() {
    let (db, _dir) = open();
    db.write_as(&Authority::Full, vec![insert("u1", &[("title", "first"), ("secret", "hunter2")])]).unwrap();

    let seq = db.write_as(&Authority::Full, vec![set("u1", "secret", text("swordfish"))]).unwrap();
    assert_eq!(one_change(&db, seq, &["hunter2", "swordfish"]), json!({ "secret": marker() }));

    // A change to null shows no nullness.
    let seq = db.write_as(&Authority::Full, vec![set("u1", "secret", Value::Null)]).unwrap();
    assert_eq!(one_change(&db, seq, &["swordfish"]), json!({ "secret": marker() }));

    let seq = db.write_as(&Authority::Full, vec![set("u1", "title", text("second"))]).unwrap();
    assert_eq!(one_change(&db, seq, &[]), json!({ "title": ["first", "second"] }));
}

/// X2: a create and a delete write the marker for each redacted field, with a value and with none (ruling R4: the marker
/// hides the nullness); an update of no registered field and an update to the same value write no row.
#[test]
fn a_create_a_delete_and_an_update_of_no_field_write_no_value() {
    let (db, _dir) = open();

    let seq = db.write_as(&Authority::Full, vec![insert("c1", &[("title", "kept"), ("secret", "hunter2")])]).unwrap();
    assert_eq!(one_change(&db, seq, &["hunter2"]), json!({ "title": [null, "kept"], "secret": marker() }));
    let seq = db.write_as(&Authority::Full, vec![insert("c2", &[("title", "bare")])]).unwrap();
    assert_eq!(one_change(&db, seq, &[]), json!({ "title": [null, "bare"], "secret": marker() }));

    let seq = db.write_as(&Authority::Full, vec![set("c1", "note", text("free"))]).unwrap();
    assert_eq!(changes_at(&db, seq), Vec::<String>::new(), "an update of no registered field");
    let seq = db.write_as(&Authority::Full, vec![set("c1", "secret", text("hunter2"))]).unwrap();
    assert_eq!(changes_at(&db, seq), Vec::<String>::new(), "an update to the same value");

    let seq = db.write_as(&Authority::Full, vec![Op::Delete { collection: items(), id: RowId::from(test_id("c1")) }]).unwrap();
    assert_eq!(one_change(&db, seq, &["hunter2"]), json!({ "title": ["kept", null], "secret": marker() }));
    let seq = db.write_as(&Authority::Full, vec![Op::Delete { collection: items(), id: RowId::from(test_id("c2")) }]).unwrap();
    assert_eq!(one_change(&db, seq, &[]), json!({ "title": ["bare", null], "secret": marker() }));
}
