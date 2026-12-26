//! `Database::write_checked`: the versions that the caller read, beside the ops. A row whose `_version` is another one
//! is `stale`; a row that the user cannot see stays `not_found` with any version (no existence oracle).
use std::path::Path;

use ferrobase_data::{Authority, CollectionName, Database, Op, Options, Origin, PackageName, Row, RowId, Schema, User, Value, test_id};

use crate::support;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn bob() -> User {
    ferrobase_data::test_user(test_id("bob"), "member")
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

fn origin() -> Origin {
    Origin::new(String::new(), None)
}

fn insert(name: &str, owner: &User, title: &str) -> Op {
    Op::Insert {
        collection: notes(),
        row: row(&[("id", text(&test_id(name))), ("owner", text(owner.id.as_str())), ("title", text(title))]),
    }
}

fn update(name: &str, title: &str) -> Op {
    Op::Update { collection: notes(), id: id(name), set: row(&[("title", text(title))]) }
}

fn delete(name: &str) -> Op {
    Op::Delete { collection: notes(), id: id(name) }
}

fn checked(db: &Database, authority: &Authority, ops: Vec<Op>, expect: Vec<Option<i64>>) -> Result<u64, ferrobase_data::WriteError> {
    db.write_checked(authority, origin(), ops, expect, None, ferrobase_data::Decided::default()).map(|written| written.seq)
}

/// The stored row of `name`, as alice sees it.
fn stored(db: &Database, name: &str) -> Option<Row> {
    db.get_record(&Authority::User(alice()), &notes(), &id(name)).unwrap()
}

fn version(db: &Database, name: &str) -> Value {
    stored(db, name).unwrap()["_version"].clone()
}

/// A database with alice's row `n1` at `_version` 1.
fn seeded(dir: &Path) -> Database {
    let db = open(dir);
    db.write_as(&Authority::Full, vec![insert("n1", &alice(), "first")]).unwrap();
    assert_eq!(version(&db, "n1"), Value::Int(1));
    db
}

#[test]
fn a_matching_version_writes() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    let before = db.seq().unwrap();
    let seq = checked(&db, &Authority::User(alice()), vec![update("n1", "second")], vec![Some(1)]).unwrap();
    assert!(seq > before);
    assert_eq!(version(&db, "n1"), Value::Int(2));
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("second"));
}

#[test]
fn a_changed_row_is_stale_and_nothing_is_written() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    db.write(&alice(), vec![update("n1", "second")]).unwrap();
    assert_eq!(version(&db, "n1"), Value::Int(2));
    let seq = db.seq().unwrap();
    let before = stored(&db, "n1").unwrap();
    let error = checked(&db, &Authority::User(alice()), vec![update("n1", "third")], vec![Some(1)]).unwrap_err();
    assert_eq!(error.code(), "stale", "{error}");
    assert_eq!(error.to_string(), "the row changed after it was read");
    assert_eq!(stored(&db, "n1").unwrap(), before);
    assert_eq!(db.seq().unwrap(), seq);
    let error = checked(&db, &Authority::User(alice()), vec![delete("n1")], vec![Some(1)]).unwrap_err();
    assert_eq!(error.code(), "stale", "{error}");
    assert_eq!(stored(&db, "n1").unwrap(), before);
    assert_eq!(db.seq().unwrap(), seq);
    // Twin: the current version passes, for a delete too.
    checked(&db, &Authority::User(alice()), vec![delete("n1")], vec![Some(2)]).unwrap();
    assert!(stored(&db, "n1").is_none());
}

#[test]
fn a_batch_is_all_or_nothing() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    db.write(&alice(), vec![update("n1", "second")]).unwrap();
    let error = checked(&db, &Authority::User(alice()), vec![insert("x1", &alice(), "new"), update("n1", "third")], vec![None, Some(1)])
        .unwrap_err();
    assert_eq!(error.code(), "stale", "{error}");
    assert!(stored(&db, "x1").is_none(), "the insert of the batch must not exist");
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("second"));
}

#[test]
fn a_hidden_row_is_not_found_with_any_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    for want in [99, 1] {
        let error = checked(&db, &Authority::User(bob()), vec![update("n1", "mine")], vec![Some(want)]).unwrap_err();
        assert_eq!(error.code(), "not_found", "{want}: {error}");
    }
    // Twin: full authority sees the row, so a wrong version is stale.
    let error = checked(&db, &Authority::Full, vec![update("n1", "mine")], vec![Some(99)]).unwrap_err();
    assert_eq!(error.code(), "stale", "{error}");
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("first"));
}

#[test]
fn a_wrong_length_is_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    let seq = db.seq().unwrap();
    let error = checked(&db, &Authority::User(alice()), vec![update("n1", "a"), update("n1", "b")], vec![Some(1)]).unwrap_err();
    assert_eq!(error.code(), "invalid_row", "{error}");
    assert_eq!(db.seq().unwrap(), seq);
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("first"));
}

#[test]
fn an_insert_with_a_version_is_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    let seq = db.seq().unwrap();
    let error = checked(&db, &Authority::User(alice()), vec![insert("x1", &alice(), "new")], vec![Some(1)]).unwrap_err();
    assert_eq!(error.code(), "invalid_row", "{error}");
    assert_eq!(db.seq().unwrap(), seq);
    assert!(stored(&db, "x1").is_none(), "the insert must not exist");
    // Twin: an insert with `None` writes.
    checked(&db, &Authority::User(alice()), vec![insert("x1", &alice(), "new")], vec![None]).unwrap();
    assert_eq!(stored(&db, "x1").unwrap()["title"], text("new"));
}

#[test]
fn no_list_is_no_check() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    db.write(&alice(), vec![update("n1", "second")]).unwrap();
    checked(&db, &Authority::User(alice()), vec![update("n1", "third")], Vec::new()).unwrap();
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("third"));
}

/// The decision of guards that read the rows `read` (name and `_version`; `None`: no row).
fn decided(read: &[(&str, Option<i64>)]) -> ferrobase_data::Decided {
    let read = read.iter().map(|(name, version)| ferrobase_data::GuardedVersion { collection: notes(), id: id(name), version: *version });
    ferrobase_data::Decided { generation: None, read: read.collect() }
}

/// A write of alice whose guards read `read`.
fn guarded(db: &Database, ops: Vec<Op>, read: &[(&str, Option<i64>)]) -> Result<u64, ferrobase_data::WriteError> {
    db.write_checked(&Authority::User(alice()), origin(), ops, Vec::new(), None, decided(read)).map(|written| written.seq)
}

/// Plan dav-4, Task 3d: the writer checks the rows that the guards of a write read before its first op. A row whose
/// version moved, a row that was made after the read, and a row that was deleted after the read each give
/// `write_conflict`, and no op of the batch runs (an insert before the changed row is not stored). The twin: with the
/// versions of the rows now, the write commits.
#[test]
fn a_guarded_row_that_changed_is_a_write_conflict_before_the_first_op() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    let conflict = |name: &str| Err(ferrobase_data::WriteError::WriteConflict { collection: notes(), id: id(name) });
    let ops = || vec![insert("n2", &alice(), "new"), update("n1", "changed")];
    assert_eq!(guarded(&db, ops(), &[("n1", Some(0))]), conflict("n1"), "a version that moved");
    assert_eq!(guarded(&db, ops(), &[("n1", None)]), conflict("n1"), "a row made after the read");
    db.write_as(&Authority::Full, vec![insert("n3", &alice(), "gone")]).unwrap();
    db.write_as(&Authority::Full, vec![delete("n3")]).unwrap();
    assert_eq!(guarded(&db, ops(), &[("n1", Some(1)), ("n3", Some(1))]), conflict("n3"), "a row deleted after the read");
    assert!(stored(&db, "n2").is_none(), "no op of a refused batch ran");
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("first"));

    guarded(&db, ops(), &[("n1", Some(1)), ("n3", None)]).unwrap();
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("changed"), "the twin commits");
    assert!(stored(&db, "n2").is_some());
}

/// S1 (no existence oracle): the guards of alice read bob's row as no row (`None`), and the writer compares the row as
/// alice reads it. A change of the row while it stays hidden is no conflict: the write gets `not_found`, as a write of a
/// missing row does. The twin: when the row becomes readable to alice (its owner changes), the write is `write_conflict`.
#[test]
fn a_hidden_row_conflicts_only_when_it_becomes_readable() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    db.write_as(&Authority::Full, vec![insert("b1", &bob(), "bob's")]).unwrap();
    db.write_as(&Authority::Full, vec![update("b1", "bob's again")]).unwrap();
    let hidden = guarded(&db, vec![update("b1", "mine")], &[("b1", None)]);
    assert_eq!(hidden.map_err(|error| error.code()), Err("not_found"), "a hidden row that changed is no conflict");

    let set = row(&[("owner", text(alice().id.as_str()))]);
    db.write_as(&Authority::Full, vec![Op::Update { collection: notes(), id: id("b1"), set }]).unwrap();
    let readable = guarded(&db, vec![update("b1", "mine")], &[("b1", None)]);
    assert_eq!(readable, Err(ferrobase_data::WriteError::WriteConflict { collection: notes(), id: id("b1") }));
}

/// A write guard that covers the updates of `notes` and passes each.
struct CoversUpdates;

impl ferrobase_data::WriteGuard for CoversUpdates {
    fn covers(&self, collection: &CollectionName, operation: ferrobase_data::Operation) -> bool {
        *collection == notes() && operation == ferrobase_data::Operation::Update
    }

    fn check(&self, _op: &ferrobase_data::GuardedOp<'_>) -> Result<(), ferrobase_data::WriteError> {
        Ok(())
    }
}

/// S1, the reader half (fix round 1, Minor 1): `guard_read` gives a row that the user cannot read as no row, with the
/// version `None`, so that the writer half never sees the version of a hidden row. The twin: alice's own row gives its
/// row and its version.
#[test]
fn guard_read_gives_a_hidden_row_no_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    db.write_as(&Authority::Full, vec![insert("b1", &bob(), "bob's")]).unwrap();
    db.write_guards().add(&PackageName::parse("covers").unwrap(), std::sync::Arc::new(CoversUpdates));
    let read = db.guard_read(&alice(), &[update("b1", "mine"), update("n1", "mine")], None).unwrap();
    assert_eq!(read.olds[0], None, "the hidden row is no row");
    assert!(read.olds[1].is_some(), "alice's own row");
    let hidden = ferrobase_data::GuardedVersion { collection: notes(), id: id("b1"), version: None };
    let own = ferrobase_data::GuardedVersion { collection: notes(), id: id("n1"), version: Some(1) };
    assert_eq!(read.read, vec![hidden, own]);
}

/// A write key that holds an answer gives it before the check of the guarded rows: a twin that committed gets its
/// stored number, also when its guarded row changed since (by its own commit). A `write_conflict` is not stored with the
/// key: the same write with the same key commits when it is sent again with the versions of now.
#[test]
fn a_key_replay_comes_before_the_check_and_a_conflict_is_not_stored() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    let keyed = |key: &str, title: &str, read: &[(&str, Option<i64>)]| {
        let key = ferrobase_data::WriteKey::parse(key).unwrap();
        let ops = vec![update("n1", title)];
        db.write_keyed_marked_stamped(&Authority::User(alice()), origin(), Some(&key), ops, None, None, decided(read))
            .map(|written| written.seq)
    };
    let first = keyed("guarded-key-00001", "keyed", &[("n1", Some(1))]).unwrap();
    assert_eq!(keyed("guarded-key-00001", "keyed", &[("n1", Some(1))]), Ok(first), "the replay gets the stored number");

    let conflict = keyed("guarded-key-00002", "second", &[("n1", Some(1))]);
    assert_eq!(conflict.map_err(|error| error.code()), Err("write_conflict"), "the version moved to 2");
    let again = keyed("guarded-key-00002", "second", &[("n1", Some(2))]);
    assert!(again.as_ref().is_ok_and(|seq| *seq > first), "the key stored no answer: {again:?}");
}

/// Fix round 3 (Minor B; fail closed): `check_guards` with other ops than the read of the guards fails the write with
/// `server_error`, so no op past the read runs with no guard. The twin: the same ops pass.
#[test]
fn check_guards_with_other_ops_than_the_read_fails_closed() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = seeded(dir.path());
    db.write_guards().add(&PackageName::parse("covers").unwrap(), std::sync::Arc::new(CoversUpdates));
    let ops = vec![update("n1", "mine")];
    let read = db.guard_read(&alice(), &ops, None).unwrap();
    let more = vec![update("n1", "mine"), update("n1", "again")];
    let refused = read.check_guards(&alice(), &origin(), &more);
    assert_eq!(refused.map_err(|error| error.code()), Err("server_error"), "more ops than the read");
    assert_eq!(read.check_guards(&alice(), &origin(), &[]).map_err(|error| error.code()), Err("server_error"), "fewer ops");
    assert_eq!(read.check_guards(&alice(), &origin(), &ops), Ok(()), "the twin: the ops of the read");
}
