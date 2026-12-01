//! Tests of SQLite itself, through rusqlite: not of Ferrobase code. Each test asserts what SQLite does
//! today, so a SQLite upgrade that changes the behaviour fails here and the migration design is checked again.
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, hooks::PreUpdateCase, types::ValueRef};

fn strings(conn: &Connection, sql: &str) -> Vec<String> {
    let mut statement = conn.prepare(sql).expect("prepare");
    statement.query_map([], |r| r.get::<_, String>(0)).expect("query").collect::<Result<_, _>>().expect("rows")
}

fn int(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).expect("query")
}

#[test]
fn sqlite_version_is_recorded() {
    let conn = Connection::open_in_memory().expect("open");
    let version: String = conn.query_row("SELECT sqlite_version()", [], |r| r.get(0)).expect("version");
    println!("SQLite version: {version}");
    assert_eq!(version, "3.50.2", "the facts in section 12 of the spec were proved on this version");
}

// ---- Fact A: the preupdate hook and foreign-key actions ----

const TABLES_A: &str = "
    CREATE TABLE parent(id TEXT PRIMARY KEY);
    CREATE TABLE child(
        id TEXT PRIMARY KEY,
        parent TEXT REFERENCES parent(id) ON DELETE CASCADE,
        other TEXT REFERENCES parent(id) ON DELETE SET NULL
    );
    INSERT INTO parent VALUES ('p1'), ('p2');
    INSERT INTO child VALUES ('c1', 'p1', NULL), ('c2', 'p1', NULL), ('c3', 'p2', 'p1');
";

fn text(value: rusqlite::Result<ValueRef<'_>>) -> String {
    match value {
        Ok(ValueRef::Text(t)) => String::from_utf8_lossy(t).into_owned(),
        Ok(ValueRef::Null) => "NULL".to_string(),
        other => format!("{other:?}"),
    }
}

/// Installs a hook that records `table:action:old id` (and `->new id` for an update) for each reported change.
fn record(conn: &Connection) -> Arc<Mutex<Vec<String>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    conn.preupdate_hook(Some(move |_action, _db: &str, table: &str, case: &PreUpdateCase| {
        let event = match case {
            PreUpdateCase::Insert(new) => format!("{table}:insert:{}", text(new.get_new_column_value(0))),
            PreUpdateCase::Delete(old) => format!("{table}:delete:{}", text(old.get_old_column_value(0))),
            PreUpdateCase::Update { old_value_accessor: old, new_value_accessor: new } => {
                // The child table has `other` at index 2: report it, so a SET NULL shows.
                let old_other = if table == "child" { text(old.get_old_column_value(2)) } else { String::new() };
                let new_other = if table == "child" { text(new.get_new_column_value(2)) } else { String::new() };
                format!("{table}:update:{}:other {old_other}->{new_other}", text(old.get_old_column_value(0)))
            }
            PreUpdateCase::Unknown => format!("{table}:unknown"),
        };
        sink.lock().expect("lock").push(event);
    }));
    events
}

fn taken(events: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    std::mem::take(&mut *events.lock().expect("lock"))
}

fn conn_a() -> Connection {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("pragma");
    conn.execute_batch(TABLES_A).expect("tables");
    conn
}

#[test]
fn preupdate_hook_reports_cascaded_child_deletes() {
    let conn = conn_a();
    let events = record(&conn);
    conn.execute("DELETE FROM parent WHERE id = 'p1'", []).expect("delete");
    // One delete of the parent, the two cascaded deletes of its children (c1, c2), and the SET NULL update of c3.
    let mut seen = taken(&events);
    seen.sort();
    assert_eq!(
        seen,
        ["child:delete:c1", "child:delete:c2", "child:update:c3:other p1->NULL", "parent:delete:p1"],
        "the hook reports the rows that a foreign-key action changes"
    );
    assert_eq!(int(&conn, "SELECT count(*) FROM child"), 1, "only c3 survives");
}

#[test]
fn preupdate_hook_reports_set_null_update_with_old_and_new_values() {
    let conn = conn_a();
    let events = record(&conn);
    conn.execute("DELETE FROM parent WHERE id = 'p2'", []).expect("delete");
    // p2 is the `parent` of c3 (CASCADE): c3 goes. Delete p1 afterwards to see SET NULL on a row that stays.
    taken(&events);
    conn.execute_batch("INSERT INTO parent VALUES ('p3'); INSERT INTO child VALUES ('c4', 'p3', 'p1');").expect("insert");
    taken(&events);
    conn.execute("DELETE FROM parent WHERE id = 'p1'", []).expect("delete p1");
    let seen = taken(&events);
    assert!(
        seen.contains(&"child:update:c4:other p1->NULL".to_string()),
        "the hook reports the SET NULL as an update with the old and the new value, got {seen:?}"
    );
    assert!(seen.contains(&"parent:delete:p1".to_string()));
}

#[test]
fn preupdate_hook_for_drop_table_implicit_deletes() {
    // A table that no foreign key references: the drop reports nothing to the hook.
    let conn = conn_a();
    let events = record(&conn);
    conn.execute_batch("DROP TABLE child").expect("drop");
    assert!(taken(&events).is_empty(), "DROP TABLE of an unreferenced table reports no row delete");

    // A table that other tables reference: the implicit delete runs the foreign-key actions, and the hook reports all of it.
    let conn = conn_a();
    let events = record(&conn);
    conn.execute_batch("BEGIN; PRAGMA defer_foreign_keys = ON; DROP TABLE parent; COMMIT").expect("drop parent");
    let mut seen = taken(&events);
    seen.sort();
    assert_eq!(
        seen,
        ["child:delete:c1", "child:delete:c2", "child:delete:c3", "child:update:c3:other p1->NULL", "parent:delete:p1", "parent:delete:p2",],
        "DROP TABLE of a referenced table reports its row deletes and the cascaded changes"
    );
}

// ---- Fact B: a table rebuild inside a transaction ----

fn conn_b() -> Connection {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE parent(id TEXT PRIMARY KEY, v TEXT);
         CREATE TABLE child_cascade(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE CASCADE);
         CREATE TABLE child_restrict(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE RESTRICT);
         CREATE TABLE child_null(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE SET NULL);
         INSERT INTO parent VALUES ('p1', 'a'), ('p2', 'b');
         INSERT INTO child_cascade VALUES ('c1', 'p1'), ('c2', 'p2');
         INSERT INTO child_restrict VALUES ('r1', 'p1');
         INSERT INTO child_null VALUES ('n1', 'p1');",
    )
    .expect("setup");
    conn
}

/// The rows of the three child tables, as `table:id/parent`.
fn child_rows(conn: &Connection) -> Vec<String> {
    ["child_cascade", "child_restrict", "child_null"]
        .iter()
        .flat_map(|t| strings(conn, &format!("SELECT '{t}:' || id || '/' || ifnull(parent, 'NULL') FROM {t} ORDER BY id")))
        .collect()
}

/// The table that each child's foreign key names, as `child->parent`.
fn fk_targets(conn: &Connection) -> Vec<String> {
    ["child_cascade", "child_restrict", "child_null"]
        .iter()
        .flat_map(|t| strings(conn, &format!("SELECT '{t}->' || \"table\" FROM pragma_foreign_key_list('{t}')")))
        .collect()
}

const KEPT: [&str; 4] = ["child_cascade:c1/p1", "child_cascade:c2/p2", "child_restrict:r1/p1", "child_null:n1/p1"];
const PARENT_NEW: &str = "CREATE TABLE parent_new(id TEXT PRIMARY KEY, v TEXT)";
const COPY_NEW: &str = "INSERT INTO parent_new SELECT * FROM parent";

#[test]
fn rebuild_by_drop_and_rename_loses_child_rows_and_fails_the_commit() {
    let conn = conn_b();
    conn.execute_batch("BEGIN").expect("begin");
    conn.execute_batch("PRAGMA defer_foreign_keys = ON").expect("defer");
    for sql in [PARENT_NEW, COPY_NEW, "DROP TABLE parent", "ALTER TABLE parent_new RENAME TO parent"] {
        conn.execute_batch(sql).unwrap_or_else(|e| panic!("`{sql}` fails: {e}"));
    }
    // The DROP ran its implicit delete: CASCADE deleted the child row, SET NULL nulled the other one, and
    // the RESTRICT child did not stop it (the deferred mode holds the violation back).
    assert_eq!(child_rows(&conn), ["child_restrict:r1/p1", "child_null:n1/NULL"]);
    // The rename rewrites the foreign keys to the new table, which has the old name again.
    assert_eq!(fk_targets(&conn), ["child_cascade->parent", "child_restrict->parent", "child_null->parent"]);
    let stored = strings(&conn, "SELECT sql FROM sqlite_schema WHERE name = 'child_cascade'");
    assert!(stored[0].contains("REFERENCES parent(id)"), "stored SQL: {stored:?}");
    // The data is consistent, so the check finds nothing, yet the commit fails: the DROP raised the
    // deferred violation counter and the later copy does not lower it.
    assert!(strings(&conn, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());
    let commit = conn.execute_batch("COMMIT");
    let error = commit.expect_err("the commit fails");
    assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::ConstraintViolation), "{error}");
    assert!(error.to_string().contains("FOREIGN KEY constraint failed"), "{error}");
    assert!(!conn.is_autocommit(), "the transaction stays open after the failed commit");
    conn.execute_batch("ROLLBACK").expect("rollback");
    assert_eq!(child_rows(&conn), KEPT, "the rollback restores every row");
}

#[test]
fn rebuild_by_rename_first_leaves_the_children_pointing_at_the_old_table() {
    let conn = conn_b();
    conn.execute_batch("BEGIN").expect("begin");
    conn.execute_batch("PRAGMA defer_foreign_keys = ON").expect("defer");
    for sql in [
        "ALTER TABLE parent RENAME TO parent_old",
        "CREATE TABLE parent(id TEXT PRIMARY KEY, v TEXT)",
        "INSERT INTO parent SELECT * FROM parent_old",
        "DROP TABLE parent_old",
    ] {
        conn.execute_batch(sql).unwrap_or_else(|e| panic!("`{sql}` fails: {e}"));
    }
    // The rename rewrote the children to the old name, and the DROP then ran CASCADE and SET NULL on them.
    assert_eq!(child_rows(&conn), ["child_restrict:r1/p1", "child_null:n1/NULL"]);
    assert_eq!(fk_targets(&conn), ["child_cascade->parent_old", "child_restrict->parent_old", "child_null->parent_old"]);
    let stored = strings(&conn, "SELECT sql FROM sqlite_schema WHERE name = 'child_cascade'");
    assert!(stored[0].contains("REFERENCES \"parent_old\"(id)"), "stored SQL: {stored:?}");
    // The kept RESTRICT row now names a table that does not exist: the check reports it.
    assert_eq!(strings(&conn, "SELECT \"table\" || ':' || parent FROM pragma_foreign_key_check"), ["child_restrict:parent_old"]);
    let error = conn.execute_batch("COMMIT").expect_err("the commit fails");
    assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::ConstraintViolation), "{error}");
    conn.execute_batch("ROLLBACK").expect("rollback");
}

#[test]
fn legacy_alter_table_does_not_help_either_sequence() {
    for sequence in [
        &[PARENT_NEW, COPY_NEW, "DROP TABLE parent", "ALTER TABLE parent_new RENAME TO parent"][..],
        &[
            "ALTER TABLE parent RENAME TO parent_old",
            "CREATE TABLE parent(id TEXT PRIMARY KEY, v TEXT)",
            "INSERT INTO parent SELECT * FROM parent_old",
            "DROP TABLE parent_old",
        ][..],
    ] {
        let conn = conn_b();
        conn.execute_batch("PRAGMA legacy_alter_table = ON; BEGIN; PRAGMA defer_foreign_keys = ON").expect("begin");
        for sql in sequence {
            conn.execute_batch(sql).unwrap_or_else(|e| panic!("`{sql}` fails: {e}"));
        }
        assert_eq!(child_rows(&conn), ["child_restrict:r1/p1", "child_null:n1/NULL"], "{sequence:?}");
        assert!(conn.execute_batch("COMMIT").is_err(), "{sequence:?}");
    }
}

#[test]
fn foreign_keys_off_cannot_be_set_inside_a_transaction() {
    let conn = conn_b();
    conn.execute_batch("BEGIN").expect("begin");
    conn.execute_batch("PRAGMA foreign_keys = OFF").expect("the pragma does not fail");
    assert_eq!(int(&conn, "PRAGMA foreign_keys"), 1, "inside a transaction the pragma changes nothing");
    conn.execute_batch("ROLLBACK").expect("rollback");
    conn.execute_batch("PRAGMA foreign_keys = OFF").expect("pragma");
    assert_eq!(int(&conn, "PRAGMA foreign_keys"), 0, "outside a transaction the pragma works");
}

const PARENT_TARGETS: [&str; 3] = ["child_cascade->parent", "child_restrict->parent", "child_null->parent"];

fn plain_rebuild(conn: &Connection) {
    for sql in [PARENT_NEW, COPY_NEW, "DROP TABLE parent", "ALTER TABLE parent_new RENAME TO parent"] {
        conn.execute_batch(sql).unwrap_or_else(|e| panic!("`{sql}` fails: {e}"));
    }
}

#[test]
fn rebuild_with_foreign_keys_off_before_the_transaction_keeps_the_child_rows() {
    let conn = conn_b();
    conn.execute_batch("PRAGMA foreign_keys = OFF").expect("pragma");
    assert_eq!(int(&conn, "PRAGMA foreign_keys"), 0, "off before BEGIN");
    conn.execute_batch("BEGIN").expect("begin");
    assert_eq!(int(&conn, "PRAGMA foreign_keys"), 0, "still off inside the transaction");
    plain_rebuild(&conn);
    assert_eq!(child_rows(&conn), KEPT, "no foreign-key action runs");
    assert_eq!(fk_targets(&conn), PARENT_TARGETS);
    assert!(strings(&conn, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());
    conn.execute_batch("COMMIT").expect("the commit succeeds");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("pragma");
    assert_eq!(int(&conn, "PRAGMA foreign_keys"), 1);
    assert_eq!(child_rows(&conn), KEPT);
    assert_eq!(fk_targets(&conn), PARENT_TARGETS, "the targets stay after the commit");
    assert!(strings(&conn, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());

    // The rebuilt table enforces the keys again.
    let error = conn.execute("INSERT INTO child_cascade VALUES ('c9', 'missing')", []).expect_err("no such parent");
    assert!(error.to_string().contains("FOREIGN KEY constraint failed"), "{error}");
    let error = conn.execute("DELETE FROM parent WHERE id = 'p1'", []).expect_err("RESTRICT blocks");
    assert!(error.to_string().contains("FOREIGN KEY constraint failed"), "{error}");
    assert_eq!(child_rows(&conn), KEPT, "the failed delete changes nothing");
    conn.execute("DELETE FROM child_restrict", []).expect("delete");
    conn.execute("DELETE FROM parent WHERE id = 'p1'", []).expect("delete");
    assert_eq!(child_rows(&conn), ["child_cascade:c2/p2", "child_null:n1/NULL"], "CASCADE deletes c1 and SET NULL nulls n1");
}

#[test]
fn hook_with_foreign_keys_off_sees_the_copy_but_not_the_drop() {
    let conn = conn_b();
    let events = record(&conn);
    conn.execute_batch("PRAGMA foreign_keys = OFF; BEGIN").expect("begin");
    plain_rebuild(&conn);
    conn.execute_batch("COMMIT").expect("commit");
    let mut seen = taken(&events);
    seen.sort();
    // The copy reports an insert per row. The DROP reports nothing: no foreign-key action runs.
    assert_eq!(seen, ["parent_new:insert:p1", "parent_new:insert:p2"]);
}

#[test]
fn foreign_keys_on_with_only_a_cascade_child_loses_the_rows_and_the_commit_succeeds() {
    assert_single_child_rebuild("ON DELETE CASCADE");
}

#[test]
fn foreign_keys_on_with_only_a_set_null_child_nulls_the_column_and_the_commit_succeeds() {
    assert_single_child_rebuild("ON DELETE SET NULL");
}

/// Sequence 1 with foreign keys on and one referencing table: the rows vanish or turn null, and the commit succeeds.
fn assert_single_child_rebuild(action: &str) {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE parent(id TEXT PRIMARY KEY, v TEXT);
         CREATE TABLE child(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) {action});
         INSERT INTO parent VALUES ('p1', 'a');
         INSERT INTO child VALUES ('c1', 'p1');
         BEGIN; PRAGMA defer_foreign_keys = ON;"
    ))
    .expect("setup");
    plain_rebuild(&conn);
    let after_rebuild = strings(&conn, "SELECT id || '/' || ifnull(parent, 'NULL') FROM child");
    if action.contains("CASCADE") {
        assert!(after_rebuild.is_empty(), "the row is deleted: {after_rebuild:?}");
    } else {
        assert_eq!(after_rebuild, ["c1/NULL"], "the column is nulled");
    }
    // Silent data loss: this commit succeeds, because with one referencing table the deferred counter ends at zero.
    conn.execute_batch("COMMIT").expect("the commit succeeds");
    assert!(strings(&conn, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());
    let stored = strings(&conn, "SELECT id || '/' || ifnull(parent, 'NULL') FROM child");
    if action.contains("CASCADE") {
        assert!(stored.is_empty(), "the child row is gone for good: {stored:?}");
    } else {
        assert_eq!(stored, ["c1/NULL"], "the child column is null for good");
    }
}

#[test]
fn rebuild_with_foreign_keys_on_works_when_the_referencing_tables_are_rebuilt_too() {
    let conn = conn_b();
    conn.execute_batch("BEGIN; PRAGMA defer_foreign_keys = ON").expect("begin");
    let children = [("child_cascade", "ON DELETE CASCADE"), ("child_restrict", "ON DELETE RESTRICT"), ("child_null", "ON DELETE SET NULL")];
    let mut steps = Vec::new();
    // 1. Copy each referencing table to a plain table, then drop it: nothing references the children, so no action runs.
    for (name, _) in children {
        steps.push(format!("CREATE TABLE stash_{name} AS SELECT * FROM {name}"));
    }
    for (name, _) in children {
        steps.push(format!("DROP TABLE {name}"));
    }
    // 2. Nothing references the parent now: rebuild it freely.
    steps.push(PARENT_NEW.to_string());
    steps.push(COPY_NEW.to_string());
    steps.push("DROP TABLE parent".to_string());
    steps.push("ALTER TABLE parent_new RENAME TO parent".to_string());
    // 3. Create the referencing tables again and fill them from the stash.
    for (name, action) in children {
        steps.push(format!("CREATE TABLE {name}(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) {action})"));
        steps.push(format!("INSERT INTO {name} SELECT * FROM stash_{name}"));
        steps.push(format!("DROP TABLE stash_{name}"));
    }
    for sql in &steps {
        conn.execute_batch(sql).unwrap_or_else(|e| panic!("`{sql}` fails: {e}"));
    }
    assert_eq!(child_rows(&conn), KEPT);
    assert_eq!(fk_targets(&conn), ["child_cascade->parent", "child_restrict->parent", "child_null->parent"]);
    assert!(strings(&conn, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());
    conn.execute_batch("COMMIT").expect("the commit succeeds");
    assert_eq!(int(&conn, "PRAGMA foreign_keys"), 1, "the keys stayed on");
    conn.execute("DELETE FROM parent WHERE id = 'p2'", []).expect("delete");
    assert_eq!(int(&conn, "SELECT count(*) FROM child_cascade"), 1, "CASCADE works on the rebuilt tables");
}

// ---- Fact C: STRICT tables ----

#[test]
fn strict_tables_enforce_types_and_keep_constraint_names() {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "CREATE TABLE t(
            id TEXT PRIMARY KEY,
            n INTEGER NOT NULL,
            r REAL,
            CONSTRAINT n_positive CHECK (n > 0)
        ) STRICT",
    )
    .expect("create");
    // Text that is not an integer is refused; text that reads as an integer is converted.
    let error = conn.execute("INSERT INTO t(id, n) VALUES ('a', 'abc')", []).expect_err("text in an INTEGER column fails");
    assert!(error.to_string().contains("cannot store TEXT value in INTEGER column"), "{error}");
    conn.execute("INSERT INTO t(id, n) VALUES ('b', '12')", []).expect("insert");
    assert_eq!(strings(&conn, "SELECT typeof(n) FROM t WHERE id = 'b'"), ["integer"]);
    // An integer in a REAL column is stored as a real.
    conn.execute("INSERT INTO t(id, n, r) VALUES ('c', 1, 5)", []).expect("insert");
    assert_eq!(strings(&conn, "SELECT typeof(r) FROM t WHERE id = 'c'"), ["real"]);
    // The named CHECK refuses a row and the error names the constraint.
    let error = conn.execute("INSERT INTO t(id, n) VALUES ('d', 0)", []).expect_err("check fails");
    assert!(error.to_string().contains("n_positive"), "{error}");
    // ADD COLUMN with NOT NULL DEFAULT and a named CHECK works on a table that has rows.
    conn.execute_batch("ALTER TABLE t ADD COLUMN flag INTEGER NOT NULL DEFAULT 0 CONSTRAINT flag_bool CHECK (flag IN (0, 1))")
        .expect("add column");
    assert_eq!(strings(&conn, "SELECT CAST(flag AS TEXT) FROM t WHERE id = 'b'"), ["0"], "the old rows get the default");
    let error = conn.execute("UPDATE t SET flag = 2", []).expect_err("the added check works");
    assert!(error.to_string().contains("flag_bool"), "{error}");
    // The column list reports the declared type, and the stored SQL keeps both constraint names.
    assert_eq!(
        strings(&conn, "SELECT name || ':' || type FROM pragma_table_xinfo('t') ORDER BY cid"),
        ["id:TEXT", "n:INTEGER", "r:REAL", "flag:INTEGER"]
    );
    let stored = strings(&conn, "SELECT sql FROM sqlite_schema WHERE name = 't'").remove(0);
    assert!(stored.contains("CONSTRAINT n_positive CHECK (n > 0)"), "{stored}");
    assert!(stored.contains("CONSTRAINT flag_bool CHECK (flag IN (0, 1))"), "{stored}");
    assert!(stored.contains("STRICT"), "{stored}");
}

// ---- Fact G: the error codes of foreign-key failures ----

#[test]
fn a_restrict_delete_fails_with_the_trigger_code_and_a_missing_parent_with_the_foreign_key_code() {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE parent(id TEXT PRIMARY KEY) STRICT;
         CREATE TABLE child(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE RESTRICT) STRICT;
         CREATE TABLE loose(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id)) STRICT;
         INSERT INTO parent VALUES ('p1'), ('p2');
         INSERT INTO child VALUES ('c1', 'p1');
         INSERT INTO loose VALUES ('l1', 'p2');",
    )
    .expect("setup");
    let code = |sql: &str| match conn.execute(sql, []) {
        Err(rusqlite::Error::SqliteFailure(failure, message)) => (failure.extended_code, message.unwrap_or_default()),
        other => panic!("{sql}: {other:?}"),
    };
    let fk = "FOREIGN KEY constraint failed".to_string();
    assert_eq!(code("DELETE FROM parent WHERE id = 'p1'"), (rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER, fk.clone()));
    assert_eq!(code("DELETE FROM parent WHERE id = 'p2'"), (rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY, fk.clone()));
    assert_eq!(code("INSERT INTO child VALUES ('c2', 'nobody')"), (rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY, fk.clone()));
    assert_eq!(code("UPDATE child SET parent = 'nobody'"), (rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY, fk));
}
