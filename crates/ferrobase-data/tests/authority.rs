//! `Authority` on the write path: the rule steps of `apply` are the three `authorize_*` functions, `can`
//! (`Database::check`) runs the same functions, and full authority skips each rule but no validation.
use std::path::Path;
use std::sync::{Arc, Mutex};

use ferrobase_data::{
    Authority, CheckOperation, CollectionName, Commit, Database, Op, Options, PackageName, Resume, Row, Schema, User, Value, WriteError,
    test_id,
};

use crate::scan;
use crate::support;

/// `notes`: each rule is "the row's owner is the user"; `pinned` is writable by an admin only. `tags`
/// has a relation to `notes`, for the relation check.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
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
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn tags() -> CollectionName {
    CollectionName::parse("demo/tags").unwrap()
}

fn member(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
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
        // bob cannot read alice's row: the write is `not_found` before the update rule runs (the merged row would pass,
        // bob would own it). `can` says no.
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
    let dir = ferrobase_testlog::private_tempdir();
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
        // A row that the user cannot read is `not_found` (no existence oracle); a row that the user can read and
        // may not write is `rule_denied`.
        let readable = db.check(&user, CheckOperation::Read, &notes(), &record, None).unwrap();
        match written {
            Ok(_) => assert!(answer, "{operation:?} passed but can said no"),
            Err(error) if error.code() == "rule_denied" => {
                assert!(!answer, "{operation:?} was denied but can said yes");
                assert!(readable || operation == CheckOperation::Create, "{operation:?}: rule_denied for a row that the user cannot read");
            }
            Err(error) if error.code() == "not_found" => {
                assert!(!answer, "{operation:?} was not found but can said yes");
                assert!(!readable && operation != CheckOperation::Create, "{operation:?}: not_found for a row that the user can read");
            }
            Err(other) => panic!("{other}"),
        }
        seen += 1;
    }
    assert_eq!(seen, 10, "each case ran");
}

#[test]
fn check_of_a_read_runs_the_read_rule_and_a_missing_rule_is_no() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let (alice, bob) = (member("alice"), member("bob"));
    seed(&db, &alice, "n1");
    let record = note("n1", &alice);
    assert!(db.check(&alice, CheckOperation::Read, &notes(), &record, None).unwrap());
    assert!(!db.check(&bob, CheckOperation::Read, &notes(), &record, None).unwrap());
    // `tags` has no rule: each operation is no, also on a stored row.
    let tag = row(&[("id", text(&test_id("t1"))), ("note", text(&test_id("n1")))]);
    db.write_as(&Authority::Full, vec![Op::Insert { collection: tags(), row: tag.clone() }]).unwrap();
    for operation in [CheckOperation::Read, CheckOperation::Create, CheckOperation::Update, CheckOperation::Delete] {
        assert!(!db.check(&alice, operation, &tags(), &tag, None).unwrap(), "{operation:?}");
    }
}

#[test]
fn check_of_an_update_without_set_runs_the_rule_on_the_stored_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let (alice, bob) = (member("alice"), member("bob"));
    seed(&db, &alice, "n1");
    let record = note("n1", &alice);
    assert!(db.check(&alice, CheckOperation::Update, &notes(), &record, None).unwrap());
    assert!(!db.check(&bob, CheckOperation::Update, &notes(), &record, None).unwrap());
}

#[test]
fn check_of_an_unknown_collection_is_an_error() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let other = CollectionName::parse("demo/other").unwrap();
    let error = db.check(&member("alice"), CheckOperation::Read, &other, &note("n1", &member("alice")), None).unwrap_err();
    assert_eq!(error.code(), "unknown_collection");
}

#[test]
fn full_authority_skips_the_row_rule_and_the_field_write_rules_and_keeps_validation() {
    let dir = ferrobase_testlog::private_tempdir();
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
    let dir = ferrobase_testlog::private_tempdir();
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
    let other = CollectionName::parse("demo/other").unwrap();
    assert_eq!(full(Op::Insert { collection: other, row: note("n2", &alice) }).code(), "unknown_collection");
    assert_eq!(full(Op::Delete { collection: notes(), id: test_id("n9").into() }).code(), "not_found");
    let bad_id = row(&[("id", text("not-a-ulid")), ("owner", text(alice.id.as_str())), ("title", text("a"))]);
    assert_eq!(full(Op::Insert { collection: notes(), row: bad_id }).code(), "invalid_row");
}

/// A write with full authority is a commit as a client's write is: `on_commit` gets its change, and a
/// client's delta after the earlier number has the row.
#[test]
fn a_full_authority_write_is_a_commit_that_clients_see() {
    let dir = ferrobase_testlog::private_tempdir();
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
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let (alice, bob) = (member("alice"), member("bob"));
    let error = db.write_as(&Authority::User(bob.clone()), vec![Op::Insert { collection: notes(), row: note("n1", &alice) }]).unwrap_err();
    assert_eq!(error, WriteError::RuleDenied { collection: notes(), op: "create" });
    db.write_as(&Authority::User(alice.clone()), vec![Op::Insert { collection: notes(), row: note("n1", &alice) }]).unwrap();
    assert_eq!(Authority::User(alice.clone()).user(), Some(&alice));
    assert_eq!(Authority::Full.user(), None);
}

/// The text of the top-level function `name` in `source` (private or `pub(crate)`): from `fn name(` to the first
/// line that is `}`.
fn function_text<'a>(source: &'a str, name: &str) -> &'a str {
    let start = [format!("\nfn {name}("), format!("\npub(crate) fn {name}(")]
        .iter()
        .find_map(|head| source.find(head.as_str()))
        .unwrap_or_else(|| panic!("no fn {name}"));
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
    /// It opens a transaction and returns its handle: each request on the handle carries its own authority
    /// (`TxRequest`), as a request of a hook does.
    Requests,
}

/// Each public entry that the scan finds (`support/scan.rs`), by module path and name, with how it is bound
/// to the rules. A new entry fails `each_public_row_access_takes_an_authority` until it is in this table.
const ENTRIES: &[(&str, Bound)] = &[
    ("database::Database::open", Bound::NoRows),
    (
        "database::Database::with_writer",
        Bound::Unruled("the migration runner and set-up: the raw writer connection, with capture off; not for serving clients"),
    ),
    (
        "database::Database::behind_the_writer",
        Bound::Unruled("test support only (feature `test-support`): a second connection to the file, a fault behind the server"),
    ),
    ("database::Database::query", Bound::User),
    ("database::Database::query_window", Bound::User),
    ("database::Database::query_ordered", Bound::User),
    // Plan remote-cli-1, Task 2: a page of an ordered read with a start after a row, for the `records/query` route.
    ("database::page_read::Database::query_page", Bound::User),
    ("database::dry_run::Database::write_dry_run", Bound::User),
    ("database::Database::query_aggregate", Bound::User),
    ("database::Database::query_ids", Bound::User),
    ("database::Database::query_window_ids", Bound::User),
    ("database::Database::query_expanded", Bound::User),
    ("database::Database::expand_rows", Bound::User),
    ("database::Database::query_keys", Bound::User),
    ("database::Database::query_keys_expanded", Bound::User),
    ("database::Database::query_delta", Bound::User),
    ("database::Database::query_window_delta", Bound::User),
    ("database::Database::query_delta_expanded", Bound::User),
    ("database::Database::query_keys_delta", Bound::User),
    ("database::Database::query_keys_delta_expanded", Bound::User),
    ("database::Database::write", Bound::User),
    ("database::Database::write_keyed", Bound::User),
    (
        "database::Database::stored_answer",
        Bound::Unruled("reads `_writes` only (the stored answer of the user's own write key), a table of the server"),
    ),
    (
        "database::Database::store_refusal_for",
        Bound::Unruled("writes `_writes` only (a refusal under the user's own write key), a table of the server"),
    ),
    // Compares the values of the ops with the limits of the schema, before a guard runs.
    ("database::Database::check_max_bytes", Bound::NoRows),
    ("database::Database::write_as", Bound::Authority),
    ("database::Database::write_unless_gone", Bound::Authority),
    ("database::Database::write_unless_gone_marked", Bound::Authority),
    // A run again of a job write gets the answer that its key stores: the records as the first run got them (plan 2, 2B).
    ("database::Database::write_job_unless_gone", Bound::Authority),
    (
        "database::Database::job_answers_hold",
        Bound::Unruled(
            "reads `_writes` only (the stored answers of the job keys of one job, for the ids of their records), a table of the server",
        ),
    ),
    (
        "database::Database::stored_job_ids",
        Bound::Unruled("reads `_writes` only (the ids that a replaced job key stores for a run again), a table of the server"),
    ),
    (
        "database::Database::stored_job_answer",
        Bound::Unruled(
            "reads `_writes` only (the stored answer of a job key; the authority is part of the key's hash), a table of the server",
        ),
    ),
    (
        "database::Database::stored_job_transaction",
        Bound::Unruled("reads `_writes` only (the stored result of a `db.transaction` of a job run), a table of the server"),
    ),
    (
        "database::Database::store_job_refusal",
        Bound::Unruled("writes `_writes` only (a refusal of a guard under a job key), a table of the server"),
    ),
    ("database::Database::write_keyed_with", Bound::Authority),
    // Plan dav-1b, Task 1: a record write with the versions that its caller read.
    ("database::Database::write_checked", Bound::Authority),
    // Plan dav-2, Task 7 fix round 2: `write_checked` with a step on the same transaction; the ops take the authority, and
    // the caller gives the step its scope (`package_scope::scoped`).
    ("database::Database::write_checked_also", Bound::Authority),
    // Part 1c (the merge of 2026-12-12): a write with the impersonation mark takes its authority as `write_keyed_with`
    // does; the user of `write_keyed_marked` has the rules of that user.
    ("database::Database::write_keyed_marked_with", Bound::Authority),
    ("database::Database::write_keyed_marked_stamped", Bound::Authority),
    ("database::Database::write_keyed_marked", Bound::User),
    (
        "database::Database::system_write",
        Bound::Unruled("the writes of the auth crate (spec 5.4 of 1c): users and the private tables, in the auth scope; no row rule"),
    ),
    (
        "database::Database::system_write_checked",
        Bound::Unruled("`system_write` with a check that runs first in the same transaction (the last superuser, spec 5.4 of 1c)"),
    ),
    (
        "database::Database::offboard_write",
        Bound::Unruled(
            "the user delete of the auth crate (plan offboard): the auth scope for `first`, the ops and `also`, as `system_write`; \
             the steps of each package run in their package scope through `OffboardTx`; no row rule, by design (D2)",
        ),
    ),
    (
        "database::Database::offboard_write_as",
        Bound::Unruled("`offboard_write` whose audit rows record the actor kind that it is given (`cli`, design 4.3); no row rule"),
    ),
    (
        "database::Database::offboard_write_by",
        Bound::Unruled("`offboard_write_as` with the signed-in user of R44 as the caller of its published origin; no row rule"),
    ),
    (
        "offboard::read",
        Bound::Unruled(
            "`OffboardTx::read`: the raw read of an offboard step, under the layer of the step's package (its private tables and \
             the collections that it can address); full authority inside the user delete, no row rule (D2)",
        ),
    ),
    (
        "database::Database::system_write_as",
        Bound::Unruled("`system_write` whose audit rows record the actor kind that it is given (`cli`, design 4.3); no row rule"),
    ),
    (
        "database::Database::system_write_checked_as",
        Bound::Unruled("`system_write_checked` whose audit rows record the actor kind that it is given (design 4.3); no row rule"),
    ),
    (
        "database::Database::install_audit",
        Bound::Unruled("installs the registrations of the audit log on the writer (design 3): it reads and writes no row of a collection"),
    ),
    (
        "database::Database::system_write_seated",
        Bound::Unruled(
            "`system_write_checked` with the cause of the seat check (the kind and the actor of a seat): a full-authority system write in the auth scope; no row rule, only the seat hooks",
        ),
    ),
    // Plan small-fixes-6, Task 3: the caller of an admin route goes in the origin only (the audit actor, the `user` of an
    // `after` hook); the authority stays full.
    (
        "database::Database::system_write_checked_by",
        Bound::Unruled("`system_write_checked_as` with the signed-in user who caused it as the caller of its origin; no row rule"),
    ),
    (
        "database::Database::system_write_seated_by",
        Bound::Unruled("`system_write_seated` with the signed-in user who caused it as the caller of its origin; no row rule"),
    ),
    // The seat check (TinyCld gap G62): it keeps the code source of the seat hooks; it reads and writes no row.
    ("database::Database::attach_seat_code", Bound::NoRows),
    (
        "database::Database::guard_auth",
        Bound::Unruled("sets the guard of the auth tables on the writer and each reader: it reads no row, it can only refuse more"),
    ),
    ("database::Database::auth_guard", Bound::NoRows),
    ("package_scope::new", Bound::NoRows),
    (
        "package_scope::read",
        Bound::Unruled(
            "the SQL of a Rust package, which the binary links: the statement layer of its scope holds it to its private tables, core and its peers, outside the auth scope",
        ),
    ),
    (
        "package_scope::write",
        Bound::Unruled(
            "the SQL of a Rust package, which the binary links: a system write (no rules, no hooks, capture on) under the statement layer of its scope, outside the auth scope",
        ),
    ),
    (
        "package_scope::write_claimed",
        Bound::Unruled(
            "`package_scope::write` for the call of a function of a Rust package, with the claim of the call (no write commits after the call ended) and the commit sequence: the same system write under the statement layer of its scope",
        ),
    ),
    (
        "package_scope::write_after_core",
        Bound::Unruled(
            "a free function that takes the `Database` (no package handle gives one): `package_scope::write` with a step of core code before the statement layer (the key check of the seal handle of a package, plan mail-1b, Task 3); the work of the package runs under the layer",
        ),
    ),
    (
        "package_scope::scoped",
        Bound::Unruled(
            "the `also` step of a record write of a Rust package (`write_checked_also`): its SQL is held to the package's own private tables by the statement layer of its scope; it reaches no collection",
        ),
    ),
    ("database::Database::user_changes_again", Bound::NoRows),
    (
        "database::Database::auth_read",
        Bound::Unruled("the reads of the auth crate in the auth scope: the private tables and `users`, for sign-in and sessions"),
    ),
    (
        "database::Database::reader_read",
        Bound::Unruled("a raw read on a reader outside the auth scope (the guard refuses each private table); for the auth crate"),
    ),
    (
        "database::Database::sql",
        Bound::Unruled("raw SQL of server code: full authority only (spec 6.5), under the authorizer; `db.as(user).sql` does not exist"),
    ),
    (
        "database::Database::sql_unless_gone",
        Bound::Unruled("`sql` with the claim of a call (spec 8.9): full authority only, under the authorizer"),
    ),
    (
        "database::Database::sql_unless_gone_with_seq",
        Bound::Unruled("`sql_unless_gone` that also gives the commit number: full authority only, under the authorizer"),
    ),
    ("tx::Database::transaction_for", Bound::Requests),
    ("authority::Database::check", Bound::User),
    ("server_read::Database::get_record", Bound::Authority),
    ("server_read::Database::find_records", Bound::Authority),
    ("server_read::Database::find_records_within", Bound::Authority),
    ("server_read::Database::get_record_shaped", Bound::Authority),
    ("server_read::Database::find_records_shaped", Bound::Authority),
    ("server_read::Database::aggregate_records", Bound::Authority),
    ("server_read::Database::expand_records", Bound::Authority),
    ("server_read::Database::stored_rows", Bound::User),
    // The `old` records and the versions of the guards of a user's write (plan dav-4, Tasks 3c and 3d): read as the user.
    ("write_guard::Database::guard_read", Bound::User),
    ("write_guard::Database::write_guards", Bound::NoRows),
    ("write_guard::Database::guards_passed", Bound::NoRows),
    ("write_guard::Database::hold_after_guards_for_tests", Bound::NoRows),
    (
        "database::step",
        Bound::Unruled(
            "`WriteAlso::step`: it wraps the `also` step of a record write and runs nothing; the write that runs it takes an authority",
        ),
    ),
    (
        "departures::Database::watch",
        Bound::Unruled("writes `_horizons` only (the watches of a package, checked by the package's address check), a table of the server"),
    ),
    ("departures::Database::watches", Bound::NoRows),
    ("departures::Database::horizon_of", Bound::NoRows),
    (
        "departures::Database::scope_changes",
        Bound::Unruled(
            "ids and sequence numbers of the rows of one scope; the server reads them with full authority and the caller reads the rows again as the user",
        ),
    ),
    ("departures::Database::scope_changes_full_scans", Bound::NoRows),
    ("departures::Database::departed", Bound::NoRows),
    (
        "departures::Database::newest_in_scope",
        Bound::Unruled("a sequence number of one scope, read with full authority; it holds no row value"),
    ),
    ("database::Database::schema", Bound::NoRows),
    ("database::Database::access", Bound::NoRows),
    ("database::Database::served", Bound::NoRows),
    ("database::Database::write_generation", Bound::NoRows),
    (
        "database::Database::operation",
        Bound::Unruled(
            "a package operation (plan 4c, ruling 17): the raw writer connection in the system scope, with capture off; not for serving clients",
        ),
    ),
    ("database::Database::close", Bound::NoRows),
    ("database::Database::wait_for_writer_end", Bound::NoRows),
    // `_jobs` holds no record of a collection: an enqueue is server code's own, with full authority by design.
    ("database::Database::enqueue_job", Bound::NoRows),
    ("database::Database::enqueue_job_if_idle", Bound::NoRows),
    ("database::Database::job_wake", Bound::NoRows),
    // G88, Task 2: the wake of the after runner, and the `after` hooks that a commit reads; no row of a collection.
    ("database::Database::after_wake", Bound::NoRows),
    ("database::Database::set_after_hooks", Bound::NoRows),
    // G88, Task 3: the stamp of an after set and the count of the waiting after rows; no row of a collection.
    ("database::Database::next_after_stamp", Bound::NoRows),
    ("database::Database::waiting_after_rows", Bound::NoRows),
    ("database::Database::commit_wake", Bound::NoRows),
    // The commands of the job runner read and write `_jobs` only (plan 2, Task 3).
    ("database::Database::claim_job", Bound::NoRows),
    ("database::Database::end_job", Bound::NoRows),
    ("database::Database::recover_jobs", Bound::NoRows),
    ("database::Database::next_job_at", Bound::NoRows),
    ("database::Database::next_job_at_free", Bound::NoRows),
    ("database::Database::failed_jobs", Bound::NoRows),
    ("database::Database::queued_jobs", Bound::NoRows),
    ("database::Database::refuse_job_ends_for_tests", Bound::NoRows),
    ("database::Database::clock", Bound::NoRows),
    ("database::Database::row_limits", Bound::NoRows),
    // It sets the owner role of the writer's SQL function (plan mail-1b, ruling R19); it reads no row.
    ("database::Database::set_owner_role", Bound::NoRows),
    ("database::Database::kill_writer_for_tests", Bound::NoRows),
    ("database::Database::stop_unclean_for_tests", Bound::NoRows),
    ("database::Database::script_reads_for_tests", Bound::NoRows),
    (
        "database::Database::read_for_tests",
        Bound::Unruled("test support only (feature `test-support`): a raw read on a reader connection, as each read runs"),
    ),
    ("database::Database::seq", Bound::NoRows),
    ("database::Database::database_id", Bound::NoRows),
    ("database::Database::horizon", Bound::NoRows),
    (
        "database::Database::follow_read",
        Bound::Unruled(
            "the changes of the collections that a package follows (its own and the core groups), read with full authority for the server code of the package (ruling 11 of mail-1b); not for a client",
        ),
    ),
    ("database::Database::raise_horizon", Bound::NoRows),
    ("database::Database::drop", Bound::NoRows),
    (
        "database::Database::trim_now",
        Bound::Unruled("deletes old tombstones, departures and write keys, and raises horizons, tables of the server only"),
    ),
    ("database::replace_database_id", Bound::Unruled("writes `_meta` only, for a copy of a data directory")),
    ("database::replace_database_id_in", Bound::Unruled("writes `_meta` only, in the transaction of a migration with a data step")),
    (
        "database::raise_unstamped",
        Bound::Unruled("writes `_meta` and `_horizons` only (the number and the horizons), on a connection that the caller holds"),
    ),
    ("database::Database::backup_owner_id", Bound::NoRows),
    ("database::backup_owner_id_of", Bound::Unruled("reads `_meta` only: the backup owner id of a database or of a copy")),
    ("database::ensure_backup_owner_id", Bound::Unruled("writes `_meta` only: the backup owner id, at the first backup")),
    ("database::replace_backup_owner_id", Bound::Unruled("writes `_meta` only: a new backup owner id, for a restored database")),
    ("raw_sql::run_unstamped", Bound::Unruled("raw SQL of a data step: no rule, under the raw layer of the authorizer, in a migration")),
    ("database::Database::kv", Bound::Unruled("the `_kv` and `_kv_limits` tables of the server only: no row of a collection")),
    (
        "database::Database::files",
        Bound::Unruled(
            "the `_files`, `_file_refs`, `_file_trash`, `_file_thumbs` and `_file_store` tables of the server only: no row of a collection",
        ),
    ),
    ("database::Database::cron_rows", Bound::Unruled("reads the cron table of the server only: no row of a collection")),
    ("database::Database::cron_sync", Bound::Unruled("writes the cron table of the server only: no row of a collection")),
    ("database::Database::cron_fire", Bound::Unruled("writes the cron table and one job row of the server: no row of a collection")),
    ("database::Database::cron_run", Bound::Unruled("reads the cron table and writes one job row of the server: no row of a collection")),
    (
        "packages::rows_on",
        Bound::Unruled("reads the table of the installed packages only on the connection that it is given: no row of a collection"),
    ),
    (
        "package_lock::lock_rows_on",
        Bound::Unruled("reads the lockfile table only on the connection that it is given: no row of a collection"),
    ),
    ("package_lock::replace_lock_on", Bound::Unruled("writes the lockfile table only: no row of a collection")),
    ("database::Database::lock_rows", Bound::Unruled("reads the lockfile table only: no row of a collection")),
    ("database::Database::package_rows", Bound::Unruled("reads the table of the installed packages only: no row of a collection")),
    // Plan 4c, Task 4: the record of package operations and the clean-up of an uninstall. Each reads or writes a table of the
    // server only, on the connection that it is given or through the writer; none reaches a row of a collection.
    (
        "packages::record_on",
        Bound::Unruled("writes the table of the installed packages only, in the transaction of the caller: no row of a collection"),
    ),
    (
        "packages::remove_on",
        Bound::Unruled("deletes one row of the table of the installed packages only, in the transaction of the caller"),
    ),
    (
        "packages::set_grants_on",
        Bound::Unruled("updates the grants of one row of the table of the installed packages only, in the transaction of the caller"),
    ),
    ("package_ops::op_begin_on", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::op_set_on", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::op_backup_on", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::op_end_on", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::Database::op_begin", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::Database::op_set", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::Database::op_backup", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::Database::op_end", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::Database::op", Bound::Unruled("reads the record of package operations only: no row of a collection")),
    ("package_ops::Database::ops", Bound::Unruled("reads the record of package operations only: no row of a collection")),
    ("package_ops::Database::interrupt_ops", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::interrupt_ops_on", Bound::Unruled("writes the record of package operations only: no row of a collection")),
    ("package_ops::op_on", Bound::Unruled("reads the record of package operations only: no row of a collection")),
    ("package_ops::ops_on", Bound::Unruled("reads the record of package operations only: no row of a collection")),
    (
        "uninstall::owned_names_on",
        Bound::Unruled("reads `sqlite_schema` only, on the connection that it is given: it names objects and reads no row"),
    ),
    (
        "uninstall::owned_on",
        Bound::Unruled("counts the objects and the core rows of one package on the connection that it is given: it returns no row"),
    ),
    (
        "uninstall::file_blobs_on",
        Bound::Unruled("reads the references of files only, on the connection that it is given: no row of a collection"),
    ),
    (
        "uninstall::uninstall_on",
        Bound::Unruled(
            "deletes the core rows of one package (not a row of a collection) in the migration transaction of an uninstall, in the system scope; its downs drop the tables",
        ),
    ),
    (
        "uninstall::delete_audit_rows_on",
        Bound::Unruled(
            "deletes the audit rows of one collection whose table a package migration dropped or renamed (ruling 15), in the migration transaction, in the system scope: a fixed delete of `audit` rows, no row of another collection",
        ),
    ),
    ("uninstall::count_rows_on", Bound::Unruled("counts the cells of a table that the package owns by `dbstat`: it returns no row")),
    ("database::Database::record_packages", Bound::Unruled("writes the table of the installed packages only: no row of a collection")),
    (
        "database::Database::set_grants",
        Bound::Unruled("writes `_packages.grants` only, the record of the operator's grants; the caller checked the grant change"),
    ),
    // Plan 4d, Task 5: the record of seeding. A seed run is server code with full authority (spec 15.1).
    ("database::Database::begin_seed_run", Bound::Unruled("writes the table of the seed runs only: no row of a collection")),
    ("database::Database::end_seed_run", Bound::Unruled("writes the table of the seed runs only: no row of a collection")),
    ("database::Database::stale_seeded", Bound::Unruled("reads the record of seeded rows only: no row of a collection")),
    ("database::Database::seeded_owners", Bound::Unruled("reads the record of seeded rows only: no row of a collection")),
    ("database::Database::mark_seeded", Bound::Unruled("writes the record of seeded rows only: no row of a collection")),
    ("database::Database::build_done", Bound::Unruled("reads the done-mark of a build hook only: no row of a collection")),
    ("database::Database::unmark_seeded", Bound::Unruled("writes the record of seeded rows only: no row of a collection")),
    (
        "database::Database::seed_put",
        Bound::Unruled(
            "the seed of a Rust package, full authority as a system write outside the auth scope: refuses a row that its (package, env) does not own, and its work runs in the scope layer of the package",
        ),
    ),
    ("database::Database::seed_runs", Bound::Unruled("reads the table of the seed runs only: no row of a collection")),
    (
        "database::Database::clean_seeded",
        Bound::Unruled(
            "deletes rows that a seed run wrote and no longer writes, with full authority and no hook (a system clean-up, ruling 27)",
        ),
    ),
    ("database::Database::code_issue", Bound::Unruled("writes the one-time code table of the server only: no row of a collection")),
    ("database::Database::code_redeem", Bound::Unruled("writes the one-time code table of the server only: no row of a collection")),
    // Part 1d (the merge of 2026-12-11): the search reads take the user, as the other reads of a client do.
    ("database::search_read::Database::search", Bound::User),
    ("database::search_read::Database::search_window", Bound::User),
    ("database::search_read::Database::search_window_ids", Bound::User),
    ("database::Database::writer_watch", Bound::NoRows),
    ("database::Database::now_ms", Bound::NoRows),
    ("database::Database::seed", Bound::NoRows),
    ("database::Database::open_connections", Bound::NoRows),
    ("database::Database::shutdown", Bound::NoRows),
    // Plan 9-1, Task 2: the read-only mode reads and writes no row; it only makes the writer refuse writes.
    ("database::Database::read_only", Bound::NoRows),
    ("database::Database::enter_read_only", Bound::NoRows),
    ("database::Database::enter_read_only_within", Bound::NoRows),
    // Plan 9-1, Task 3: the sizes of the pool of readers, and its idle count for the tests; no row.
    ("database::Database::readers", Bound::NoRows),
    ("database::Database::idle_readers_for_tests", Bound::NoRows),
    // Plan user-sql-read, Task 7: the statistics of the planner (`sqlite_stat1` only), the trace of the reads of a
    // test, and the count of readers that the pool opened; no row of a collection.
    ("database::Database::optimize_now", Bound::NoRows),
    ("database::Database::trace_reads_for_tests", Bound::NoRows),
    ("database::Database::readers_opened_for_tests", Bound::NoRows),
    // Plan user-sql-read: a read with SQL as a user. Each entry takes the user and runs under the read layer and the
    // fragments of that user's rules (design sections 2 to 9).
    ("database::Database::begin_user_read", Bound::User),
    ("database::Database::fragment_for_tests", Bound::User),
    ("database::Database::fragments_for_tests", Bound::User),
    ("database::Database::barred_fragment_for_tests", Bound::User),
    ("database::Database::fragment_rows_for_tests", Bound::User),
    ("database::Database::read_once_for_tests", Bound::User),
    ("database::Database::read_capped_for_tests", Bound::User),
    ("database::Database::explain_once_for_tests", Bound::User),
    (
        "database::Database::prepare_statement_for_tests",
        Bound::Unruled("test support only (feature `test-support`): prepares a statement under the read layer and runs nothing"),
    ),
    ("database::Database::wait_readers_free_for_tests", Bound::NoRows),
    ("database::Database::idle_readers_when_free_for_tests", Bound::NoRows),
    ("database::Database::leave_read_only", Bound::NoRows),
    ("database::Database::hold_next_write_for_tests", Bound::NoRows),
    (
        "connection::open",
        Bound::Unruled("opens a raw connection for the migration commands and the writer and readers; not for serving clients"),
    ),
    ("connection::open_with_flags", Bound::Unruled("opens a raw connection (read only for the shape checks); not for serving clients")),
    ("connection::open_in_memory", Bound::Unruled("opens a scratch connection that holds no row of the app")),
    ("connection::limit_stored_values", Bound::Unruled("sets the store limit of one value on a connection; reads no row")),
    (
        "connection::open_unchanged",
        Bound::Unruled(
            "opens a read-only, unchanging connection for the CLI reads with no server (config secret list, ferrobase logs); not for serving clients",
        ),
    ),
    (
        "authorizer::install",
        Bound::Unruled("sets the layers of the authorizer chain of a connection: it reads and writes no row, it can only refuse more"),
    ),
    // Lane audit-read: the read API and the events of the audit log (spec 12 of the audit design).
    ("audit_read::Database::attach_audit_reader", Bound::NoRows),
    (
        "audit_read::Database::audit_log",
        Bound::Unruled(
            "the read API of the audit log: the caller (full authority, or `audit_log_as` after its check) names the reader, `All` or `Managers`; reads `audit` only",
        ),
    ),
    (
        "audit_read::Database::audit_log_as",
        Bound::Unruled(
            "the read API of the audit log for a user: the attached check reads the reader from the row of the user in the read transaction; reads `audit` only",
        ),
    ),
    (
        "database::Database::write_events",
        Bound::Unruled("writes `audit` event rows only, with the actor of the origin as a record write; no row of a collection"),
    ),
    (
        "database::Database::write_job_events",
        Bound::Unruled("writes `audit` event rows and `_writes` (the job write key of the events) only; no row of a collection"),
    ),
    (
        "database::Database::stored_job_events",
        Bound::Unruled("reads `_writes` only (the stored result of the events of a job key), a table of the server"),
    ),
    (
        "audit::trim_step",
        Bound::Unruled(
            "one step of the retention trim of the audit log (design 6), in the `also` step of a system write: a fixed delete of old audit rows, no row of another collection",
        ),
    ),
    ("search::indexed_tables", Bound::NoRows),
    (
        "search::rebuild_index",
        Bound::Unruled("`ferrobase data reindex` and migrations: fills an index from its own table, on a raw connection"),
    ),
    ("search::index_is_intact", Bound::Unruled("the integrity check of an index, on a raw connection; it returns no row")),
    // Plan 2d-3 Task 6: the Yjs store. Its tables are tables of the server, not collections; the sync service checks
    // the right of a client before it calls the store, and `yjs_append` checks each batch of users again.
    (
        "yjs::store::Database::yjs_document_of",
        Bound::Unruled("reads `_yjs_documents` only: the document id of a target, no row of a collection"),
    ),
    (
        "yjs::store::Database::yjs_target",
        Bound::Unruled("reads the target of one `_yjs_documents` row only, for the sync service that checks the right with it"),
    ),
    (
        "yjs::store::Database::yjs_share_exists",
        Bound::Unruled(
            "reads whether one share row exists, for the sync service that checks a share connection with it; no row data goes out",
        ),
    ),
    ("yjs::store::Database::job_is_active", Bound::Unruled("reads the state of `_jobs` rows only: no row of a collection")),
    ("yjs::store::Database::yjs_seq", Bound::Unruled("reads the sequence of one `_yjs_documents` row only: no row of a collection")),
    (
        "yjs::store::Database::yjs_load",
        Bound::Unruled("reads the Yjs tables of the server only, for the sync service that checked the right"),
    ),
    (
        "yjs::store::Database::yjs_append",
        Bound::Unruled(
            "writes the Yjs tables of the server only; a batch of users is checked against the update rule of its row and a share batch against its share row, in the transaction",
        ),
    ),
    ("yjs::store::Database::yjs_compact", Bound::Unruled("writes the Yjs tables of the server only: the compaction of the sync service")),
    (
        "yjs::store::Database::yjs_state_at",
        Bound::Unruled("reads the Yjs tables of the server only, for the sync service that checked the right"),
    ),
    (
        "yjs::store::Database::yjs_create_version",
        Bound::Unruled("writes `_yjs_versions` only, for the sync service that checked the right"),
    ),
    ("yjs::store::Database::yjs_create_version_for", Bound::User),
    ("yjs::store::Database::yjs_delete_version_for", Bound::User),
    ("yjs::store::Database::yjs_versions", Bound::Unruled("reads `_yjs_versions` only, for the sync service that checked the right")),
    ("yjs::store::Database::yjs_version_state", Bound::Unruled("reads `_yjs_versions` only, for the sync service that checked the right")),
    (
        "yjs::store::Database::yjs_delete_version",
        Bound::Unruled("writes `_yjs_versions` only, for the sync service that checked the right"),
    ),
    ("yjs::store::Database::yjs_mark_notified", Bound::Unruled("writes the notify mark of `_yjs_documents` only: no row of a collection")),
    ("yjs::store::Database::yjs_mark_text", Bound::Unruled("writes the text mark of `_yjs_documents` only: no row of a collection")),
    ("yjs::store::Database::yjs_pending_triggers", Bound::Unruled("reads `_yjs_documents` only: the marks of the after-append trigger")),
    ("yjs::store::Database::yjs_text_state", Bound::Unruled("reads one `_yjs_documents` row only, for the text write of the server")),
    (
        "yjs::store::Database::yjs_stale_texts",
        Bound::Unruled("reads document ids of `_yjs_documents` only, for the start-up text pass of the server: no row of a collection"),
    ),
    ("yjs::store::Database::mark_yjs_append_fault", Bound::NoRows),
    (
        "yjs::make_documents",
        Bound::Unruled(
            "the step of a migration that adds a `yjs` field: makes the document rows of the ids that its SQL gave, on a raw connection",
        ),
    ),
    (
        "yjs::drop_documents",
        Bound::Unruled("the step of a migration that drops a `yjs` field: deletes the rows of its documents, on a raw connection"),
    ),
    (
        "yjs::move_documents",
        Bound::Unruled(
            "the step of a migration that renames a `yjs` field or its collection: moves the document rows to the new name, on a raw connection",
        ),
    ),
    ("database::Database::writer_autocheckpoint_read_back", Bound::NoRows),
    // Plan G16 PR 2: the pages of the package operations and the runs of operator functions. The operator routes check
    // the group of the caller before they call these.
    ("package_ops::ops_page_on", Bound::Unruled("reads the record of package operations only: no row of a collection")),
    ("package_ops::Database::ops_page", Bound::Unruled("reads the record of package operations only: no row of a collection")),
    ("operator_runs::run_begin_on", Bound::Unruled("writes the record of operator runs only: no row of a collection")),
    ("operator_runs::run_change_on", Bound::Unruled("writes the record of operator runs only: no row of a collection")),
    ("operator_runs::interrupt_runs_on", Bound::Unruled("writes the record of operator runs only: no row of a collection")),
    ("operator_runs::Database::run_begin", Bound::Unruled("writes the record of operator runs only: no row of a collection")),
    ("operator_runs::Database::run_change", Bound::Unruled("writes the record of operator runs only: no row of a collection")),
    ("operator_runs::Database::interrupt_runs", Bound::Unruled("writes the record of operator runs only: no row of a collection")),
    ("operator_runs::run_on", Bound::Unruled("reads the record of operator runs only: no row of a collection")),
    ("operator_runs::runs_page_on", Bound::Unruled("reads the record of operator runs only: no row of a collection")),
    ("operator_runs::Database::run", Bound::Unruled("reads the record of operator runs only: no row of a collection")),
    ("operator_runs::Database::runs_page", Bound::Unruled("reads the record of operator runs only: no row of a collection")),
    // Lane D: the record of automatic upgrades. Only the scheduler of the instance and its start call these.
    ("operator_upgrades::Database::upgrade_set", Bound::Unruled("reads the record of automatic upgrades only: no row of a collection")),
    ("operator_upgrades::Database::upgrade_put", Bound::Unruled("writes the record of automatic upgrades only: no row of a collection")),
    ("operator_upgrades::Database::upgrade_claim", Bound::Unruled("writes the record of automatic upgrades only: no row of a collection")),
    ("operator_upgrades::Database::upgrade_remove", Bound::Unruled("writes the record of automatic upgrades only: no row of a collection")),
    (
        "operator_upgrades::Database::upgrades_at_start",
        Bound::Unruled("writes the record of automatic upgrades only: no row of a collection"),
    ),
    // The drain of a delete: a step takes no op and no row from its caller. It continues a delete that `_drains` holds,
    // and the delete rule, the guards and the expected version of that delete were checked when it was accepted.
    (
        "database::Database::drain_step",
        Bound::Unruled("runs one step of a stored delete, whose rule was checked at its accept: the caller gives no op"),
    ),
    (
        "database::Database::drain_step_with",
        Bound::Unruled("runs one step of a stored delete, whose rule was checked at its accept: the caller gives no op"),
    ),
];

/// Point 1 of the task: no public entry of the crate reads or writes rows of a collection without an
/// authority or a user, except the entries that the table names and justifies. A signature test over the
/// scan of `support/scan.rs` (each `src` file, sub-directories too): each method of `Database` (any
/// qualifier, any impl header, trait impls too) and each other public function whose signature names
/// `Database`, `Connection`, `Transaction` or `Collection` must be in `ENTRIES` under its module path and
/// name, and its signature must hold what the table says.
#[test]
fn each_public_row_access_takes_an_authority() {
    let found = scan::scan_crate(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
    let unlisted: Vec<&scan::Entry> = found.iter().filter(|entry| !ENTRIES.iter().any(|(key, _)| *key == entry.key)).collect();
    assert!(unlisted.is_empty(), "public entries that are not in ENTRIES:\n{unlisted:#?}");
    for entry in &found {
        let Some((_, bound)) = ENTRIES.iter().find(|(key, _)| *key == entry.key) else { continue };
        let signature = &entry.signature;
        match bound {
            Bound::Authority => assert!(signature.contains("authority: &Authority"), "{}: {signature}", entry.key),
            // A read session as a user (`begin_user_read`) keeps its user for the life of the read, so it takes it by value.
            Bound::User => {
                assert!(signature.contains("user: &User") || signature.contains("user: User"), "{}: {signature}", entry.key);
            }
            Bound::Unruled(why) => assert!(!why.is_empty()),
            Bound::NoRows => assert!(!signature.contains("Vec<Op>") && !signature.contains("Expr"), "{}: {signature}", entry.key),
            Bound::Requests => {
                assert!(signature.contains("-> Result<TxHandle,") && !signature.contains("Vec<Op>"), "{}: {signature}", entry.key);
            }
        }
    }
    for (listed, _) in ENTRIES {
        assert!(found.iter().any(|entry| entry.key == *listed), "{listed} is in ENTRIES and not in the crate");
    }
}
