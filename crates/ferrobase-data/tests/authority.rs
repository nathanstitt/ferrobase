//! `Authority` on the write path: the rule steps of `apply` are the three `authorize_*` functions, `can`
//! (`Database::check`) runs the same functions, and full authority skips each rule but no validation.
use std::path::Path;
use std::sync::{Arc, Mutex};

use ferrobase_data::{
    Authority, CheckOperation, CollectionName, Commit, Database, Op, Options, PackageName, Resume, Row, Schema, User, Value, WriteError,
    test_id,
};

mod support;

/// `notes`: each rule is "the row's owner is the user"; `pinned` is writable by an admin only. `tags`
/// has a relation to `notes`, for the relation check.
const SCHEMA: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true },
                "pinned": { "type": "bool", "required": true, "default": false, "write": { "_user": { "role": { "_eq": "admin" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "tags": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "required": true, "onDelete": "cascade" }
            },
            "indexes": [],
            "rules": {}
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("app").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("app/notes").unwrap()
}

fn tags() -> CollectionName {
    CollectionName::parse("app/tags").unwrap()
}

fn member(name: &str) -> User {
    User { id: test_id(name).into(), role: "member".into() }
}

fn open_with(dir: &Path, options: Options) -> Database {
    let db = Database::open(&dir.join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn open(dir: &Path) -> Database {
    open_with(dir, Options::default())
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn note(id: &str, owner: &User) -> Row {
    row(&[("id", text(&test_id(id))), ("owner", text(owner.id.as_str())), ("title", text("a"))])
}

fn seed(db: &Database, owner: &User, id: &str) {
    db.write(owner, vec![Op::Insert { collection: notes(), row: note(id, owner) }]).unwrap();
}

/// The stored row, read with full authority.
fn stored(db: &Database, id: &str) -> Option<Row> {
    db.get_record(&Authority::Full, &notes(), &test_id(id).into()).unwrap()
}

fn op_of(operation: CheckOperation, record: &Row, set: Option<&Row>) -> Op {
    let id = match record.get("id") {
        Some(Value::Text(id)) => id.as_str().into(),
        other => panic!("a record has no id: {other:?}"),
    };
    match operation {
        CheckOperation::Create => Op::Insert { collection: notes(), row: record.clone() },
        CheckOperation::Update => Op::Update { collection: notes(), id, set: set.cloned().unwrap_or_default() },
        CheckOperation::Delete => Op::Delete { collection: notes(), id },
        CheckOperation::Read => panic!("a read has no write"),
    }
}

/// What a case checks: a new record, or the stored row of `n1` at the time of the case.
enum Record {
    New(Row),
    Stored,
}

/// The fixed table: the user, the operation, the record, the changed fields, and the answer.
fn cases(alice: &User, bob: &User) -> Vec<(User, CheckOperation, Record, Option<Row>, bool)> {
    let pinned = |flag: bool| {
        let mut record = note("n3", alice);
        record.insert("pinned".into(), Value::Bool(flag));
        record
    };
    let set = |pairs: &[(&str, Value)]| Some(row(pairs));
    vec![
        (alice.clone(), CheckOperation::Create, Record::New(note("n2", alice)), None, true),
        (bob.clone(), CheckOperation::Create, Record::New(note("n4", alice)), None, false),
        (alice.clone(), CheckOperation::Create, Record::New(pinned(true)), None, false),
        (bob.clone(), CheckOperation::Update, Record::Stored, set(&[("title", text("b"))]), false),
        // The merged row passes (bob would own it); the stored row does not.
        (bob.clone(), CheckOperation::Update, Record::Stored, set(&[("owner", text(bob.id.as_str()))]), false),
        (alice.clone(), CheckOperation::Update, Record::Stored, set(&[("owner", text(bob.id.as_str()))]), false),
        (alice.clone(), CheckOperation::Update, Record::Stored, set(&[("pinned", Value::Bool(true))]), false),
        (alice.clone(), CheckOperation::Update, Record::Stored, set(&[("title", text("c"))]), true),
        (bob.clone(), CheckOperation::Delete, Record::Stored, None, false),
        (alice.clone(), CheckOperation::Delete, Record::Stored, None, true),
    ]
}

/// `can` gives the answer that the write then proves, and the answer of the table, for each case.
#[test]
fn check_agrees_with_the_write_for_each_operation() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let (alice, bob) = (member("alice"), member("bob"));
    seed(&db, &alice, "n1");
    let mut seen = 0;
    for (user, operation, record, set, expected) in cases(&alice, &bob) {
        let record = match record {
            Record::New(row) => row,
            Record::Stored => stored(&db, "n1").expect("n1 is stored"),
        };
        let answer = db.check(&user, operation, &notes(), &record, set.as_ref()).unwrap();
        assert_eq!(answer, expected, "{operation:?} {set:?}: can");
        let written = db.write(&user, vec![op_of(operation, &record, set.as_ref())]);
        match written {
            Ok(_) => assert!(answer, "{operation:?} passed but can said no"),
            Err(error) if error.code() == "rule_denied" => assert!(!answer, "{operation:?} was denied but can said yes"),
            Err(other) => panic!("{other}"),
        }
        seen += 1;
    }
    assert_eq!(seen, 10, "each case ran");
}

#[test]
fn check_of_a_read_runs_the_read_rule_and_a_missing_rule_is_no() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let (alice, bob) = (member("alice"), member("bob"));
    let record = note("n1", &alice);
    assert!(db.check(&alice, CheckOperation::Read, &notes(), &record, None).unwrap());
    assert!(!db.check(&bob, CheckOperation::Read, &notes(), &record, None).unwrap());
    // `tags` has no rule: each operation is no.
    let tag = row(&[("id", text(&test_id("t1"))), ("note", text(&test_id("n1")))]);
    for operation in [CheckOperation::Read, CheckOperation::Create, CheckOperation::Update, CheckOperation::Delete] {
        assert!(!db.check(&alice, operation, &tags(), &tag, None).unwrap(), "{operation:?}");
    }
}

#[test]
fn check_of_an_update_without_set_runs_the_rule_on_the_record_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let (alice, bob) = (member("alice"), member("bob"));
    let record = note("n1", &alice);
    assert!(db.check(&alice, CheckOperation::Update, &notes(), &record, None).unwrap());
    assert!(!db.check(&bob, CheckOperation::Update, &notes(), &record, None).unwrap());
}

#[test]
fn check_of_an_unknown_collection_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let other = CollectionName::parse("app/other").unwrap();
    let error = db.check(&member("alice"), CheckOperation::Read, &other, &note("n1", &member("alice")), None).unwrap_err();
    assert_eq!(error.code(), "unknown_collection");
}

#[test]
fn full_authority_skips_the_row_rule_and_the_field_write_rules_and_keeps_validation() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let (alice, bob) = (member("alice"), member("bob"));
    // The create rule refuses each row for the system (it is no user), and `pinned` needs an admin.
    let mut first = note("n1", &bob);
    first.insert("pinned".into(), Value::Bool(true));
    db.write_as(&Authority::Full, vec![Op::Insert { collection: notes(), row: first }]).unwrap();
    let n1 = stored(&db, "n1").unwrap();
    assert_eq!((n1["owner"].clone(), n1["pinned"].clone()), (text(bob.id.as_str()), Value::Bool(true)));
    // The update and delete rules: alice is not the owner.
    let set = row(&[("owner", text(alice.id.as_str())), ("pinned", Value::Bool(false))]);
    db.write_as(&Authority::Full, vec![Op::Update { collection: notes(), id: test_id("n1").into(), set }]).unwrap();
    assert_eq!(stored(&db, "n1").unwrap()["owner"], text(alice.id.as_str()));
    // A collection with no rule at all.
    let tag = row(&[("id", text(&test_id("t1"))), ("note", text(&test_id("n1")))]);
    db.write_as(&Authority::Full, vec![Op::Insert { collection: tags(), row: tag }]).unwrap();
    db.write_as(&Authority::Full, vec![Op::Delete { collection: notes(), id: test_id("n1").into() }]).unwrap();
    assert_eq!(stored(&db, "n1"), None);

    // Validation stays: a wrong type, a change of id.
    let mut wrong = note("n2", &bob);
    wrong.insert("title".into(), Value::Int(5));
    let error = db.write_as(&Authority::Full, vec![Op::Insert { collection: notes(), row: wrong }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row", "{error}");
    seed(&db, &alice, "n3");
    let set = row(&[("id", text(&test_id("n9")))]);
    let error = db.write_as(&Authority::Full, vec![Op::Update { collection: notes(), id: test_id("n3").into(), set }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row", "{error}");
}

/// Full authority skips the rules only: a missing required field, an unknown field, a relation to no
/// row, an id that is taken, an unknown collection and a missing row are refused as for a user.
#[test]
fn full_authority_keeps_each_check_of_the_schema_and_of_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let alice = member("alice");
    seed(&db, &alice, "n1");
    let full = |op: Op| db.write_as(&Authority::Full, vec![op]).unwrap_err();
    let missing = row(&[("id", text(&test_id("n2"))), ("owner", text(alice.id.as_str()))]);
    assert_eq!(full(Op::Insert { collection: notes(), row: missing }).code(), "invalid_row");
    let mut unknown_field = note("n2", &alice);
    unknown_field.insert("colour".into(), text("red"));
    assert_eq!(full(Op::Insert { collection: notes(), row: unknown_field }).code(), "invalid_row");
    let dangling = row(&[("id", text(&test_id("t1"))), ("note", text(&test_id("n9")))]);
    let error = full(Op::Insert { collection: tags(), row: dangling });
    // The relation check names the field; the foreign key of SQLite behind it does not.
    assert_eq!(error.code(), "invalid_row");
    assert!(error.to_string().contains("field \"note\""), "{error}");
    assert_eq!(full(Op::Insert { collection: notes(), row: note("n1", &alice) }).code(), "conflict");
    let other = CollectionName::parse("app/other").unwrap();
    assert_eq!(full(Op::Insert { collection: other, row: note("n2", &alice) }).code(), "unknown_collection");
    assert_eq!(full(Op::Delete { collection: notes(), id: test_id("n9").into() }).code(), "not_found");
    let bad_id = row(&[("id", text("not-a-ulid")), ("owner", text(alice.id.as_str())), ("title", text("a"))]);
    assert_eq!(full(Op::Insert { collection: notes(), row: bad_id }).code(), "invalid_row");
}

/// A write with full authority is a commit as a client's write is: `on_commit` gets its change, and a
/// client's delta after the earlier number has the row.
#[test]
fn a_full_authority_write_is_a_commit_that_clients_see() {
    let dir = tempfile::tempdir().unwrap();
    let commits: Arc<Mutex<Vec<Arc<Commit>>>> = Arc::default();
    let sink = commits.clone();
    let on_commit = Box::new(move |commit: Arc<Commit>| sink.lock().unwrap().push(commit));
    let db = open_with(dir.path(), Options { on_commit, ..Options::default() });
    let alice = member("alice");
    let before = db.seq().unwrap();
    let seq = db.write_as(&Authority::Full, vec![Op::Insert { collection: notes(), row: note("n1", &alice) }]).unwrap();
    assert_eq!(seq, before + 1);
    let commits = commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].seq, seq);
    assert_eq!(commits[0].changes.len(), 1);
    assert_eq!(commits[0].changes[0].new.as_ref().map(|row| row["id"].clone()), Some(text(&test_id("n1"))));
    let Resume::Delta(delta) = db.query_delta(&alice, &notes(), None, before).unwrap() else { panic!("a delta") };
    assert_eq!(delta.rows.len(), 1);
    assert_eq!(delta.seq, seq);
}

#[test]
fn a_user_authority_write_is_the_write_of_that_user() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let (alice, bob) = (member("alice"), member("bob"));
    let error = db.write_as(&Authority::User(bob.clone()), vec![Op::Insert { collection: notes(), row: note("n1", &alice) }]).unwrap_err();
    assert_eq!(error, WriteError::RuleDenied { collection: notes(), op: "create" });
    db.write_as(&Authority::User(alice.clone()), vec![Op::Insert { collection: notes(), row: note("n1", &alice) }]).unwrap();
    assert_eq!(Authority::User(alice.clone()).user(), Some(&alice));
    assert_eq!(Authority::Full.user(), None);
}

/// The text of the function `name` in `source`: from `fn name(` to the first line that is `}`.
fn function_text<'a>(source: &'a str, name: &str) -> &'a str {
    let start = source.find(&format!("\nfn {name}(")).unwrap_or_else(|| panic!("no fn {name}"));
    let end = source[start..].find("\n}\n").unwrap_or_else(|| panic!("fn {name} has no end"));
    &source[start..start + end]
}

/// A source test: `apply` calls the three `authorize_*` functions and no rule check of its own.
#[test]
fn apply_has_no_rule_call_of_its_own() {
    let source = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/database.rs")).unwrap();
    let apply = function_text(&source, "apply");
    assert!(apply.len() > 500, "the text of apply is found: {} bytes", apply.len());
    for call in ["authorize_insert(", "authorize_update(", "authorize_delete("] {
        assert!(apply.contains(call), "apply calls {call}");
    }
    for call in ["allow(", "check_field_writes(", "rule_passes(", "update_changes(", "insert_changes("] {
        assert!(!apply.contains(call), "apply has its own {call}");
    }
}

/// How a public entry of the crate that can reach rows is bound to the rules.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Bound {
    /// It takes `&Authority`.
    Authority,
    /// It takes `user: &User`, and the rules of that user apply (decision D4).
    User,
    /// It reads or writes with no rule, by design; the text says why.
    Unruled(&'static str),
    /// It reads no row of a collection.
    NoRows,
}

/// Each public function of `Database`, and each public function of the crate that takes a SQLite
/// connection, with how it is bound to the rules. A new entry fails `each_public_row_access_takes_an_authority`
/// until it is in this table.
const ENTRIES: &[(&str, Bound)] = &[
    ("open", Bound::NoRows),
    (
        "with_writer",
        Bound::Unruled("the migration runner and set-up: the raw writer connection, with capture off; not for serving clients"),
    ),
    ("query", Bound::User),
    ("query_window", Bound::User),
    ("query_ordered", Bound::User),
    ("query_aggregate", Bound::User),
    ("query_ids", Bound::User),
    ("query_window_ids", Bound::User),
    ("query_expanded", Bound::User),
    ("expand_rows", Bound::User),
    ("query_keys", Bound::User),
    ("query_keys_expanded", Bound::User),
    ("query_delta", Bound::User),
    ("query_window_delta", Bound::User),
    ("query_delta_expanded", Bound::User),
    ("query_keys_delta", Bound::User),
    ("query_keys_delta_expanded", Bound::User),
    ("write", Bound::User),
    ("write_keyed", Bound::User),
    ("write_as", Bound::Authority),
    ("check", Bound::User),
    ("get_record", Bound::Authority),
    ("find_records", Bound::Authority),
    ("stored_rows", Bound::Unruled("the `old` rows of a guard: server code reads them with full authority (spec 9.1)")),
    ("schema", Bound::NoRows),
    ("seq", Bound::NoRows),
    ("database_id", Bound::NoRows),
    ("horizon", Bound::NoRows),
    ("raise_horizon", Bound::NoRows),
    ("trim_now", Bound::Unruled("deletes old tombstones and write keys, tables of the server only")),
    ("replace_database_id", Bound::Unruled("writes `_meta` only, for a copy of a data directory")),
];

/// The signatures of the public functions in `text`: of each `impl Database` block (flag `true`), and each
/// other that names `Connection` (flag `false`). The signature is the text from `pub fn` to its body.
fn public_entries(text: &str) -> Vec<(String, String, bool)> {
    let mut entries = Vec::new();
    let mut in_database = false;
    for (index, line) in text.lines().enumerate() {
        if line.starts_with("impl Database {") {
            in_database = true;
        } else if line == "}" {
            in_database = false;
        }
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("pub fn ") else { continue };
        let mut signature = String::new();
        for line in text.lines().skip(index) {
            signature.push_str(line.trim());
            signature.push(' ');
            if line.trim_end().ends_with('{') {
                break;
            }
        }
        let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if in_database || signature.contains("Connection") {
            entries.push((name, signature, in_database));
        }
    }
    entries
}

/// Point 1 of the task: no public entry of the crate reads or writes rows of a collection without an
/// authority or a user, except the entries that the table names and justifies. A signature test: each
/// public function of `Database` and each public function that takes a connection must be in `ENTRIES`,
/// and its signature must hold what the table says. A method of `Database` is public in each module; a
/// free function of a private module counts only when `lib.rs` exports it.
#[test]
fn each_public_row_access_takes_an_authority() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap();
    let mut found = Vec::new();
    for file in std::fs::read_dir(&src).unwrap() {
        let path = file.unwrap().path();
        let module = path.file_stem().unwrap().to_string_lossy().to_string();
        let text = std::fs::read_to_string(&path).unwrap();
        let private = lib.contains(&format!("\nmod {module};"));
        let exported = |name: &str| {
            lib.split(&format!("pub use {module}::")).skip(1).any(|block| block.split(';').next().is_some_and(|block| block.contains(name)))
        };
        for (name, signature, method) in public_entries(&text) {
            if method || !private || exported(&name) {
                found.push((module.clone(), name, signature));
            }
        }
    }
    assert!(found.len() >= ENTRIES.len(), "the scan finds the entries: {found:?}");
    for (module, name, signature) in &found {
        let Some((_, bound)) = ENTRIES.iter().find(|(listed, _)| listed == name) else {
            panic!("{module}::{name} is a public entry that is not in ENTRIES: {signature}");
        };
        match bound {
            Bound::Authority => assert!(signature.contains("authority: &Authority"), "{name}: {signature}"),
            Bound::User => assert!(signature.contains("user: &User"), "{name}: {signature}"),
            Bound::Unruled(why) => assert!(!why.is_empty()),
            Bound::NoRows => assert!(!signature.contains("Vec<Op>") && !signature.contains("Expr"), "{name}: {signature}"),
        }
    }
    for (listed, _) in ENTRIES {
        assert!(found.iter().any(|(_, name, _)| name == listed), "{listed} is in ENTRIES and not in the crate");
    }
}
