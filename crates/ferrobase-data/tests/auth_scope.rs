//! The auth scope and the guard of the writer and the readers (part 1c, spec 5.5, ruling R-c). `with_writer` stands
//! for server code: its SQL runs outside the auth scope.
#[path = "support/auth_fixture.rs"]
mod auth_fixture;
mod support;

use auth_fixture::{GUARD, id, insert_user, open};
use ferrobase_data::{Database, UserChange, Value, explain_denied};

/// Runs `sql` with `with_writer` and gives SQLite's error through `explain_denied`, as text.
fn raw(db: &Database, sql: &'static str) -> Result<usize, String> {
    db.with_writer(move |conn| conn.execute(sql, []).map_err(|error| explain_denied(error).to_string())).unwrap()
}

fn with_alice(db: &Database) {
    db.system_write(vec![insert_user("alice", &[])], |_| Ok(())).unwrap();
}

#[test]
fn outside_the_scope_the_guarded_columns_of_users_are_refused_with_their_name() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    with_alice(&db);
    for (sql, column) in [
        ("UPDATE users SET superuser = 1", "users.superuser"),
        ("UPDATE users SET disabled = 0", "users.disabled"),
        ("UPDATE users SET email = 'secret-mail@x.test'", "users.email"),
    ] {
        let error = raw(&db, sql).expect_err(sql);
        assert!(error.contains(column), "{sql}: {error}");
        assert!(!error.contains("secret-mail") && !error.contains("= 1"), "{sql}: a value in {error}");
    }
    // The positive control: the other columns.
    assert_eq!(raw(&db, "UPDATE users SET name = 'x'"), Ok(1));
    assert_eq!(raw(&db, "UPDATE users SET role = 'admin'"), Ok(1));
}

#[test]
fn an_insert_into_users_with_an_auth_column_aborts_outside_the_scope() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    for sql in [
        "INSERT INTO users (id, superuser) VALUES ('01JFAKE0000000000000000001', 1)",
        "INSERT INTO users (id, disabled) VALUES ('01JFAKE0000000000000000001', 1)",
        "INSERT INTO users (id, email) VALUES ('01JFAKE0000000000000000001', 'a@x.test')",
    ] {
        let error = raw(&db, sql).expect_err(sql);
        assert!(error.contains("auth_column"), "{sql}: {error}");
    }
    assert_eq!(raw(&db, "INSERT INTO users (id) VALUES ('01JFAKE0000000000000000001')"), Ok(1));
    // In the scope the same insert passes.
    db.system_write(vec![insert_user("bob", &[("superuser", Value::Bool(true))])], |_| Ok(())).unwrap();
}

#[test]
fn a_private_table_is_refused_outside_the_scope_and_open_inside_it() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    for sql in [
        "SELECT count(*) FROM _secrets",
        "INSERT INTO _secrets (user, value) VALUES ('a', 'b')",
        "UPDATE _secrets SET value = 'c'",
        "DELETE FROM _secrets",
        "DROP TABLE _secrets",
        "INSERT INTO _changes (user, kind) VALUES ('a', 'role')",
        "DELETE FROM _changes",
    ] {
        let error = db
            .with_writer(move |conn| conn.prepare(sql).map(|_| ()).map_err(|error| explain_denied(error).to_string()))
            .unwrap()
            .expect_err(sql);
        assert!(error.contains("_secrets") || error.contains("_changes"), "{sql}: {error}");
    }
    // A trigger of the list cannot be made outside the scope.
    let error = raw(&db, "CREATE TRIGGER users_change_role AFTER DELETE ON users BEGIN SELECT 1; END").expect_err("a listed name");
    assert!(error.contains("users_change_role") || error.contains("users"), "{error}");
    // In the scope: each of the four.
    db.system_write(Vec::new(), |tx| {
        tx.execute("INSERT INTO _secrets (user, value) VALUES ('a', 'b')", [])?;
        tx.execute("UPDATE _secrets SET value = 'c'", [])?;
        let count: i64 = tx.query_row("SELECT count(*) FROM _secrets", [], |r| r.get(0))?;
        assert_eq!(count, 1);
        tx.execute("DELETE FROM _secrets", [])?;
        tx.execute("INSERT INTO _secrets (user, value) VALUES ('d', 'e')", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(db.auth_read(|conn| conn.query_row("SELECT value FROM _secrets", [], |r| r.get::<_, String>(0))).unwrap(), "e");
}

#[test]
fn a_reader_outside_the_scope_cannot_read_a_private_table() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    with_alice(&db);
    let error = db.reader_read(|conn| conn.query_row("SELECT count(*) FROM _secrets", [], |r| r.get::<_, i64>(0))).expect_err("refused");
    assert!(error.to_string().contains("_secrets"), "{error}");
    // The positive control: the same reader reads `users`, and `auth_read` reads the private table.
    assert_eq!(db.reader_read(|conn| conn.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0))).unwrap(), 1);
    assert_eq!(db.auth_read(|conn| conn.query_row("SELECT count(*) FROM _secrets", [], |r| r.get::<_, i64>(0))).unwrap(), 0);
}

#[test]
fn a_delete_of_a_user_passes_and_its_cascade_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    with_alice(&db);
    let note = auth_fixture::row(&[
        ("id", auth_fixture::text(&id("n1"))),
        ("title", auth_fixture::text("t")),
        ("owner", auth_fixture::text(&id("alice"))),
    ]);
    db.system_write(vec![ferrobase_data::Op::Insert { collection: auth_fixture::notes(), row: note }], |_| Ok(())).unwrap();
    assert_eq!(raw(&db, "DELETE FROM users"), Ok(1));
    assert_eq!(db.reader_read(|conn| conn.query_row("SELECT count(*) FROM app_notes", [], |r| r.get::<_, i64>(0))).unwrap(), 0);
}

#[test]
fn an_update_inside_a_trigger_is_refused_as_fact_b20_found() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    with_alice(&db);
    // A trigger that server code made: its update of a guarded column is refused when it is compiled.
    raw(&db, "CREATE TABLE promote (id TEXT)").unwrap();
    raw(&db, "CREATE TRIGGER promote_user AFTER INSERT ON promote BEGIN UPDATE users SET superuser = 1 WHERE id = NEW.id; END").unwrap();
    let error = raw(&db, "INSERT INTO promote (id) VALUES ('x')").expect_err("refused");
    assert!(error.contains("users.superuser"), "{error}");
    // The positive control: a trigger that changes `name` runs.
    raw(&db, "CREATE TRIGGER rename_user AFTER DELETE ON promote BEGIN UPDATE users SET name = 'renamed'; END").unwrap();
    raw(&db, "DROP TRIGGER promote_user").unwrap();
    raw(&db, "INSERT INTO promote (id) VALUES ('x')").unwrap();
    assert_eq!(raw(&db, "DELETE FROM promote"), Ok(1));
}

#[test]
fn the_scope_is_clear_after_a_system_write_whose_closure_panics() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    with_alice(&db);
    let error =
        db.system_write(Vec::new(), |_| -> Result<(), ferrobase_data::WriteError> { panic!("the closure panics") }).expect_err("panic");
    assert!(error.to_string().contains("the closure panics"), "{error}");
    let scope: i64 = db.with_writer(|conn| conn.query_row("SELECT ferrobase_auth_scope()", [], |r| r.get(0))).unwrap().unwrap();
    assert_eq!(scope, 0);
    let error = raw(&db, "UPDATE users SET superuser = 1").expect_err("outside the scope");
    assert!(error.contains("users.superuser"), "{error}");
    // The writer still serves a system write.
    db.system_write(vec![insert_user("bob", &[])], |_| Ok(())).unwrap();
}

#[test]
fn a_change_of_role_reaches_on_user_changes_on_each_path() {
    let dir = tempfile::tempdir().unwrap();
    let (db, seen) = open(dir.path(), true);
    with_alice(&db);
    let alice = id("alice");
    let role = |n: i64| UserChange { n, user: alice.clone(), kind: "role".into() };
    // Raw SQL: the trigger's insert passes the guard, and the writer gives the new row after the closure. Raw SQL makes
    // no commit: the change reaches auth through the table only.
    let commits = seen.commits().len();
    raw(&db, "UPDATE users SET role = 'admin'").unwrap();
    assert_eq!(seen.user_changes(), [role(1)]);
    assert_eq!(seen.commits().len(), commits);
    // A system write: only its own new row is given.
    let set = auth_fixture::row(&[("role", auth_fixture::text("owner"))]);
    db.system_write(vec![ferrobase_data::Op::Update { collection: auth_fixture::users(), id: alice.clone().into(), set }], |_| Ok(()))
        .unwrap();
    assert_eq!(seen.user_changes(), [role(1), role(2)]);
    // No change of the value: nothing.
    raw(&db, "UPDATE users SET role = 'owner'").unwrap();
    assert_eq!(seen.user_changes().len(), 2);
    // The writer never deletes a row: the auth crate deletes it with its effect (review 15, item 1).
    let rows = || db.auth_read(|conn| conn.query_row("SELECT count(*) FROM _changes", [], |r| r.get::<_, i64>(0))).unwrap();
    assert_eq!(rows(), 2);
    assert_eq!(GUARD.changes_table, "_changes");
    // After `user_changes_again`, the next write path gives each row again (an effect that failed is tried again).
    db.user_changes_again();
    db.system_write(vec![insert_user("bob", &[])], |_| Ok(())).unwrap();
    assert_eq!(seen.user_changes(), [role(1), role(2), role(1), role(2)]);
    // Once: the write after it gives nothing.
    db.system_write(vec![insert_user("carol", &[])], |_| Ok(())).unwrap();
    assert_eq!(seen.user_changes().len(), 4);
}

#[test]
fn rows_left_in_the_changes_table_are_given_when_the_guard_is_set() {
    let dir = tempfile::tempdir().unwrap();
    {
        let (db, _) = open(dir.path(), false);
        // A stop between the commit and the drain: the row stays in the table.
        db.with_writer(|conn| conn.execute("INSERT INTO _changes (user, kind) VALUES ('u1', 'deleted')", [])).unwrap().unwrap();
    }
    let seen = auth_fixture::Seen::default();
    let changes = seen.user_changes.clone();
    let options = ferrobase_data::Options {
        on_user_changes: Box::new(move |found| changes.lock().unwrap().extend(found)),
        wait_for_disk: false,
        ..ferrobase_data::Options::default()
    };
    let db = Database::open(&dir.path().join("db"), auth_fixture::schema(), options).unwrap();
    assert!(seen.user_changes().is_empty());
    db.guard_auth(GUARD).unwrap();
    assert_eq!(seen.user_changes(), [UserChange { n: 1, user: "u1".into(), kind: "deleted".into() }]);
}

/// The marks of the fixture's marks table: (seq, session, actor, user).
fn marks(db: &Database) -> Vec<(i64, String, String, String)> {
    db.auth_read(|conn| {
        conn.prepare("SELECT seq, session, actor, user FROM _marks ORDER BY seq")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect()
    })
    .unwrap()
}

/// Part 1c spec 21: a marked batch writes its mark in its own transaction (the commit's number, the session, the actor
/// and the target); an unmarked batch and a replay of a key write none; a batch that fails leaves no mark; a mark of
/// another user, or with no guard, is refused and nothing is stored.
#[test]
fn a_marked_batch_writes_its_mark_in_its_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    with_alice(&db);
    let plain_alice = ferrobase_data::test_user(id("alice").as_str(), "member");
    // A mark goes only with a user of an impersonation session (review 31, item 2).
    let alice = impersonating(&plain_alice);
    let mark = ferrobase_data::CommitMark { session: "s1".into(), actor: id("root").into(), user: id("alice").into() };
    let note = |n: &str| {
        let row = auth_fixture::row(&[
            ("id", auth_fixture::text(&id(n))),
            ("title", auth_fixture::text("t")),
            ("owner", auth_fixture::text(&id("alice"))),
        ]);
        vec![ferrobase_data::Op::Insert { collection: auth_fixture::notes(), row }]
    };
    let key = |text: &str| ferrobase_data::WriteKey::parse(text).unwrap();
    let marked = db.write_keyed_marked(&alice, &key("0123456789abcde1"), note("n1"), Some(mark.clone())).unwrap();
    let plain = db.write_keyed(&plain_alice, &key("0123456789abcde2"), note("n2")).unwrap();
    let again = db.write_keyed_marked(&alice, &key("0123456789abcde1"), note("n1"), Some(mark.clone())).unwrap();
    assert_eq!(again, marked, "a replay of the key");
    assert!(plain > marked);
    let expected = vec![(i64::try_from(marked).unwrap(), "s1".to_string(), id("root"), id("alice"))];
    assert_eq!(marks(&db), expected, "one mark, of the marked commit");
    let failed = db.write_keyed_marked(&alice, &key("0123456789abcde3"), note("n1"), Some(mark.clone()));
    assert!(failed.is_err(), "the same id again: {failed:?}");
    let other = ferrobase_data::CommitMark { user: id("bob").into(), ..mark.clone() };
    let refused = db.write_keyed_marked(&alice, &key("0123456789abcde4"), note("n4"), Some(other));
    assert!(matches!(refused, Err(ferrobase_data::WriteError::Storage(_))), "{refused:?}");
    assert_eq!(marks(&db), expected, "no mark of a failed or refused batch");
    let count =
        |db: &Database| db.reader_read(|conn| conn.query_row("SELECT count(*) FROM app_notes", [], |r| r.get::<_, i64>(0))).unwrap();
    assert_eq!(count(&db), 2, "the refused batch stored nothing");

    let bare_dir = tempfile::tempdir().unwrap();
    let (bare, _) = open(bare_dir.path(), false);
    with_alice(&bare);
    let unguarded = bare.write_keyed_marked(&alice, &key("0123456789abcde5"), note("n5"), Some(mark));
    assert!(matches!(unguarded, Err(ferrobase_data::WriteError::Storage(_))), "a mark needs the guard: {unguarded:?}");
    assert_eq!(count(&bare), 0);
}

/// `user` as the user of an impersonation session.
fn impersonating(user: &ferrobase_data::User) -> ferrobase_data::User {
    ferrobase_data::User {
        session: ferrobase_data::SessionValues { kind: ferrobase_data::SessionKindValue::Impersonation, mfa: false },
        ..user.clone()
    }
}

/// Review 31, item 2 (probe P5): the data layer refuses a write of an impersonation user with no mark, by each write
/// function, and a mark with a user of any other kind. Nothing is stored. The positive control: the marked write of the
/// impersonation user, and the unmarked write of the plain user.
#[test]
fn an_impersonation_write_needs_its_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open(dir.path(), true);
    with_alice(&db);
    let plain = ferrobase_data::test_user(id("alice").as_str(), "member");
    let acting = impersonating(&plain);
    let mark = ferrobase_data::CommitMark { session: "s1".into(), actor: id("root").into(), user: id("alice").into() };
    let note = |n: &str| {
        let row = auth_fixture::row(&[
            ("id", auth_fixture::text(&id(n))),
            ("title", auth_fixture::text("t")),
            ("owner", auth_fixture::text(&id("alice"))),
        ]);
        vec![ferrobase_data::Op::Insert { collection: auth_fixture::notes(), row }]
    };
    let key = |text: &str| ferrobase_data::WriteKey::parse(text).unwrap();
    let count =
        |db: &Database| db.reader_read(|conn| conn.query_row("SELECT count(*) FROM app_notes", [], |r| r.get::<_, i64>(0))).unwrap();
    let refusals = [
        ("write, no mark", db.write(&acting, note("n1"))),
        ("write_keyed, no mark", db.write_keyed(&acting, &key("0123456789abcde1"), note("n2"))),
        ("write_keyed_marked, no mark", db.write_keyed_marked(&acting, &key("0123456789abcde2"), note("n3"), None)),
        ("a mark on a plain user", db.write_keyed_marked(&plain, &key("0123456789abcde3"), note("n4"), Some(mark.clone()))),
    ];
    for (what, refused) in refusals {
        assert!(matches!(refused, Err(ferrobase_data::WriteError::Storage(_))), "{what}: {refused:?}");
    }
    assert_eq!(count(&db), 0, "nothing was stored");
    db.write_keyed_marked(&acting, &key("0123456789abcde4"), note("n5"), Some(mark)).expect("the marked write");
    db.write(&plain, note("n6")).expect("the plain write");
    assert_eq!(count(&db), 2);
}
