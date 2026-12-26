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
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    let version: String = conn.query_row("SELECT sqlite_version()", [], |r| r.get(0)).expect("version");
    println!("SQLite version: {version}");
    assert_eq!(
        version, "3.50.2",
        "the facts in section 12 of the spec were proved on this version; warn TinyCld (G138) before any change of the bundled \
         SQLite: 3.53+ adds SQLITE_LIMIT_PARSER_DEPTH and 3.55 counts nested subqueries in SQLITE_LIMIT_EXPR_DEPTH"
    );
}

// ---- G138: the depth of an expression ----

#[test]
fn the_shapes_of_g138_run_on_the_bundled_sqlite() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE t(a INTEGER); INSERT INTO t VALUES (1)").expect("table");

    let joined = vec!["a IN (SELECT a FROM t)"; 1000].join(" AND ");
    let refused = conn.prepare(&format!("SELECT a FROM t WHERE {joined}")).map(drop).expect_err("1,000 joined terms");
    assert!(refused.to_string().contains("Expression tree is too large (maximum depth 1000)"), "{refused}");

    let union = vec!["SELECT 1"; 400].join(" UNION ALL ");
    assert_eq!(int(&conn, &format!("SELECT count(*) FROM t WHERE a IN ({union})")), 1);

    let list = vec!["(SELECT 1)"; 1000].join(", ");
    assert_eq!(int(&conn, &format!("SELECT {list}")), 1);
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
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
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
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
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
    [
        "SELECT 'child_cascade:' || id || '/' || ifnull(parent, 'NULL') FROM child_cascade ORDER BY id",
        "SELECT 'child_restrict:' || id || '/' || ifnull(parent, 'NULL') FROM child_restrict ORDER BY id",
        "SELECT 'child_null:' || id || '/' || ifnull(parent, 'NULL') FROM child_null ORDER BY id",
    ]
    .into_iter()
    .flat_map(|sql| strings(conn, sql))
    .collect()
}

/// The table that each child's foreign key names, as `child->parent`.
fn fk_targets(conn: &Connection) -> Vec<String> {
    [
        "SELECT 'child_cascade->' || \"table\" FROM pragma_foreign_key_list('child_cascade')",
        "SELECT 'child_restrict->' || \"table\" FROM pragma_foreign_key_list('child_restrict')",
        "SELECT 'child_null->' || \"table\" FROM pragma_foreign_key_list('child_null')",
    ]
    .into_iter()
    .flat_map(|sql| strings(conn, sql))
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
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    let setup = match action {
        "ON DELETE CASCADE" => {
            "PRAGMA foreign_keys = ON;
         CREATE TABLE parent(id TEXT PRIMARY KEY, v TEXT);
         CREATE TABLE child(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE CASCADE);
         INSERT INTO parent VALUES ('p1', 'a');
         INSERT INTO child VALUES ('c1', 'p1');
         BEGIN; PRAGMA defer_foreign_keys = ON;"
        }
        "ON DELETE SET NULL" => {
            "PRAGMA foreign_keys = ON;
         CREATE TABLE parent(id TEXT PRIMARY KEY, v TEXT);
         CREATE TABLE child(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE SET NULL);
         INSERT INTO parent VALUES ('p1', 'a');
         INSERT INTO child VALUES ('c1', 'p1');
         BEGIN; PRAGMA defer_foreign_keys = ON;"
        }
        other => panic!("no static setup for {other}"),
    };
    conn.execute_batch(setup).expect("setup");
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
    let steps = [
        // 1. Copy each referencing table to a plain table, then drop it: nothing references the children, so no action runs.
        "CREATE TABLE stash_child_cascade AS SELECT * FROM child_cascade",
        "CREATE TABLE stash_child_restrict AS SELECT * FROM child_restrict",
        "CREATE TABLE stash_child_null AS SELECT * FROM child_null",
        "DROP TABLE child_cascade",
        "DROP TABLE child_restrict",
        "DROP TABLE child_null",
        // 2. Nothing references the parent now: rebuild it freely.
        PARENT_NEW,
        COPY_NEW,
        "DROP TABLE parent",
        "ALTER TABLE parent_new RENAME TO parent",
        // 3. Create the referencing tables again and fill them from the stash.
        "CREATE TABLE child_cascade(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE CASCADE)",
        "INSERT INTO child_cascade SELECT * FROM stash_child_cascade",
        "DROP TABLE stash_child_cascade",
        "CREATE TABLE child_restrict(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE RESTRICT)",
        "INSERT INTO child_restrict SELECT * FROM stash_child_restrict",
        "DROP TABLE stash_child_restrict",
        "CREATE TABLE child_null(id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE SET NULL)",
        "INSERT INTO child_null SELECT * FROM stash_child_null",
        "DROP TABLE stash_child_null",
    ];
    for sql in steps {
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
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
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
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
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

// ---- Facts of aggregates (plan 2b-1, fact A-c): what the bundled SQLite does for the statements of section 8.3 ----

/// A STRICT table of one id, one int, one real, one text and one bool column, in a temporary database file.
fn conn_aggregates() -> (tempfile::TempDir, Connection) {
    let dir = ferrobase_testlog::private_tempdir();
    let conn = ferrobase_data::connection::open(dir.path().join("aggregates.db")).expect("open");
    conn.execute_batch(
        "CREATE TABLE t(
            id INTEGER PRIMARY KEY,
            i INTEGER,
            r REAL,
            s TEXT,
            b INTEGER CHECK (b IN (0, 1)),
            g TEXT
        ) STRICT;",
    )
    .expect("table");
    (dir, conn)
}

#[test]
fn aggregates_a_c_int_sum_overflows_with_the_integer_overflow_message() {
    let (_dir, conn) = conn_aggregates();
    // 9007199254740991 * 1024 = 9223372036854774784, which fits an i64 (max 9223372036854775807): the sum of the two
    // does not.
    let big: i64 = 9_007_199_254_740_991 * 1024;
    assert_eq!(big, 9_223_372_036_854_774_784);
    conn.execute("INSERT INTO t(id, i) VALUES (1, ?1), (2, ?1)", [big]).expect("insert");
    let error = conn.query_row("SELECT SUM(i) FROM t", [], |r| r.get::<_, i64>(0)).expect_err("overflow");
    match &error {
        rusqlite::Error::SqliteFailure(failure, message) => {
            assert_eq!(failure.code, rusqlite::ErrorCode::Unknown, "{error}");
            assert_eq!(message.as_deref(), Some("integer overflow"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(error.to_string(), "integer overflow");
    // One value does not overflow, and `TOTAL` and `AVG` do not raise: they sum as real.
    assert_eq!(int(&conn, "SELECT SUM(i) FROM t WHERE id = 1"), big);
    let total: f64 = conn.query_row("SELECT TOTAL(i) FROM t", [], |r| r.get(0)).expect("total");
    assert!((total - 18_446_744_073_709_549_568.0).abs() < 1e4, "{total}");
    // The statement of section 8.3 for `avg` of an int field raises the same error: the guard is on SUM.
    let error = conn.query_row("SELECT CAST(SUM(i) AS REAL) / COUNT(i) FROM t", [], |r| r.get::<_, f64>(0)).expect_err("overflow");
    assert_eq!(error.to_string(), "integer overflow");
}

#[test]
fn aggregates_a_c_real_sum_against_a_plain_sum_in_id_order() {
    let (_dir, conn) = conn_aggregates();
    let sums = |values: &[f64]| -> (f64, f64, f64) {
        conn.execute("DELETE FROM t", []).expect("clear");
        for (index, value) in values.iter().enumerate() {
            conn.execute("INSERT INTO t(id, r) VALUES (?1, ?2)", rusqlite::params![i64::try_from(index).expect("small") + 1, value])
                .expect("insert");
        }
        let sqlite: f64 = conn.query_row("SELECT SUM(r) FROM t", [], |r| r.get(0)).expect("sum");
        let avg: f64 = conn.query_row("SELECT AVG(r) FROM t", [], |r| r.get(0)).expect("avg");
        let plain = values.iter().fold(0.0, |sum, value| sum + value);
        (sqlite, plain, avg)
    };
    // Ten times 0.1: a plain sum in id order is 0.9999999999999999; SQLite compensates.
    let tenth = [0.1; 10];
    let (sqlite, plain, avg) = sums(&tenth);
    assert_eq!(plain, 0.999_999_999_999_999_9);
    assert_eq!(sqlite, 1.0);
    assert_eq!(avg, 0.1);
    assert_ne!(sqlite, plain, "SUM of reals is not the plain sum in id order");
    // 1e16 + 1 - 1e16: a plain sum loses the 1; SQLite keeps it.
    let (sqlite, plain, _) = sums(&[1e16, 1.0, -1e16]);
    assert_eq!(plain, 0.0);
    assert_eq!(sqlite, 1.0);
    assert_ne!(sqlite, plain);
}

#[test]
fn aggregates_a_c_min_and_max_of_text_with_collate_binary_are_by_bytes() {
    let (_dir, conn) = conn_aggregates();
    conn.execute_batch("INSERT INTO t(id, s) VALUES (1, 'B'), (2, 'a'), (3, 'é'), (4, 'z')").expect("insert");
    // By bytes: 'B' (0x42) < 'a' (0x61) < 'z' (0x7a) < 'é' (0xc3 0xa9).
    assert_eq!(strings(&conn, "SELECT MIN(s COLLATE BINARY) FROM t"), ["B"]);
    assert_eq!(strings(&conn, "SELECT MAX(s COLLATE BINARY) FROM t"), ["é"]);
    // The statement of section 8.3 writes `MAX(r."f")` with no collation: the column has none, so it is BINARY too.
    assert_eq!(strings(&conn, "SELECT MAX(s) FROM t"), ["é"]);
    assert_eq!(strings(&conn, "SELECT s FROM t ORDER BY s COLLATE BINARY"), ["B", "a", "z", "é"]);
    // A column declared NOCASE changes `MIN` unless the statement says BINARY: the collation is the point of the clause.
    conn.execute_batch("CREATE TABLE n(id INTEGER PRIMARY KEY, s TEXT COLLATE NOCASE) STRICT; INSERT INTO n VALUES (1, 'B'), (2, 'a')")
        .expect("nocase");
    assert_eq!(strings(&conn, "SELECT MIN(s) FROM n"), ["a"]);
    assert_eq!(strings(&conn, "SELECT MIN(s COLLATE BINARY) FROM n"), ["B"]);
}

#[test]
fn aggregates_a_c_min_of_a_bool_column_is_an_int_and_group_by_puts_nulls_in_one_group() {
    let (_dir, conn) = conn_aggregates();
    conn.execute_batch("INSERT INTO t(id, b, g) VALUES (1, 1, NULL), (2, 0, NULL), (3, 1, 'x')").expect("insert");
    // MIN of a bool is the int 0 (false when any value is false), and MAX is the int 1.
    assert_eq!(int(&conn, "SELECT MIN(b) FROM t"), 0);
    assert_eq!(int(&conn, "SELECT MAX(b) FROM t"), 1);
    let kind: String = conn.query_row("SELECT typeof(MIN(b)) FROM t", [], |r| r.get(0)).expect("typeof");
    assert_eq!(kind, "integer");
    assert_eq!(int(&conn, "SELECT MIN(b) FROM t WHERE id IN (1, 3)"), 1);
    // The two null group values are one group.
    let mut statement = conn.prepare("SELECT g, COUNT(*) FROM t GROUP BY g ORDER BY g COLLATE BINARY ASC NULLS FIRST").expect("prepare");
    let groups: Vec<(Option<String>, i64)> =
        statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).expect("query").collect::<Result<_, _>>().expect("rows");
    assert_eq!(groups, [(None, 2), (Some("x".to_string()), 1)]);
}

#[test]
fn aggregates_a_c_an_aggregate_with_no_group_by_on_no_rows_gives_one_row() {
    let (_dir, conn) = conn_aggregates();
    conn.execute_batch("INSERT INTO t(id, i, r, s, b) VALUES (1, 5, 1.5, 'a', 1)").expect("insert");
    let row: (i64, Option<i64>, Option<f64>, Option<i64>, Option<String>) = conn
        .query_row("SELECT COUNT(*), SUM(i), AVG(r), MIN(b), MAX(s COLLATE BINARY) FROM t WHERE 0", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .expect("one row");
    assert_eq!(row, (0, None, None, None, None));
    // The average of an int field of section 8.3 is null when the count is 0 (a division by zero is null in SQLite).
    let average: Option<f64> = conn.query_row("SELECT CAST(SUM(i) AS REAL) / COUNT(i) FROM t WHERE 0", [], |r| r.get(0)).expect("average");
    assert_eq!(average, None);
    // With a GROUP BY the same empty set gives no row.
    let rows: i64 = conn.query_row("SELECT COUNT(*) FROM (SELECT g, COUNT(*) FROM t WHERE 0 GROUP BY g)", [], |r| r.get(0)).expect("count");
    assert_eq!(rows, 0);
}

/// The facts of spec section 13, A-c, were proved on this version (Task 1 of plan 2b-1).
#[test]
fn aggregates_a_c_run_on_sqlite_3_50_2() {
    let (_dir, conn) = conn_aggregates();
    let version: String = conn.query_row("SELECT sqlite_version()", [], |r| r.get(0)).expect("version");
    assert_eq!(version, "3.50.2");
}

/// `MIN` and `MAX` keep the first of two equal values, so over `-0.0` and `0.0` the sign of the result
/// depends on the scan order. A REAL column does not keep `-0.0`: SQLite stores a real with an integer value
/// as an integer, and reads it back as `0.0`.
#[test]
fn aggregates_a_c_min_of_zeros_keeps_the_first_and_a_real_column_stores_no_negative_zero() {
    let (_dir, conn) = conn_aggregates();
    let first = |sql: &str| -> f64 { conn.query_row(sql, [], |r| r.get(0)).expect("query") };
    assert!(first("SELECT MIN(x) FROM (SELECT -0.0 AS x UNION ALL SELECT 0.0)").is_sign_negative());
    assert!(first("SELECT MIN(x) FROM (SELECT 0.0 AS x UNION ALL SELECT -0.0)").is_sign_positive());
    conn.execute("INSERT INTO t(id, r) VALUES (1, ?1)", [-0.0_f64]).expect("insert");
    assert!(first("SELECT r FROM t WHERE id = 1").is_sign_positive());
    assert!(first("SELECT MIN(r) FROM t").is_sign_positive());
}

// ---- Fact X7 (plan 2b-2): the children query of a back-relation expand (spec section 6.4) ----

/// Parents `p1` (3 children), `p2` (1 child) and `p3` (no child) in STRICT tables, with an index on the
/// child field `note`. Child `c5` of `p1` is private to `bob`, so the read rule hides it from `ann`.
fn conn_children() -> (tempfile::TempDir, Connection) {
    let dir = ferrobase_testlog::private_tempdir();
    let conn = ferrobase_data::connection::open(dir.path().join("children.db")).expect("open");
    conn.execute_batch(
        "CREATE TABLE notes(id TEXT PRIMARY KEY, title TEXT, \"_version\" INTEGER NOT NULL) STRICT;
         CREATE TABLE comments(
             id TEXT PRIMARY KEY,
             note TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
             body TEXT,
             owner TEXT,
             private INTEGER NOT NULL CHECK (private IN (0, 1)),
             \"_version\" INTEGER NOT NULL
         ) STRICT;
         CREATE INDEX idx_comments_note ON comments(note);
         INSERT INTO notes VALUES ('p1', 'one', 1), ('p2', 'two', 1), ('p3', 'three', 1);
         INSERT INTO comments VALUES
             ('c3', 'p1', 'z', 'ann', 0, 1),
             ('c1', 'p1', 'x', 'ann', 0, 1),
             ('c2', 'p1', 'y', 'bob', 0, 1),
             ('c4', 'p2', 'w', 'bob', 0, 1),
             ('c5', 'p1', 'v', 'bob', 1, 1);",
    )
    .expect("tables");
    (dir, conn)
}

/// The children query of section 6.4 for child field `note`, a read rule (`private = 0 OR owner = ?1`) and the
/// parents `?3`, `?4`, `?5`; `?2` is the cap + 1.
const CHILDREN_SQL: &str = "SELECT \"id\", \"note\", \"body\", \"_version\", \"__n\" FROM (
        SELECT r.\"id\", r.\"note\", r.\"body\", r.\"_version\",
               ROW_NUMBER() OVER (PARTITION BY r.\"note\" ORDER BY r.\"id\" COLLATE BINARY) AS \"__n\"
        FROM \"comments\" AS r
        WHERE (r.\"private\" = 0 OR r.\"owner\" = ?1) AND r.\"note\" IN (?3, ?4, ?5)
    )
    WHERE \"__n\" <= ?2
    ORDER BY \"note\" COLLATE BINARY, \"id\" COLLATE BINARY";

fn children(conn: &Connection, user: &str, cap: i64) -> Vec<(String, String, i64)> {
    let mut statement = conn.prepare(CHILDREN_SQL).expect("prepare");
    statement
        .query_map(rusqlite::params![user, cap + 1, "p1", "p2", "p3"], |r| Ok((r.get(0)?, r.get(1)?, r.get(4)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

#[test]
fn expand_x7_children_query_caps_each_parent_and_marks_a_capped_parent() {
    let (_dir, conn) = conn_children();
    let row = |id: &str, note: &str, n: i64| (id.to_string(), note.to_string(), n);
    // Cap 2: `p1` has 3 readable children for ann (c1, c2, c3; c5 is hidden), so its first 2 by id come with
    // `__n` 1 and 2, and a row with `__n = 3` marks it capped. `p2` has 1 child; `p3` has none and gives no row.
    assert_eq!(children(&conn, "ann", 2), vec![row("c1", "p1", 1), row("c2", "p1", 2), row("c3", "p1", 3), row("c4", "p2", 1)]);
    // For bob, c5 passes the rule: p1 has 4 children; still 2 + the marker.
    assert_eq!(children(&conn, "bob", 2), vec![row("c1", "p1", 1), row("c2", "p1", 2), row("c3", "p1", 3), row("c4", "p2", 1)]);
    // Cap 3: p1 has exactly 3 for ann, so no row has `__n = 4`: p1 is complete.
    assert_eq!(children(&conn, "ann", 3), vec![row("c1", "p1", 1), row("c2", "p1", 2), row("c3", "p1", 3), row("c4", "p2", 1)]);
    // Cap 3 for bob: c5 is the 4th child, so `__n = 4` marks p1 capped.
    assert_eq!(
        children(&conn, "bob", 3),
        vec![row("c1", "p1", 1), row("c2", "p1", 2), row("c3", "p1", 3), row("c5", "p1", 4), row("c4", "p2", 1)]
    );
}

#[test]
fn expand_x7_children_query_plan_uses_the_index_on_the_child_field() {
    let (_dir, conn) = conn_children();
    let plan = |conn: &Connection| -> Vec<String> {
        let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {CHILDREN_SQL}")).expect("prepare");
        statement
            .query_map(rusqlite::params!["ann", 3, "p1", "p2", "p3"], |r| r.get::<_, String>(3))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };
    // The window's partitions come from a search of the index on the child field (one search for each value
    // of the `IN`), never from a scan of the child table. The rest of the plan's text (the co-routines and the
    // temporary B-trees of the sorts) is SQLite's to choose and is not part of the fact.
    let with = plan(&conn);
    assert!(with.iter().any(|line| line.starts_with("SEARCH r USING INDEX") && line.ends_with("(note=?)")), "{with:?}");
    assert!(!with.iter().any(|line| line == "SCAN r" || line.starts_with("SCAN r ")), "{with:?}");
    // With no index on the child field, the query reads the whole child table.
    conn.execute_batch("DROP INDEX idx_comments_note;").expect("drop index");
    let without = plan(&conn);
    assert!(without.contains(&"SCAN r".to_string()), "{without:?}");
    assert!(!without.iter().any(|line| line.contains("USING INDEX")), "{without:?}");
}

// ---- The raw SQL of server code (docs/specs/2026-12-06-js-runtime-3-design.md, section 6.5, risk 5 of section 21) ----

/// A statement that never ends: it counts for ever, so only the progress handler stops it.
const FOR_EVER: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";

fn code(error: &rusqlite::Error) -> Option<rusqlite::ErrorCode> {
    error.sqlite_error_code()
}

/// A connection with one table `notes`, and a progress handler that stops each statement while `stop` is set.
fn conn_with_stop() -> (Connection, Arc<std::sync::atomic::AtomicBool>) {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE notes(id TEXT PRIMARY KEY, title TEXT NOT NULL, _seq INTEGER, _version INTEGER);").expect("table");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    conn.progress_handler(1000, Some(move || flag.load(std::sync::atomic::Ordering::SeqCst)));
    (conn, stop)
}

#[test]
fn the_authorizer_the_progress_handler_and_the_preupdate_hook_work_on_one_connection() {
    let (conn, stop) = conn_with_stop();
    let changes = record(&conn);
    conn.authorizer(Some(|context: rusqlite::hooks::AuthContext<'_>| match context.action {
        rusqlite::hooks::AuthAction::CreateTable { .. } => rusqlite::hooks::Authorization::Deny,
        _ => rusqlite::hooks::Authorization::Allow,
    }));
    let refused = conn.prepare("CREATE TABLE other(a)").map(|_| ()).expect_err("the authorizer refuses a CREATE TABLE at prepare");
    assert_eq!(code(&refused), Some(rusqlite::ErrorCode::AuthorizationForStatementDenied), "{refused}");
    conn.execute("INSERT INTO notes(id, title) VALUES ('n1', 'Milk')", []).expect("an insert passes");
    assert_eq!(taken(&changes), ["notes:insert:n1"]);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let stopped = conn.query_row(FOR_EVER, [], |r| r.get::<_, i64>(0)).expect_err("the progress handler stops the statement");
    assert_eq!(code(&stopped), Some(rusqlite::ErrorCode::OperationInterrupted), "{stopped}");
}

#[test]
fn a_statement_that_the_progress_handler_stops_leaves_the_transaction_open_and_usable() {
    let (conn, stop) = conn_with_stop();
    conn.execute_batch("BEGIN IMMEDIATE").expect("begin");
    conn.execute("INSERT INTO notes(id, title) VALUES ('n1', 'Milk')", []).expect("insert");
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let stopped = conn.query_row(FOR_EVER, [], |r| r.get::<_, i64>(0)).expect_err("stopped");
    assert_eq!(code(&stopped), Some(rusqlite::ErrorCode::OperationInterrupted), "{stopped}");
    stop.store(false, std::sync::atomic::Ordering::SeqCst);
    // An interrupted read leaves the transaction open: the next statement runs in it.
    assert!(!conn.is_autocommit(), "the transaction is still open");
    conn.execute("INSERT INTO notes(id, title) VALUES ('n2', 'Bread')", []).expect("a write after the stop");
    assert_eq!(int(&conn, "SELECT count(*) FROM notes"), 2);
    conn.execute_batch("ROLLBACK").expect("rollback");
    assert_eq!(int(&conn, "SELECT count(*) FROM notes"), 0);
    conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO notes(id, title) VALUES ('n3', 'Tea'); COMMIT").expect("the next transaction");
    assert_eq!(int(&conn, "SELECT count(*) FROM notes"), 1);
}

/// The actions that the authorizer gets while `sql` is prepared, in their order.
fn actions(conn: &Connection, sql: &str) -> Vec<String> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    conn.authorizer(Some(move |context: rusqlite::hooks::AuthContext<'_>| {
        sink.lock().unwrap().push(format!("{:?}", context.action));
        rusqlite::hooks::Authorization::Allow
    }));
    let prepared = conn.prepare(sql).map(|_| ());
    conn.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>);
    prepared.unwrap_or_else(|e| panic!("{sql}: {e}"));
    seen.lock().unwrap().clone()
}

#[test]
fn the_authorizer_names_the_table_and_the_column_of_an_update() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE t(id TEXT PRIMARY KEY, title TEXT, _seq INTEGER); ATTACH ':memory:' AS other;").expect("schema");
    assert_eq!(actions(&conn, "UPDATE t SET _seq = 1"), [r#"Update { table_name: "t", column_name: "_seq" }"#]);
    // The first actions of each statement kind that Task 10 matches on. The DDL action is not always the
    // first one: a `CREATE TABLE` first inserts into `sqlite_master`, and a `DROP TABLE` first deletes from it.
    let cases: [(&str, &[&str]); 8] = [
        ("CREATE TABLE u(a)", &[r#"Insert { table_name: "sqlite_master" }"#, r#"CreateTable { table_name: "u" }"#]),
        (
            "DROP TABLE t",
            &[r#"Delete { table_name: "sqlite_master" }"#, r#"DropTable { table_name: "t" }"#, r#"Delete { table_name: "t" }"#],
        ),
        ("ALTER TABLE t ADD COLUMN b", &[r#"AlterTable { database_name: "main", table_name: "t" }"#]),
        ("PRAGMA user_version = 3", &[r#"Pragma { pragma_name: "user_version", pragma_value: Some("3") }"#]),
        ("ATTACH ':memory:' AS third", &[r#"Attach { filename: ":memory:" }"#]),
        ("DETACH other", &[r#"Detach { database_name: "other" }"#]),
        ("INSERT INTO t(id) VALUES ('a')", &[r#"Insert { table_name: "t" }"#]),
        ("DELETE FROM t WHERE id = 'a'", &[r#"Delete { table_name: "t" }"#, r#"Read { table_name: "t", column_name: "id" }"#]),
    ];
    for (sql, first) in cases {
        let seen = actions(&conn, sql);
        println!("{sql}: {seen:?}");
        assert!(seen.len() >= first.len(), "{sql}: {seen:?}");
        assert_eq!(seen[..first.len()], *first, "{sql}");
    }
}

/// The read layer of a read as a user (plan user-sql-read, ruling 12) allows `json_each` and `json_tree` over one bound
/// value by the action that SQLite gives for them: a `Read` of each column of the table-valued function that the
/// statement names (not its hidden argument column), and no `Function` action.
#[test]
fn a_table_valued_json_each_is_a_read_of_json_each() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    let set = |sql: &str| actions(&conn, sql).into_iter().collect::<std::collections::BTreeSet<String>>();
    let read = |table: &str, column: &str| format!(r#"Read {{ table_name: "{table}", column_name: "{column}" }}"#);
    let select = "Select".to_string();
    assert_eq!(set("SELECT value FROM json_each(?1)"), [select.clone(), read("json_each", "value")].into_iter().collect());
    assert_eq!(
        set("SELECT key, value FROM json_tree(?1)"),
        [select, read("json_tree", "key"), read("json_tree", "value")].into_iter().collect()
    );
}

#[test]
fn sqlite3_stmt_readonly_tells_a_read_from_a_write() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE t(id TEXT PRIMARY KEY, n INTEGER);").expect("table");
    assert!(conn.prepare("SELECT n FROM t").expect("prepare").readonly());
    assert!(!conn.prepare("UPDATE t SET n = n + 1 RETURNING n").expect("prepare").readonly());
}

// ---- Facts of the writer and the disk (Task 11W, spec section 8.10) ----

/// Two times the 1,000 pages (of 4 KiB) at which an automatic checkpoint would start the WAL again.
const TWO_CHECKPOINTS: u64 = 8 * 1024 * 1024;

/// A writer connection in WAL mode with `synchronous = NORMAL` on a temporary file, and a table of rows.
fn wal_writer() -> (tempfile::TempDir, Connection) {
    let dir = ferrobase_testlog::private_tempdir();
    let conn = ferrobase_data::connection::open(dir.path().join("wal.db")).expect("open");
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0)).expect("wal");
    assert_eq!(mode, "wal");
    conn.execute_batch("PRAGMA synchronous = NORMAL; CREATE TABLE t(id INTEGER PRIMARY KEY, body BLOB NOT NULL);").expect("table");
    (dir, conn)
}

/// A second connection on the same file.
fn wal_reader(dir: &tempfile::TempDir) -> Connection {
    ferrobase_data::connection::open(dir.path().join("wal.db")).expect("open the reader")
}

fn wal_size(dir: &tempfile::TempDir) -> u64 {
    std::fs::metadata(dir.path().join("wal.db-wal")).map_or(0, |m| m.len())
}

/// `count` rows of 4 KiB, one commit for each row.
fn commit_rows(conn: &Connection, count: usize) {
    let body = vec![7u8; 4096];
    for _ in 0..count {
        conn.execute("INSERT INTO t(body) VALUES (?1)", [&body]).expect("insert");
    }
}

/// A reader that has run `BEGIN` and one `SELECT`: it holds its view of the database.
fn hold_a_view(dir: &tempfile::TempDir) -> Connection {
    let reader = wal_reader(dir);
    reader.execute_batch("BEGIN").expect("begin");
    assert_eq!(int(&reader, "SELECT count(*) FROM t"), 0);
    reader
}

#[test]
fn normal_is_1_and_the_default_automatic_checkpoint_is_1000_pages() {
    let (_dir, conn) = wal_writer();
    assert_eq!(int(&conn, "PRAGMA synchronous"), 1);
    assert_eq!(int(&conn, "PRAGMA wal_autocheckpoint"), 1000);
}

#[test]
fn a_read_that_holds_its_view_keeps_the_wal_file_growing() {
    let (dir, conn) = wal_writer();
    let reader = hold_a_view(&dir);
    commit_rows(&conn, 3000);
    let held = wal_size(&dir);
    println!("WAL with a held read: {held} bytes");
    assert!(held > TWO_CHECKPOINTS, "the WAL grows past two checkpoints while a read holds its view: {held}");
    drop(reader);

    // The twin: no read holds a view, so the automatic checkpoint starts the WAL again.
    let (dir, conn) = wal_writer();
    commit_rows(&conn, 3000);
    let free = wal_size(&dir);
    println!("WAL with no held read: {free} bytes");
    assert!(free > 0, "the commits went to the WAL");
    assert!(free < TWO_CHECKPOINTS, "the WAL starts again with no held read: {free}");
}

#[test]
fn journal_size_limit_cuts_the_wal_file_back_when_the_wal_starts_again() {
    let (dir, conn) = wal_writer();
    conn.execute_batch("PRAGMA journal_size_limit = 1048576").expect("limit");
    let reader = hold_a_view(&dir);
    commit_rows(&conn, 3000);
    let held = wal_size(&dir);
    assert!(held > TWO_CHECKPOINTS, "the held read keeps the WAL growing: {held}");
    reader.execute_batch("ROLLBACK").expect("the reader lets its view go");
    commit_rows(&conn, 10);
    let after = wal_size(&dir);
    println!("WAL with the held read: {held} bytes; 10 commits after its end: {after} bytes");
    assert!(after <= 1024 * 1024, "the WAL file is cut back to the limit: {after}");
}

#[test]
fn an_interrupt_stops_a_statement_that_runs_and_the_connection_reads_again() {
    let (dir, _writer) = wal_writer();
    let reader = wal_reader(&dir);
    let handle = reader.get_interrupt_handle();
    let (began, running) = std::sync::mpsc::channel();
    let first = Mutex::new(Some(began));
    reader.progress_handler(
        1000,
        Some(move || {
            if let Some(began) = first.lock().expect("lock").take() {
                began.send(()).expect("send");
            }
            false
        }),
    );
    let thread = ferrobase_spawn::spawn_thread(move || {
        reader.execute_batch("BEGIN").expect("begin");
        let result = reader.query_row(FOR_EVER, [], |r| r.get::<_, i64>(0));
        (reader, result)
    });
    running.recv().expect("the statement runs");
    handle.interrupt();
    let (reader, result) = thread.join().expect("join");
    let stopped = result.expect_err("the interrupt stops the statement");
    assert_eq!(code(&stopped), Some(rusqlite::ErrorCode::OperationInterrupted), "{stopped}");
    reader.execute_batch("ROLLBACK").expect("rollback after the interrupt");
    assert_eq!(int(&reader, "SELECT 1"), 1);
}

#[test]
fn an_interrupt_with_no_statement_running_stops_no_later_statement() {
    let (_dir, conn) = wal_writer();
    conn.get_interrupt_handle().interrupt();
    assert_eq!(int(&conn, "SELECT 1"), 1);
}

// ---- The READ actions of a FROM item whose columns are not used (plan user-sql-read, the read layer) ----

/// The `READ` actions of the prepare of `sql`, as `table(column)@db`.
fn reads_of(conn: &Connection, sql: &str) -> Vec<String> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    conn.authorizer(Some(move |context: rusqlite::hooks::AuthContext<'_>| {
        if let rusqlite::hooks::AuthAction::Read { table_name, column_name } = context.action {
            sink.lock().expect("lock").push(format!("{table_name}({column_name})@{}", context.database_name.unwrap_or("None")));
        }
        rusqlite::hooks::Authorization::Allow
    }));
    conn.prepare(sql).expect("prepare");
    conn.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>);
    std::mem::take(&mut *seen.lock().expect("lock"))
}

/// `count(*)` uses no column of its FROM item, so SQLite asks for a `READ` of the item's name with the column "": with
/// no database for a CTE, and for an unqualified table or eponymous virtual table too (no column is read through the
/// item). So the read layer cannot tell them apart by the callback: the scan refuses each real table and virtual table
/// name in the text.
#[test]
fn count_of_a_cte_asks_a_read_with_no_column_and_no_database() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE t(a)").expect("table");
    assert_eq!(reads_of(&conn, "WITH c AS (SELECT 1 AS x) SELECT count(*) FROM c"), ["c()@None"]);
    assert_eq!(reads_of(&conn, "SELECT count(*) FROM t"), ["t()@None"]);
    assert_eq!(reads_of(&conn, "SELECT count(*) FROM main.t"), ["t()@main"]);
    assert_eq!(reads_of(&conn, "SELECT count(*) FROM dbstat"), ["dbstat()@None"]);
    assert_eq!(reads_of(&conn, "WITH c AS (SELECT 1 AS x) SELECT x FROM c"), Vec::<String>::new(), "a used column of a CTE: no READ");
    let modules = strings(&conn, "SELECT name FROM pragma_module_list ORDER BY name");
    println!("modules: {modules:?}");
    assert!(modules.iter().any(|name| name == "dbstat"), "{modules:?}");
}
