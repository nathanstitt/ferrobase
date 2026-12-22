//! `Database::check` (`can` and `authorize` of server code) reads the stored row by the id of the record,
//! with full authority, and runs the rule steps of the write on it: its answer is the answer of the write
//! (or of the read), whatever the caller's copy of the row holds. Also the rules with `_exists`, for each read
//! and write of server code.
use std::path::Path;

use ferrobase_data::{
    Authority, CheckOperation, CollectionName, Database, Op, Options, PackageName, Row, RowId, Schema, User, Value, test_id,
};

use crate::support;

/// `notes`: a user reads their own rows (an admin reads each row), creates and deletes their own rows, and
/// updates their own rows while `approved_by` is null. `approved_by` is readable by an admin only, so a
/// member's copy of the row lacks it.
///
/// `docs` has rules with `_exists`: a member of the doc's project reads it; an editor of the project creates
/// and updates it. `members` and `projects` have no rule for users: the tests write them with full authority.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true },
                "approved_by": { "type": "text", "required": false, "read": { "_user": { "role": { "_eq": "admin" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "_user": { "role": { "_eq": "admin" } } }] },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } }, "approved_by": { "_is_null": true } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "projects": { "fields": { "name": { "type": "text", "required": false } }, "indexes": [], "rules": {} },
        "members": {
            "fields": {
                "user": { "type": "text", "required": true },
                "project": { "type": "relation", "target": "projects", "required": true, "onDelete": "cascade" },
                "editor": { "type": "bool", "required": true, "default": false }
            },
            "indexes": [],
            "rules": {}
        },
        "docs": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "required": true, "onDelete": "cascade" },
                "title": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" }, "editor": true } } },
                "update": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" }, "editor": true } } }
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{short}")).unwrap()
}

fn notes() -> CollectionName {
    name("notes")
}

fn docs() -> CollectionName {
    name("docs")
}

fn user(name: &str, role: &str) -> User {
    ferrobase_data::test_user(test_id(name), role)
}

fn alice() -> User {
    user("alice", "member")
}

fn bob() -> User {
    user("bob", "member")
}

fn admin() -> User {
    user("admin", "admin")
}

fn open(dir: &Path) -> Database {
    let db =
        Database::open(&dir.join("data"), schema(), Options { durability: ferrobase_data::Durability::Off, ..Options::default() }).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn id(name: &str) -> RowId {
    RowId::from(test_id(name).as_str())
}

fn full(db: &Database, ops: Vec<Op>) {
    db.write_as(&Authority::Full, ops).unwrap();
}

/// `n1`: alice's, `approved_by` null. `n2`: alice's, approved by the admin (hidden from alice). `n3`: bob's.
fn seed_notes(db: &Database) {
    let note = |name: &str, owner: &User, approved: Value| Op::Insert {
        collection: notes(),
        row: row(&[("id", text(&test_id(name))), ("owner", text(owner.id.as_str())), ("title", text("t")), ("approved_by", approved)]),
    };
    full(db, vec![note("n1", &alice(), Value::Null), note("n2", &alice(), text(admin().id.as_str())), note("n3", &bob(), Value::Null)]);
}

/// The example of the review: alice reads her approved row as herself (no `approved_by` in her copy) and asks
/// `can` with that copy. The stored row has `approved_by`, so the update rule refuses, as the write does.
#[test]
fn check_reads_the_stored_row_not_the_record_of_the_caller() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    seed_notes(&db);
    let copy = db.get_record(&Authority::User(alice()), &notes(), &id("n2")).unwrap().unwrap();
    assert!(!copy.contains_key("approved_by"), "the copy is projected: {copy:?}");
    assert!(!db.check(&alice(), CheckOperation::Update, &notes(), &copy, None).unwrap());
    let title = row(&[("title", text("b"))]);
    assert!(!db.check(&alice(), CheckOperation::Update, &notes(), &copy, Some(&title)).unwrap());
    let written = db.write(&alice(), vec![Op::Update { collection: notes(), id: id("n2"), set: title }]).unwrap_err();
    assert_eq!(written.code(), "rule_denied");
    // A forged copy: bob's row with alice as the owner. The stored owner is bob.
    let forged = row(&[("id", text(&test_id("n3"))), ("owner", text(alice().id.as_str())), ("title", text("t"))]);
    for operation in [CheckOperation::Read, CheckOperation::Update, CheckOperation::Delete] {
        assert!(!db.check(&alice(), operation, &notes(), &forged, None).unwrap(), "{operation:?}");
    }
}

/// Review M1 (spec 8.10): a check whose read a stop round of the WAL ceiling stopped is `server_busy`, not `storage`,
/// so that the caller can send it again. Mutation: `check` maps each read error to `storage` → the code is `storage`.
#[test]
fn a_check_that_a_stop_round_stopped_is_server_busy() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    seed_notes(&db);
    let record = row(&[("id", text(&test_id("n1")))]);
    db.script_reads_for_tests(&[true]);
    let stopped = db.check(&alice(), CheckOperation::Read, &notes(), &record, None).unwrap_err();
    assert_eq!(stopped.code(), "server_busy", "{stopped}");
    // The next check reads again.
    assert!(db.check(&alice(), CheckOperation::Read, &notes(), &record, None).unwrap());
}

#[test]
fn a_record_with_no_id_or_a_bad_id_is_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    seed_notes(&db);
    let no_id = row(&[("owner", text(alice().id.as_str())), ("title", text("t"))]);
    let bad_id = row(&[("id", text("not-a-ulid")), ("owner", text(alice().id.as_str()))]);
    let number_id = row(&[("id", Value::Int(5))]);
    for record in [&no_id, &bad_id, &number_id] {
        // `Create` takes the record as its candidate row: its id is checked after the rules, as in the write.
        for operation in [CheckOperation::Read, CheckOperation::Update, CheckOperation::Delete] {
            let error = db.check(&alice(), operation, &notes(), record, None).unwrap_err();
            assert_eq!(error.code(), "invalid_row", "{operation:?} {record:?}");
        }
    }
}

/// What the write of a check does, for the property.
#[derive(Debug, Clone, Copy)]
enum Probe {
    Read,
    UpdateNoSet,
    UpdateTitle,
    UpdateOwnerToBob,
    UpdateApprovedToNull,
    Delete,
}

impl Probe {
    fn operation(self) -> CheckOperation {
        match self {
            Probe::Read => CheckOperation::Read,
            Probe::Delete => CheckOperation::Delete,
            _ => CheckOperation::Update,
        }
    }

    fn set(self) -> Option<Row> {
        match self {
            Probe::UpdateTitle => Some(row(&[("title", text("b"))])),
            Probe::UpdateOwnerToBob => Some(row(&[("owner", text(bob().id.as_str()))])),
            Probe::UpdateApprovedToNull => Some(row(&[("approved_by", Value::Null)])),
            Probe::Read | Probe::UpdateNoSet | Probe::Delete => None,
        }
    }
}

/// For each user, row (with hidden fields, refused, absent) and operation of the fixture, `check` equals
/// whether the write (or the read) as that user succeeds. Each case runs on a new database, after `check`.
/// `check` gets the copy that a caller can hold (the user's projected row, or the full row, or only the id),
/// and each copy gives the same answer.
#[test]
fn check_equals_the_write_for_each_user_row_and_operation() {
    let probes = [Probe::Read, Probe::UpdateNoSet, Probe::UpdateTitle, Probe::UpdateOwnerToBob, Probe::UpdateApprovedToNull, Probe::Delete];
    let (mut seen, mut yes, mut no) = (0, 0, 0);
    for user in [alice(), bob(), admin()] {
        for note in ["n1", "n2", "n3", "n9"] {
            for probe in probes {
                let dir = ferrobase_testlog::private_tempdir();
                let db = open(dir.path());
                seed_notes(&db);
                let only_id = row(&[("id", text(&test_id(note)))]);
                let copies: Vec<Row> = [
                    db.get_record(&Authority::User(user.clone()), &notes(), &id(note)).unwrap(),
                    db.get_record(&Authority::Full, &notes(), &id(note)).unwrap(),
                    Some(only_id),
                ]
                .into_iter()
                .flatten()
                .collect();
                let set = probe.set();
                let answers: Vec<bool> =
                    copies.iter().map(|copy| db.check(&user, probe.operation(), &notes(), copy, set.as_ref()).unwrap()).collect();
                assert!(answers.windows(2).all(|pair| pair[0] == pair[1]), "{user:?} {note} {probe:?}: {answers:?}");
                let answer = answers[0];
                let proved = match probe {
                    Probe::Read => db.get_record(&Authority::User(user.clone()), &notes(), &id(note)).unwrap().is_some(),
                    Probe::Delete => outcome(db.write(&user, vec![Op::Delete { collection: notes(), id: id(note) }])),
                    _ => outcome(db.write(&user, vec![Op::Update { collection: notes(), id: id(note), set: set.unwrap_or_default() }])),
                };
                assert_eq!(answer, proved, "{user:?} {note} {probe:?}");
                if answer {
                    yes += 1;
                } else {
                    no += 1;
                }
                seen += 1;
            }
        }
    }
    assert_eq!(seen, 72, "each case ran");
    assert!(yes > 0 && no > 0, "the table has both answers: {yes} yes, {no} no");
}

/// `true` for a write that passed; `false` for one that a rule refused or that found no row.
fn outcome(written: Result<u64, ferrobase_data::WriteError>) -> bool {
    match written {
        Ok(_) => true,
        Err(error) if matches!(error.code(), "rule_denied" | "not_found") => false,
        Err(other) => panic!("{other}"),
    }
}

/// `p1` with alice as an editor and bob as a member (not an editor); `p2` with no member. `d1` in `p1`,
/// `d2` in `p2`.
fn seed_docs(db: &Database) {
    let project = |key: &str| Op::Insert { collection: name("projects"), row: row(&[("id", text(&test_id(key))), ("name", text(key))]) };
    let member = |key: &str, user: &User, project: &str, editor: bool| Op::Insert {
        collection: name("members"),
        row: row(&[
            ("id", text(&test_id(key))),
            ("user", text(user.id.as_str())),
            ("project", text(&test_id(project))),
            ("editor", Value::Bool(editor)),
        ]),
    };
    full(db, vec![project("p1"), project("p2"), member("m1", &alice(), "p1", true), member("m2", &bob(), "p1", false)]);
    full(db, vec![doc("d1", "p1"), doc("d2", "p2")]);
}

fn doc(name: &str, project: &str) -> Op {
    Op::Insert { collection: docs(), row: row(&[("id", text(&test_id(name))), ("project", text(&test_id(project))), ("title", text("t"))]) }
}

fn ids(rows: &[Row]) -> Vec<Value> {
    rows.iter().map(|row| row["id"].clone()).collect()
}

#[test]
fn a_read_rule_with_exists_holds_for_find_get_and_check() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    seed_docs(&db);
    let carol = user("carol", "member");
    for (who, expected) in [(alice(), vec!["d1"]), (bob(), vec!["d1"]), (carol.clone(), vec![])] {
        let authority = Authority::User(who.clone());
        let found = db.find_records(&authority, &docs(), None, &[], None).unwrap();
        let wanted: Vec<Value> = expected.iter().map(|name| text(&test_id(name))).collect();
        assert_eq!(ids(&found), wanted, "{who:?}");
        for name in ["d1", "d2"] {
            let readable = expected.contains(&name);
            assert_eq!(db.get_record(&authority, &docs(), &id(name)).unwrap().is_some(), readable, "{who:?} {name}");
            let record = row(&[("id", text(&test_id(name)))]);
            assert_eq!(db.check(&who, CheckOperation::Read, &docs(), &record, None).unwrap(), readable, "{who:?} {name}");
        }
    }
    assert_eq!(db.find_records(&Authority::Full, &docs(), None, &[], None).unwrap().len(), 2);
}

#[test]
fn a_write_rule_with_exists_holds_for_check_and_a_user_write() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    seed_docs(&db);
    let set = row(&[("title", text("b"))]);
    let d1 = row(&[("id", text(&test_id("d1")))]);
    let update =
        |who: &User| db.write_as(&Authority::User(who.clone()), vec![Op::Update { collection: docs(), id: id("d1"), set: set.clone() }]);
    // Alice is an editor of p1; bob is a member only.
    assert!(db.check(&alice(), CheckOperation::Update, &docs(), &d1, Some(&set)).unwrap());
    assert!(!db.check(&bob(), CheckOperation::Update, &docs(), &d1, Some(&set)).unwrap());
    assert_eq!(update(&bob()).unwrap_err().code(), "rule_denied");
    update(&alice()).unwrap();
    // Moving a doc to a project where the user is no editor: the merged row fails the rule.
    let away = row(&[("project", text(&test_id("p2")))]);
    assert!(!db.check(&alice(), CheckOperation::Update, &docs(), &d1, Some(&away)).unwrap());
    let moved = db.write_as(&Authority::User(alice()), vec![Op::Update { collection: docs(), id: id("d1"), set: away }]);
    assert_eq!(moved.unwrap_err().code(), "rule_denied");
    // The create rule (the candidate row is not in the table).
    let new_doc = |name: &str, project: &str| match doc(name, project) {
        Op::Insert { row, .. } => row,
        _ => unreachable!(),
    };
    assert!(db.check(&alice(), CheckOperation::Create, &docs(), &new_doc("d3", "p1"), None).unwrap());
    assert!(!db.check(&bob(), CheckOperation::Create, &docs(), &new_doc("d4", "p1"), None).unwrap());
    assert!(!db.check(&alice(), CheckOperation::Create, &docs(), &new_doc("d5", "p2"), None).unwrap());
    db.write_as(&Authority::User(alice()), vec![doc("d3", "p1")]).unwrap();
    assert_eq!(db.write_as(&Authority::User(bob()), vec![doc("d4", "p1")]).unwrap_err().code(), "rule_denied");
    assert_eq!(db.write_as(&Authority::User(alice()), vec![doc("d5", "p2")]).unwrap_err().code(), "rule_denied");
}
