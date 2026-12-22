//! `Database::system_write` (part 1c, spec 5.4): a write batch of the server with no row rule and no field write rule,
//! with the type checks and the change capture, and a closure on the same transaction.
use crate::auth_fixture;

use auth_fixture::{GUARD, id, insert_user, notes, open, row, text, users};
use ferrobase_data::{Op, User, Value, WriteError};
use rusqlite::OptionalExtension;

fn alice() -> User {
    ferrobase_data::test_user(id("alice"), "member")
}

fn count(db: &ferrobase_data::Database, sql: &'static str) -> i64 {
    db.auth_read(move |conn| conn.query_row(sql, [], |r| r.get(0))).unwrap()
}

#[test]
fn system_write_skips_rules() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path(), true);
    // The positive control of the rules: `users` has no create, update or delete rule, so a user's write is refused.
    let refused = db.write(&alice(), vec![insert_user("alice", &[])]).expect_err("no create rule");
    assert_eq!(refused.code(), "rule_denied", "{refused}");
    // A system write runs no rule: an insert, an update of a field with no write rule for anyone, and a delete.
    db.system_write(vec![insert_user("alice", &[("superuser", Value::Bool(true)), ("email", text("a@x.test"))])], |_| Ok(())).unwrap();
    let set = row(&[("role", text("admin")), ("disabled", Value::Bool(true))]);
    db.system_write(vec![Op::Update { collection: users(), id: id("alice").into(), set }], |_| Ok(())).unwrap();
    let stored: (String, bool, bool) = db
        .auth_read(|conn| conn.query_row("SELECT role, disabled, superuser FROM users", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))
        .unwrap();
    assert_eq!(stored, ("admin".to_string(), true, true));
    db.system_write(vec![Op::Delete { collection: users(), id: id("alice").into() }], |_| Ok(())).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM users"), 0);
}

#[test]
fn system_write_checks_types() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path(), true);
    let error = db.system_write(vec![insert_user("alice", &[("superuser", text("yes"))])], |_| Ok(())).expect_err("a text in a bool");
    assert!(matches!(error, WriteError::InvalidRow { .. }), "{error:?}");
    assert!(error.to_string().contains("superuser"), "{error}");
    // A required field with no default and no value: `notes.title`.
    let note = row(&[("id", text(&id("n1"))), ("owner", text(&id("alice")))]);
    let error =
        db.system_write(vec![insert_user("alice", &[]), Op::Insert { collection: notes(), row: note }], |_| Ok(())).expect_err("no title");
    assert!(matches!(error, WriteError::InvalidRow { .. }), "{error:?}");
    // The batch rolled back: the user of its first op is not there.
    assert_eq!(count(&db, "SELECT count(*) FROM users"), 0);
}

#[test]
fn system_write_is_captured() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, seen) = open(dir.path(), true);
    let (seq, ()) = db.system_write(vec![insert_user("alice", &[("name", text("Alice"))])], |_| Ok(())).unwrap();
    let commits = seen.commits();
    let last = commits.last().expect("a commit");
    assert_eq!(last.seq, seq);
    assert_eq!(last.changes.len(), 1, "{last:?}");
    assert_eq!(last.changes[0].collection, users());
    assert_eq!(last.changes[0].new.as_ref().and_then(|row| row.get("name")), Some(&text("Alice")));
    let stamped: i64 = db.auth_read(|conn| conn.query_row("SELECT _seq FROM users", [], |r| r.get(0))).unwrap();
    assert_eq!(u64::try_from(stamped).unwrap(), seq);
    // A delete leaves a tombstone with the number of its commit.
    let (deleted, ()) = db.system_write(vec![Op::Delete { collection: users(), id: id("alice").into() }], |_| Ok(())).unwrap();
    assert!(deleted > seq);
    let tombstone: Option<i64> =
        db.auth_read(|conn| conn.query_row("SELECT seq FROM _tombstones WHERE collection = 'users'", [], |r| r.get(0)).optional()).unwrap();
    assert_eq!(tombstone.and_then(|seq| u64::try_from(seq).ok()), Some(deleted));
    let last = seen.commits().last().cloned().expect("a commit");
    assert_eq!((last.seq, last.changes.len(), last.changes[0].new.is_none()), (deleted, 1, true));
    // The fixture's trigger fires on a change of `role` only: an insert and a delete give no user change.
    assert!(seen.user_changes().is_empty());
}

#[test]
fn system_write_also_is_atomic() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path(), true);
    // `also` sees the rows of the ops, and its value comes back with the number.
    let (_, seen_users) = db
        .system_write(vec![insert_user("alice", &[])], |tx| {
            tx.execute("INSERT INTO _secrets (user, value) VALUES (?1, 'one')", [id("alice")])?;
            Ok(tx.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0))?)
        })
        .unwrap();
    assert_eq!(seen_users, 1);
    // An error of `also` rolls back the ops and its own SQL.
    let error = db
        .system_write(vec![insert_user("bob", &[])], |tx| -> Result<(), WriteError> {
            tx.execute("INSERT INTO _secrets (user, value) VALUES (?1, 'two')", [id("bob")])?;
            Err(WriteError::Storage("the closure refuses".into()))
        })
        .expect_err("refused");
    assert!(error.to_string().contains("the closure refuses"), "{error}");
    assert_eq!(count(&db, "SELECT count(*) FROM users"), 1);
    assert_eq!(count(&db, "SELECT count(*) FROM _secrets"), 1);
    // A failed op rolls back too, and `also` does not run.
    let error = db
        .system_write(vec![insert_user("carol", &[("disabled", text("no"))])], |tx| {
            tx.execute("INSERT INTO _secrets (user, value) VALUES ('x', 'three')", [])?;
            Ok(())
        })
        .expect_err("a type error");
    assert!(matches!(error, WriteError::InvalidRow { .. }), "{error:?}");
    assert_eq!(count(&db, "SELECT count(*) FROM _secrets"), 1);
}

#[test]
fn system_write_ignores_private_tables() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, seen) = open(dir.path(), true);
    let (before, ()) = db.system_write(vec![insert_user("alice", &[])], |_| Ok(())).unwrap();
    let commits = seen.commits().len();
    // A write to a private table only: no change event and no new number.
    let (now, ()) = db
        .system_write(Vec::new(), |tx| {
            tx.execute("INSERT INTO _secrets (user, value) VALUES ('x', 'y')", [])?;
            Ok(())
        })
        .unwrap();
    assert_eq!(now, before);
    assert_eq!(seen.commits().len(), commits);
    assert_eq!(count(&db, "SELECT count(*) FROM _secrets"), 1);
    // With an op: the commit has the op's change only.
    db.system_write(vec![insert_user("bob", &[])], |tx| {
        tx.execute("DELETE FROM _secrets", [])?;
        Ok(())
    })
    .unwrap();
    let last = seen.commits().last().cloned().expect("a commit");
    assert_eq!(last.changes.iter().map(|change| change.collection.clone()).collect::<Vec<_>>(), [users()]);
    assert_eq!(count(&db, "SELECT count(*) FROM _secrets"), 0);
    // The guard of the fixture names `_secrets`: the system write ran in the auth scope.
    assert!(GUARD.private_tables.contains(&"_secrets"));
}

/// Review 6 item 7: a call of the writer from the writer thread itself (a `with_writer` closure, a hook, a callback)
/// would wait for an answer that only it can give. It is an error at once. The channel's limit only turns a hang into a
/// failure; the test does not measure time.
#[test]
fn a_call_from_the_writer_thread_is_an_error_at_once() {
    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path(), true);
    let db = std::sync::Arc::new(db);
    let inner = db.clone();
    let (sent, got) = std::sync::mpsc::channel();
    let outer = db.clone();
    ferrobase_spawn::spawn_thread(move || {
        let answer = outer.with_writer(move |_| {
            let again = inner.with_writer(|_| ()).map_err(|error| error.to_string());
            let system = inner.system_write(Vec::new(), |_| Ok(())).map(|_| ()).map_err(|error| error.to_string());
            // A write of the Yjs store has its own error (review M3, I7), not `server_busy`.
            let yjs = inner.yjs_mark_text(&ferrobase_data::DocumentId::from(ferrobase_data::test_id("nothing")), 1);
            (again, system, yjs)
        });
        let _ = sent.send(answer);
    });
    let (again, system, yjs) = got.recv_timeout(HANG_GUARD).expect("the call from the writer thread hangs").expect("writer");
    assert!(again.as_ref().is_err_and(|error| error.contains("called from the writer thread")), "{again:?}");
    assert!(system.as_ref().is_err_and(|error| error.contains("called from the writer thread")), "{system:?}");
    assert_eq!(yjs, Err(ferrobase_data::StoreError::OnWriterThread));
    // The positive control: the same calls from another thread pass (the store answers for the document that it does not
    // have).
    db.with_writer(|_| ()).expect("with_writer");
    db.system_write(Vec::new(), |_| Ok(())).expect("system_write");
    let unknown = ferrobase_data::DocumentId::from(ferrobase_data::test_id("nothing"));
    assert_eq!(db.yjs_mark_text(&unknown, 1), Err(ferrobase_data::StoreError::UnknownDocument(unknown.clone())));
}
