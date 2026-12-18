//! Tests of SQLite FTS5 itself, through rusqlite: not of Ferrobase code. Each test asserts what the bundled SQLite
//! does today for a fact of section 4.1 of the part 1d spec (and the facts F23 to F25 of the plan), so a SQLite
//! upgrade that changes a fact fails here and the design of full-text search is checked again.
use std::sync::{Arc, Mutex};

use rusqlite::{
    Connection, StatementStatus,
    hooks::{AuthAction, AuthContext, Authorization, PreUpdateCase},
    params,
};

fn strings(conn: &Connection, sql: &str) -> Vec<String> {
    let mut statement = conn.prepare(sql).expect("prepare");
    statement.query_map([], |r| r.get::<_, String>(0)).expect("query").collect::<Result<_, _>>().expect("rows")
}

fn int(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).expect("query")
}

#[path = "support/fts_fixture.rs"]
mod fts_fixture;

use fts_fixture::{TOKENIZE_WORDS, TRIGGERS, index_sql};

const TOKENIZE_ENGLISH: &str = "porter unicode61 remove_diacritics 2";
const TOKENIZE_TRIGRAM: &str = "trigram remove_diacritics 1";

const TABLES: &str = r#"
    CREATE TABLE "p" ("id" TEXT PRIMARY KEY NOT NULL) STRICT;
    CREATE TABLE "t" ("id" TEXT NOT NULL UNIQUE, "title" TEXT, "body" TEXT, "p" TEXT REFERENCES "p"("id") ON DELETE CASCADE,
        "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0, "_doc" INTEGER PRIMARY KEY) STRICT;
"#;

const DROP_INDEX: &str = r#"
    DROP TRIGGER "_t:fts_ai"; DROP TRIGGER "_t:fts_ad"; DROP TRIGGER "_t:fts_au"; DROP TABLE "_t:fts";
"#;

/// Makes the fixture of the brief on `conn`.
fn setup(conn: &Connection, tokenize: &str, prefix: Option<&str>) {
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = ON").expect("pragmas");
    conn.execute_batch(TABLES).expect("tables");
    conn.execute_batch(index_sql(tokenize, prefix)).expect("index");
}

/// An in-memory database with the tables `p` and `t`, the index `_t:fts` and its three triggers.
fn fts_db(tokenize: &str, prefix: Option<&str>) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    setup(&conn, tokenize, prefix);
    conn
}

/// `integrity-check` with rank 1 (which compares the index with the content table): `false` for
/// `SQLITE_CORRUPT_VTAB`, a panic for any other error.
fn intact(conn: &Connection) -> bool {
    match conn.execute(r#"INSERT INTO "_t:fts"("_t:fts", rank) VALUES ('integrity-check', 1)"#, []) {
        Ok(_) => true,
        Err(rusqlite::Error::SqliteFailure(failure, _)) if failure.extended_code == rusqlite::ffi::SQLITE_CORRUPT_VTAB => false,
        Err(other) => panic!("integrity-check: {other}"),
    }
}

fn insert(conn: &Connection, id: &str, title: Option<&str>, body: Option<&str>) {
    conn.execute(r#"INSERT INTO "t"("id", "title", "body") VALUES (?1, ?2, ?3)"#, params![id, title, body]).expect("insert");
}

/// The ids of the rows of `t` that the MATCH text finds, in id order.
fn matches(conn: &Connection, text: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn
        .prepare(r#"SELECT r."id" FROM "t" AS r WHERE r."_doc" IN (SELECT rowid FROM "_t:fts" WHERE "_t:fts" MATCH ?1) ORDER BY r."id""#)?;
    statement.query_map([text], |r| r.get::<_, String>(0))?.collect()
}

fn found(conn: &Connection, text: &str) -> Vec<String> {
    matches(conn, text).unwrap_or_else(|e| panic!("MATCH {text:?}: {e}"))
}

/// Installs a preupdate hook that records `table:insert|delete|update` for each reported change.
fn record(conn: &Connection) -> Arc<Mutex<Vec<String>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    conn.preupdate_hook(Some(move |_action, _db: &str, table: &str, case: &PreUpdateCase| {
        let kind = match case {
            PreUpdateCase::Insert(_) => "insert",
            PreUpdateCase::Delete(_) => "delete",
            PreUpdateCase::Update { .. } => "update",
            PreUpdateCase::Unknown => "unknown",
        };
        sink.lock().expect("lock").push(format!("{table}:{kind}"));
    }));
    events
}

fn taken(events: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    std::mem::take(&mut *events.lock().expect("lock"))
}

fn is_shadow(event: &str) -> bool {
    event.starts_with("_t:fts_")
}

// ---- F1 ----

#[test]
fn f1_fts5_is_compiled_in_and_the_three_tokenizers_make_a_table() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    let options = strings(&conn, "SELECT compile_options FROM pragma_compile_options");
    assert!(options.iter().any(|o| o == "ENABLE_FTS5"), "{options:?}");
    for tokenize in [TOKENIZE_WORDS, TOKENIZE_ENGLISH, TOKENIZE_TRIGRAM] {
        let conn = fts_db(tokenize, None);
        insert(&conn, "a", Some("hello"), None);
        assert_eq!(found(&conn, r#"("hello")"#), ["a"], "{tokenize}");
    }
    // An unknown tokenizer fails, so the loop above proves the three names.
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch(TABLES).expect("tables");
    let error = conn.execute_batch(index_sql("nosuch", None)).expect_err("an unknown tokenizer fails");
    println!("unknown tokenizer: {error}");
}

// ---- F2 ----

#[test]
fn f2_the_preupdate_hook_reports_the_shadow_tables_and_not_the_virtual_table() {
    let conn = fts_db(TOKENIZE_WORDS, Some("2 3"));
    let events = record(&conn);
    insert(&conn, "a", Some("the quick brown fox"), Some("jumps over the lazy dog"));
    let seen = taken(&events);
    println!("F2: {} calls for one insert: {seen:?}", seen.len());
    assert!(!seen.iter().any(|e| e.starts_with("_t:fts:")), "no call for the virtual table: {seen:?}");
    assert_eq!(seen.iter().filter(|e| e.starts_with("t:")).count(), 1, "{seen:?}");
    assert_eq!(seen.iter().filter(|e| e.as_str() == "t:insert").count(), 1, "{seen:?}");
    let shadow = seen.iter().filter(|e| is_shadow(e)).count();
    assert!(shadow > 0, "the writes to the shadow tables are reported: {seen:?}");
    assert_eq!(shadow + 1, seen.len(), "every other call is for a shadow table: {seen:?}");
}

// ---- F3 ----

#[test]
fn f3_the_triggers_keep_the_index_equal() {
    let conn = fts_db(TOKENIZE_WORDS, Some("2 3"));
    conn.execute_batch(r#"INSERT INTO "p" VALUES ('p1')"#).expect("parent");
    assert!(intact(&conn), "empty");

    conn.execute(r#"INSERT INTO "t"("id", "title", "body", "p") VALUES ('a', 'red fox', 'runs', 'p1')"#, []).expect("insert a");
    insert(&conn, "b", Some("blue fox"), Some("sleeps"));
    insert(&conn, "c", Some("green fox"), None);
    assert!(intact(&conn), "after an insert");
    assert_eq!(found(&conn, r#"("fox")"#), ["a", "b", "c"]);

    conn.execute(r#"UPDATE "t" SET "title" = 'blue cat' WHERE "id" = 'b'"#, []).expect("update");
    assert!(intact(&conn), "after an update of title");
    assert_eq!(found(&conn, r#"("fox")"#), ["a", "c"]);
    assert_eq!(found(&conn, r#"("cat")"#), ["b"]);

    conn.execute(r#"DELETE FROM "t" WHERE "id" = 'c'"#, []).expect("delete");
    assert!(intact(&conn), "after a delete");
    assert_eq!(found(&conn, r#"("fox")"#), ["a"]);

    conn.execute(r#"DELETE FROM "p" WHERE "id" = 'p1'"#, []).expect("delete parent");
    assert_eq!(int(&conn, r#"SELECT count(*) FROM "t""#), 1, "the cascade deleted a");
    assert!(intact(&conn), "after a cascaded delete");
    assert!(found(&conn, r#"("fox")"#).is_empty());

    conn.execute_batch("BEGIN").expect("begin");
    insert(&conn, "d", Some("grey wolf"), None);
    conn.execute(r#"UPDATE "t" SET "body" = 'wakes' WHERE "id" = 'b'"#, []).expect("update");
    assert_eq!(found(&conn, r#"("wolf")"#), ["d"], "the index changes in the transaction");
    conn.execute_batch("ROLLBACK").expect("rollback");
    assert!(intact(&conn), "after a rollback");
    assert!(found(&conn, r#"("wolf")"#).is_empty());
    assert_eq!(found(&conn, r#"("sleeps")"#), ["b"]);

    conn.execute_batch("BEGIN; SAVEPOINT s").expect("savepoint");
    insert(&conn, "e", Some("black wolf"), None);
    conn.execute(r#"DELETE FROM "t" WHERE "id" = 'b'"#, []).expect("delete");
    conn.execute_batch("ROLLBACK TO s").expect("rollback to");
    assert!(intact(&conn), "after a rollback to a savepoint");
    insert(&conn, "f", Some("white owl"), None);
    conn.execute_batch("COMMIT").expect("commit");
    assert!(intact(&conn), "after the commit");
    assert!(found(&conn, r#"("wolf")"#).is_empty());
    assert_eq!(found(&conn, r#"("sleeps")"#), ["b"]);
    assert_eq!(found(&conn, r#"("owl")"#), ["f"]);

    // The check can fail: without the update trigger, an update leaves the index wrong.
    conn.execute_batch(r#"DROP TRIGGER "_t:fts_au""#).expect("drop trigger");
    conn.execute(r#"UPDATE "t" SET "title" = 'brown owl' WHERE "id" = 'f'"#, []).expect("update");
    assert!(!intact(&conn), "integrity-check finds an index that the triggers did not keep");
}

// ---- F4 ----

const REPLACE_A: &str = r#"INSERT OR REPLACE INTO "t"("id", "title", "body") VALUES ('a', 'new words', NULL)"#;

#[test]
fn f4_replace_needs_recursive_triggers() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    conn.execute_batch("PRAGMA recursive_triggers = OFF").expect("pragma");
    insert(&conn, "a", Some("old words"), None);
    conn.execute(REPLACE_A, []).expect("replace");
    assert_eq!(int(&conn, r#"SELECT count(*) FROM "t""#), 1);
    assert!(!intact(&conn), "with recursive_triggers off the old row's words stay in the index");

    let conn = fts_db(TOKENIZE_WORDS, None);
    assert_eq!(int(&conn, "PRAGMA recursive_triggers"), 1);
    insert(&conn, "a", Some("old words"), None);
    conn.execute(REPLACE_A, []).expect("replace");
    assert_eq!(int(&conn, r#"SELECT count(*) FROM "t""#), 1);
    assert!(intact(&conn), "with recursive_triggers on the delete trigger runs");
    assert!(found(&conn, r#"("old")"#).is_empty());
    assert_eq!(found(&conn, r#"("new")"#), ["a"]);
}

// ---- F5 ----

#[test]
fn f5_an_update_with_equal_values_writes_nothing_to_the_index() {
    let conn = fts_db(TOKENIZE_WORDS, Some("2 3"));
    insert(&conn, "a", Some("red fox"), Some("runs"));
    let events = record(&conn);
    conn.execute(r#"UPDATE "t" SET "title" = "title", "body" = "body", "_seq" = 9"#, []).expect("update");
    let seen = taken(&events);
    assert_eq!(seen, ["t:update"], "the update ran and wrote nothing to the index");
    assert_eq!(int(&conn, r#"SELECT "_seq" FROM "t""#), 9);
    // The hook sees the index when a value changes.
    conn.execute(r#"UPDATE "t" SET "title" = 'red cat', "body" = "body""#, []).expect("update");
    let seen = taken(&events);
    assert!(seen.iter().any(|e| is_shadow(e)), "{seen:?}");
    assert!(intact(&conn));
}

// ---- F7 ----

#[test]
fn f7_a_rebuild_without_the_rowid_gives_new_rowids() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch(
        r#"CREATE TABLE "u" ("id" TEXT PRIMARY KEY NOT NULL, "v" TEXT) STRICT;
           INSERT INTO "u" VALUES ('a', '1'), ('b', '2'), ('c', '3'), ('d', '4'), ('e', '5');
           DELETE FROM "u" WHERE "id" IN ('b', 'c');
           CREATE TABLE "plain" ("id" TEXT PRIMARY KEY NOT NULL, "v" TEXT) STRICT;
           INSERT INTO "plain"("id", "v") SELECT "id", "v" FROM "u" ORDER BY rowid;
           CREATE TABLE "named" ("id" TEXT PRIMARY KEY NOT NULL, "v" TEXT) STRICT;
           INSERT INTO "named"(rowid, "id", "v") SELECT rowid, "id", "v" FROM "u";"#,
    )
    .expect("setup");
    let rowids = |table: &str| {
        let select = match table {
            "u" => r#"SELECT "id" || '=' || rowid FROM "u" ORDER BY "id""#,
            "plain" => r#"SELECT "id" || '=' || rowid FROM "plain" ORDER BY "id""#,
            "named" => r#"SELECT "id" || '=' || rowid FROM "named" ORDER BY "id""#,
            other => panic!("no static select for {other}"),
        };
        strings(&conn, select)
    };
    assert_eq!(rowids("u"), ["a=1", "d=4", "e=5"]);
    assert_eq!(rowids("plain"), ["a=1", "d=2", "e=3"], "a copy of the named columns gives new rowids");
    assert_eq!(rowids("named"), ["a=1", "d=4", "e=5"], "a copy that names rowid keeps them");
    conn.execute_batch("VACUUM").expect("vacuum");
    println!("F7: rowids of u after VACUUM: {:?} (not asserted: the documentation does not promise them)", rowids("u"));
}

// ---- F8 ----

/// The extended code and the message of a failed statement.
fn failure(result: rusqlite::Result<usize>) -> (i32, String) {
    match result {
        Err(rusqlite::Error::SqliteFailure(failure, message)) => (failure.extended_code, message.unwrap_or_default()),
        other => panic!("expected a failure: {other:?}"),
    }
}

fn query_plan(conn: &Connection, sql: &str) -> Vec<String> {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).expect("prepare");
    statement.query_map(["x"], |r| r.get::<_, String>(3)).expect("query").collect::<Result<_, _>>().expect("rows")
}

#[test]
fn f8_the_doc_layout_behaves_as_the_id_primary_key() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    conn.execute_batch(r#"CREATE TABLE "c" ("id" TEXT PRIMARY KEY NOT NULL, "t" TEXT REFERENCES "t"("id")) STRICT"#).expect("child");
    for id in ["a", "b", "c"] {
        insert(&conn, id, Some(id), None);
    }
    assert_eq!(strings(&conn, r#"SELECT "id" || '=' || "_doc" FROM "t" ORDER BY "id""#), ["a=1", "b=2", "c=3"]);

    conn.execute(r#"INSERT INTO "c" VALUES ('c1', 'a')"#, []).expect("a reference to an existing id");
    let (code, message) = failure(conn.execute(r#"INSERT INTO "c" VALUES ('c2', 'missing')"#, []));
    assert_eq!((code, message.as_str()), (rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY, "FOREIGN KEY constraint failed"));

    let select = r#"SELECT * FROM "t" WHERE "id" = ?"#;
    let plan = query_plan(&conn, select);
    assert!(plan.iter().any(|line| line.contains("sqlite_autoindex_t_1")), "{plan:?}");

    let (code, message) = failure(conn.execute(r#"INSERT INTO "t"("id") VALUES ('a')"#, []));
    assert_eq!(message, "UNIQUE constraint failed: t.id");
    assert_eq!(code, rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE);

    // Today's layout, for comparison: the same plan text and the same message. The extended code differs.
    let today = ferrobase_data::connection::open_in_memory().expect("open");
    today
        .execute_batch(r#"CREATE TABLE "t" ("id" TEXT PRIMARY KEY NOT NULL, "title" TEXT) STRICT; INSERT INTO "t"("id") VALUES ('a')"#)
        .expect("today");
    assert_eq!(query_plan(&today, select), plan, "the same plan text");
    let (today_code, today_message) = failure(today.execute(r#"INSERT INTO "t"("id") VALUES ('a')"#, []));
    assert_eq!(today_message, message, "the same message");
    assert_eq!(today_code, rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY, "today's layout gives the primary-key code");
    println!("F8: plan {plan:?}; message {message:?}; code {code} (today's layout: {today_code})");
}

// ---- F9 ----

/// The rebuild of `t` that a migration makes: a new table, a copy, a drop and a rename. The copy names
/// `_doc` when `keep_doc` is true.
fn rebuild_t(conn: &Connection, keep_doc: bool) {
    let rebuild = if keep_doc {
        r#"CREATE TABLE "t_new" ("id" TEXT NOT NULL UNIQUE, "title" TEXT, "body" TEXT, "p" TEXT REFERENCES "p"("id") ON DELETE CASCADE,
               "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0, "_doc" INTEGER PRIMARY KEY) STRICT;
           INSERT INTO "t_new"("id", "title", "body", "p", "_version", "_seq", "_doc") SELECT "id", "title", "body", "p", "_version", "_seq", "_doc" FROM "t" ORDER BY "_doc";
           DROP TABLE "t";
           ALTER TABLE "t_new" RENAME TO "t";"#
    } else {
        r#"CREATE TABLE "t_new" ("id" TEXT NOT NULL UNIQUE, "title" TEXT, "body" TEXT, "p" TEXT REFERENCES "p"("id") ON DELETE CASCADE,
               "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0, "_doc" INTEGER PRIMARY KEY) STRICT;
           INSERT INTO "t_new"("id", "title", "body", "p", "_version", "_seq") SELECT "id", "title", "body", "p", "_version", "_seq" FROM "t" ORDER BY "_doc";
           DROP TABLE "t";
           ALTER TABLE "t_new" RENAME TO "t";"#
    };
    conn.execute_batch(rebuild).expect("rebuild");
}

fn schema_objects(conn: &Connection) -> Vec<String> {
    strings(conn, "SELECT type || ':' || name FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY name")
}

#[test]
fn f9_drop_of_the_content_table_drops_the_triggers_and_keeps_the_index() {
    for keep_doc in [true, false] {
        let conn = fts_db(TOKENIZE_WORDS, None);
        for (id, title) in [("a", "one fox"), ("b", "two fox"), ("c", "three fox"), ("d", "four fox")] {
            insert(&conn, id, Some(title), None);
        }
        conn.execute(r#"DELETE FROM "t" WHERE "id" IN ('b', 'c')"#, []).expect("delete");
        conn.execute_batch("BEGIN").expect("begin");
        rebuild_t(&conn, keep_doc);
        let objects = schema_objects(&conn);
        assert!(!objects.iter().any(|o| o.starts_with("trigger:")), "the drop took the triggers: {objects:?}");
        assert!(objects.contains(&"table:_t:fts".to_string()), "the index stays: {objects:?}");
        conn.execute_batch(TRIGGERS).expect("triggers");
        conn.execute_batch("COMMIT").expect("commit");
        if keep_doc {
            assert!(intact(&conn), "a rebuild that copies _doc keeps the index right");
            assert_eq!(found(&conn, r#"("four")"#), ["d"]);
        } else {
            assert!(!intact(&conn), "a rebuild that does not copy _doc makes the index wrong");
        }
    }

    let conn = fts_db(TOKENIZE_WORDS, None);
    conn.execute_batch(r#"DROP TABLE "_t:fts""#).expect("drop index");
    let objects = schema_objects(&conn);
    assert_eq!(objects.iter().filter(|o| o.starts_with("trigger:")).count(), 3, "the triggers stay: {objects:?}");
    let error = conn.execute(r#"INSERT INTO "t"("id") VALUES ('a')"#, []).expect_err("the trigger fails");
    assert!(error.to_string().contains("no such table"), "{error}");
    println!("F9: {error}");
}

// ---- F10 ----

#[test]
fn f10_the_objects_are_made_filled_and_dropped_in_one_transaction() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = ON").expect("pragmas");
    conn.execute_batch(TABLES).expect("tables");
    conn.execute_batch(r#"INSERT INTO "t"("id", "title") VALUES ('a', 'red fox'), ('b', 'blue cat')"#).expect("rows");

    conn.execute_batch("BEGIN").expect("begin");
    conn.execute_batch(index_sql(TOKENIZE_WORDS, Some("2 3"))).expect("create");
    conn.execute_batch(r#"CREATE TABLE "between" ("id" TEXT PRIMARY KEY NOT NULL) STRICT"#).expect("create table");
    conn.execute_batch(r#"INSERT INTO "_t:fts"("_t:fts") VALUES ('rebuild')"#).expect("rebuild");
    assert!(intact(&conn));
    assert_eq!(found(&conn, r#"("fox")"#), ["a"]);
    conn.execute_batch(DROP_INDEX).expect("drop");
    conn.execute_batch("COMMIT").expect("the commit passes");
    assert_eq!(schema_objects(&conn), ["table:between", "table:p", "table:t"]);

    conn.execute_batch("BEGIN").expect("begin");
    conn.execute_batch(index_sql(TOKENIZE_WORDS, Some("2 3"))).expect("create");
    conn.execute_batch(r#"INSERT INTO "_t:fts"("_t:fts") VALUES ('rebuild')"#).expect("rebuild");
    conn.execute_batch("COMMIT").expect("the commit passes");
    assert!(intact(&conn));
    assert_eq!(found(&conn, r#"("cat")"#), ["b"]);
}

// ---- F12 ----

const EXISTS_FORM: &str = r#"EXISTS (SELECT 1 FROM "_t:fts" WHERE "_t:fts" MATCH ?1 AND rowid = r."_doc")"#;
const IN_FORM: &str = r#"r."_doc" IN (SELECT rowid FROM "_t:fts" WHERE "_t:fts" MATCH ?1)"#;

/// The count of the rows and the virtual-machine steps of the statement.
fn count_and_steps(conn: &Connection, sql: &str, values: &[&str]) -> (i64, i32) {
    let mut statement = conn.prepare(sql).expect("prepare");
    let count: i64 = statement.query_row(rusqlite::params_from_iter(values), |r| r.get(0)).expect("count");
    (count, statement.get_status(StatementStatus::VmStep))
}

#[test]
fn f12_exists_is_cheap_for_ids_and_in_is_cheap_for_all_rows() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    conn.execute_batch("BEGIN").expect("begin");
    {
        let mut statement = conn.prepare(r#"INSERT INTO "t"("id", "title", "body") VALUES (?1, ?2, 'some text')"#).expect("prepare");
        for i in 0..20_000 {
            let word = if i % 1000 == 0 { "rare" } else { "common" };
            statement.execute(params![format!("r{i:05}"), word]).expect("insert");
        }
    }
    conn.execute_batch("COMMIT").expect("commit");
    assert_eq!(found(&conn, r#"("rare")"#).len(), 20);

    // Allowed text built from a variable: the statements join the condition forms that the search engine generates; the
    // plan of those forms is what this test measures.
    let ids = r#"r."id" IN (?2, ?3, ?4)"#;
    let three = [r#"("common")"#, "r00001", "r00002", "r00003"];
    let (exists_count, exists_steps) =
        count_and_steps(&conn, &format!(r#"SELECT count(*) FROM "t" AS r WHERE {ids} AND {EXISTS_FORM}"#), &three);
    let (in_count, in_steps) = count_and_steps(&conn, &format!(r#"SELECT count(*) FROM "t" AS r WHERE {ids} AND {IN_FORM}"#), &three);
    println!("F12: 3 ids, a word in 19 980 rows: EXISTS {exists_steps} steps, IN {in_steps} steps");
    assert_eq!((exists_count, in_count), (3, 3));
    assert!(i64::from(exists_steps) * 100 < i64::from(in_steps), "EXISTS {exists_steps}, IN {in_steps}");

    let rare = [r#"("rare")"#];
    let (exists_count, exists_steps) = count_and_steps(&conn, &format!(r#"SELECT count(*) FROM "t" AS r WHERE {EXISTS_FORM}"#), &rare);
    let (in_count, in_steps) = count_and_steps(&conn, &format!(r#"SELECT count(*) FROM "t" AS r WHERE {IN_FORM}"#), &rare);
    println!("F12: all rows, a word in 20 rows: IN {in_steps} steps, EXISTS {exists_steps} steps");
    assert_eq!((exists_count, in_count), (20, 20));
    assert!(i64::from(in_steps) * 100 < i64::from(exists_steps), "IN {in_steps}, EXISTS {exists_steps}");
}

// ---- F13 ----

const DERIVED: &str = r#"(SELECT m.*, (CASE WHEN 1 THEN m."title" ELSE NULL END) AS "__m_title" FROM "t" AS m) AS r"#;

#[test]
fn f13_both_forms_are_0_or_1_and_work_over_a_derived_table() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    insert(&conn, "hit", Some("red fox"), None);
    insert(&conn, "miss", Some("blue cat"), Some("sleeps"));
    insert(&conn, "null", None, None);
    for source in [r#""t" AS r"#, DERIVED] {
        for form in [EXISTS_FORM, IN_FORM] {
            let sql = format!(r#"SELECT typeof({form}) || ':' || ({form}) FROM {source} WHERE r."id" = ?2"#);
            let value = |id: &str| -> String { conn.query_row(&sql, [r#"("fox")"#, id], |r| r.get(0)).expect("value") };
            assert_eq!(value("hit"), "integer:1", "{source} {form}");
            assert_eq!(value("miss"), "integer:0", "{source} {form}");
            assert_eq!(value("null"), "integer:0", "{source} {form}");
            // Beside a rule: the match is one more condition of the WHERE.
            let sql = format!(r#"SELECT r."id" FROM {source} WHERE (r."title" IS NOT NULL) AND ({form}) ORDER BY r."id""#);
            let mut statement = conn.prepare(&sql).expect("prepare");
            let ids: Vec<String> =
                statement.query_map([r#"("fox" OR "cat")"#], |r| r.get(0)).expect("query").collect::<Result<_, _>>().expect("rows");
            assert_eq!(ids, ["hit", "miss"], "{source} {form}");
        }
    }
}

// ---- F14 ----

#[test]
fn f14_a_quoted_string_is_one_phrase() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    insert(&conn, "and", Some("this AND that"), None);
    insert(&conn, "near", Some("NEAR the fox"), None);
    insert(&conn, "say", Some(r#"they say "hi" to me"#), None);
    insert(&conn, "fox", Some("a fox"), None);
    assert_eq!(found(&conn, r#""AND""#), ["and"]);
    assert_eq!(found(&conn, r#""NEAR""#), ["near"]);
    assert_eq!(found(&conn, r#""say ""hi""""#), ["say"]);
    assert_eq!(found(&conn, r#""fo"*"#), ["fox", "near"]);
    // Without the quotes the same words are operators: the quotes are what makes them terms.
    assert!(matches(&conn, "this AND").is_err(), "a bare AND is an operator");

    let nul = matches(&conn, "\"fo\u{0}x\"").expect_err("a NUL fails");
    assert!(nul.to_string().contains("unterminated string"), "{nul}");
    let empty = matches(&conn, "").expect_err("an empty text fails");
    println!("F14: a NUL: {nul}; an empty text: {empty}");
}

// ---- F15 ----

#[test]
fn f15_a_string_with_no_token() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    insert(&conn, "a", Some("the fox jumps"), None);
    insert(&conn, "b", Some("a dog"), None);
    assert_eq!(found(&conn, r#"("fox" "!!!")"#), ["a"]);
    assert_eq!(found(&conn, r#"("fox" OR "!!!")"#), ["a"]);
    assert!(found(&conn, r#"("!!!")"#).is_empty());
    assert!(found(&conn, r#"("!!!" "???")"#).is_empty());
    assert_eq!(found(&conn, r#"(("fox") NOT ("!!!"))"#), ["a"]);
    assert!(found(&conn, r#"("fox" AND "!!!")"#).is_empty());
}

// ---- F16 ----

#[test]
fn f16_a_column_filter_restricts_the_whole_expression() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    insert(&conn, "1", Some("a bee"), None);
    insert(&conn, "2", Some("a"), Some("bee"));
    insert(&conn, "3", Some("a bee c"), None);
    insert(&conn, "4", Some("a bee"), Some("c d"));
    insert(&conn, "5", None, Some("a bee"));
    insert(&conn, "6", Some("a bee d"), None);
    assert_eq!(found(&conn, r#"{"title"} : (("a" "b"*) NOT ("c" OR "d"))"#), ["1", "4"]);
    // Without the filter, the NOT and the terms read every column.
    assert_eq!(found(&conn, r#"(("a" "b"*) NOT ("c" OR "d"))"#), ["1", "2", "5"]);
    assert_eq!(found(&conn, r#"{"title" "body"} : (("a" "b"*) NOT ("c" OR "d"))"#), ["1", "2", "5"]);
}

// ---- F17 ----

#[test]
fn f17_snippet_in_a_scalar_subquery() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    insert(&conn, "hit", Some("quick fox"), Some("the fox runs far"));
    insert(&conn, "other", Some("fox here"), Some("nothing to see"));
    insert(&conn, "null", Some("fox"), None);
    let sql = r#"SELECT (SELECT snippet("_t:fts", 1, char(1), char(2), '…', ?3) FROM "_t:fts" WHERE "_t:fts" MATCH ?1 AND rowid = r."_doc")
                 FROM "t" AS r WHERE r."id" = ?2"#;
    let snippet = |id: &str| -> Option<String> { conn.query_row(sql, params![r#"("fox")"#, id, 64], |r| r.get(0)).expect("snippet") };
    assert_eq!(snippet("hit").as_deref(), Some("the \u{1}fox\u{2} runs far"));
    assert_eq!(snippet("other").as_deref(), Some("nothing to see"), "no mark for a column with no match");
    assert_eq!(snippet("null"), None, "NULL for a NULL column");
}

// ---- F19 ----

#[test]
fn f19_unicode61_folds_case_and_diacritics() {
    let words = fts_db(TOKENIZE_WORDS, None);
    let english = fts_db(TOKENIZE_ENGLISH, None);
    for conn in [&words, &english] {
        insert(conn, "diacritics", Some("Ünïcödé"), None);
        insert(conn, "sharp", Some("Straße"), None);
        insert(conn, "tokyo", Some("東京都に住んでいます"), None);
        insert(conn, "foxes", Some("foxes"), None);
    }
    assert_eq!(found(&words, r#"("unicode")"#), ["diacritics"]);
    assert_eq!(found(&words, r#"("UNICODE")"#), ["diacritics"]);
    assert_eq!(found(&words, r#"("strasse")"#), Vec::<String>::new(), "ß is not mapped to ss");
    assert_eq!(found(&words, r#"("ss")"#), Vec::<String>::new());
    assert_eq!(found(&words, r#"("STRAßE")"#), ["sharp"]);
    assert_eq!(found(&words, r#"("東京")"#), Vec::<String>::new(), "a run of CJK characters is one token");
    assert_eq!(found(&words, r#"("東京都に住んでいます")"#), ["tokyo"]);
    assert_eq!(found(&words, r#"("fox")"#), Vec::<String>::new());
    assert_eq!(found(&english, r#"("fox")"#), ["foxes"], "porter stems foxes to fox");
    assert_eq!(found(&english, r#"("unicode")"#), ["diacritics"]);
}

// ---- F20 ----

#[test]
fn f20_trigram_finds_a_substring_of_three_characters() {
    let conn = fts_db(TOKENIZE_TRIGRAM, None);
    insert(&conn, "tokyo", Some("東京都に住んでいます"), None);
    insert(&conn, "fox", Some("the fox jumps"), None);
    insert(&conn, "unicode", Some("Unicode text"), None);
    assert_eq!(found(&conn, r#"("東京都")"#), ["tokyo"]);
    assert_eq!(found(&conn, r#"("ox j")"#), ["fox"]);
    assert_eq!(found(&conn, r#"("Ünï")"#), ["unicode"]);
    assert_eq!(found(&conn, r#"("東京")"#), Vec::<String>::new(), "fewer than 3 characters match no row");
}

// ---- F21 ----

#[test]
fn f21_a_read_only_connection_reads_the_index_and_a_colon_is_valid_in_the_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("fts.db");
    let writer = ferrobase_data::connection::open(&path).expect("open");
    let mode: String = writer.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0)).expect("wal");
    assert_eq!(mode, "wal");
    setup(&writer, TOKENIZE_WORDS, Some("2 3"));
    insert(&writer, "a", Some("red fox"), None);

    // The reader as `open_reader` opens it: read-write flags, then `query_only`.
    let reader = ferrobase_data::connection::open(&path).expect("open");
    reader.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = ON;").expect("query_only");
    assert_eq!(int(&reader, "PRAGMA query_only"), 1);
    assert_eq!(found(&reader, r#"("fox")"#), ["a"]);
    insert(&writer, "b", Some("grey fox"), None);
    assert_eq!(found(&reader, r#"("fox")"#), ["a", "b"], "the reader sees the next commit");
    assert!(reader.execute(r#"INSERT INTO "t"("id") VALUES ('c')"#, []).is_err(), "the reader cannot write");

    let shadow = strings(&writer, r#"SELECT name FROM sqlite_schema WHERE name LIKE '\_t:fts%' ESCAPE '\' ORDER BY name"#);
    assert_eq!(shadow, ["_t:fts", "_t:fts_ad", "_t:fts_ai", "_t:fts_au", "_t:fts_config", "_t:fts_data", "_t:fts_docsize", "_t:fts_idx"]);
}

// ---- F23 (plan) ----

/// One action as the authorizer sees it: the kind, the object (`table(column)` for a read or an update), and
/// ` by <trigger>` when a trigger runs it. Each kind of action is named, so the record is complete.
fn auth_text(context: &AuthContext<'_>) -> String {
    let action = match context.action {
        AuthAction::Insert { table_name } => format!("Insert {table_name}"),
        AuthAction::Delete { table_name } => format!("Delete {table_name}"),
        AuthAction::Update { table_name, column_name } => format!("Update {table_name}({column_name})"),
        AuthAction::Read { table_name, column_name } => format!("Read {table_name}({column_name})"),
        AuthAction::Select => "Select".to_string(),
        AuthAction::Function { function_name } => format!("Function {function_name}"),
        AuthAction::Recursive => "Recursive".to_string(),
        ref other => format!("{other:?}"),
    };
    match context.accessor {
        Some(trigger) => format!("{action} by {trigger}"),
        None => action,
    }
}

/// Installs an authorizer that permits everything and records each action (`auth_text`).
fn record_auth(conn: &Connection) -> Arc<Mutex<Vec<String>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    conn.authorizer(Some(move |context: AuthContext<'_>| {
        sink.lock().expect("lock").push(auth_text(&context));
        Authorization::Allow
    }));
    seen
}

/// Runs `sql` and gives the actions that the authorizer saw for it.
fn authorized(conn: &Connection, seen: &Arc<Mutex<Vec<String>>>, sql: &str) -> Vec<String> {
    seen.lock().expect("lock").clear();
    conn.execute_batch(sql).expect("statement");
    std::mem::take(&mut *seen.lock().expect("lock"))
}

/// The actions of FTS5's own statements: top-level (no trigger) actions on a shadow table.
fn own(actions: &[String]) -> Vec<String> {
    let mut own: Vec<String> = actions.iter().filter(|a| a.contains(" _t:fts_") && !a.contains(" by ")).cloned().collect();
    own.sort();
    own.dedup();
    own
}

const SEARCH_WITH_SNIPPET: &str = r#"SELECT snippet("_t:fts", 0, char(1), char(2), '…', 8) FROM "_t:fts" WHERE "_t:fts" MATCH 'fox'"#;

/// What FTS5's own statements show at top level when it prepares them.
const OWN_INSERT: [&str; 3] = ["Insert _t:fts_data", "Insert _t:fts_docsize", "Insert _t:fts_idx"];
const OWN_FIRST_INSERT: [&str; 5] =
    ["Insert _t:fts_data", "Insert _t:fts_docsize", "Insert _t:fts_idx", "Read _t:fts_config(k)", "Read _t:fts_config(v)"];
const OWN_UPDATE: [&str; 2] = ["Delete _t:fts_docsize", "Read _t:fts_docsize(id)"];
const OWN_SEARCH: [&str; 5] =
    ["Read _t:fts_docsize(id)", "Read _t:fts_docsize(sz)", "Read _t:fts_idx(pgno)", "Read _t:fts_idx(segid)", "Read _t:fts_idx(term)"];

/// FTS5 prepares its own statements on the shadow tables, and on the content table for `snippet()`, on the
/// same connection. The authorizer sees them as top-level SQL (no accessor) each time FTS5 prepares them: the
/// first use on a connection, the first use after any DDL on the connection, and the first use after the
/// authorizer is installed again (`sqlite3_set_authorizer` expires every prepared statement). Between these,
/// FTS5 reuses them and the authorizer sees none.
#[test]
fn f23_what_the_authorizer_sees_for_a_write_to_a_table_with_an_index() {
    let conn = fts_db(TOKENIZE_WORDS, Some("2 3"));
    let seen = record_auth(&conn);
    let cases: [(&str, &str, &[&str], &[&str]); 8] = [
        ("first insert", r#"INSERT INTO "t"("id", "title") VALUES ('a', 'red fox')"#, &["_t:fts_ai"], &OWN_FIRST_INSERT),
        ("second insert", r#"INSERT INTO "t"("id", "title") VALUES ('b', 'blue fox')"#, &["_t:fts_ai"], &[]),
        ("first update", r#"UPDATE "t" SET "title" = 'red cat' WHERE "id" = 'a'"#, &["_t:fts_au"], &OWN_UPDATE),
        ("second update", r#"UPDATE "t" SET "title" = 'red owl' WHERE "id" = 'a'"#, &["_t:fts_au"], &[]),
        ("first delete", r#"DELETE FROM "t" WHERE "id" = 'b'"#, &["_t:fts_ad"], &[]),
        ("replace", r#"INSERT OR REPLACE INTO "t"("id", "title") VALUES ('a', 'blue owl')"#, &["_t:fts_ad", "_t:fts_ai"], &[]),
        (
            "insert after DDL",
            r#"CREATE TABLE "zz"("x"); INSERT INTO "t"("id", "title") VALUES ('b', 'blue fox')"#,
            &["_t:fts_ai"],
            &OWN_INSERT,
        ),
        ("insert after more writes", r#"INSERT INTO "t"("id", "title") VALUES ('c', 'green fox')"#, &["_t:fts_ai"], &[]),
    ];
    for (case, sql, triggers, expected) in cases {
        let actions = authorized(&conn, &seen, sql);
        println!("F23: {case}: {actions:?}");
        for trigger in triggers {
            assert!(actions.contains(&format!("Insert _t:fts by {trigger}")), "{case}: an Insert on _t:fts by {trigger}: {actions:?}");
        }
        assert_eq!(own(&actions), expected, "{case}: {actions:?}");
    }

    let actions = authorized(&conn, &seen, SEARCH_WITH_SNIPPET);
    println!("F23: search with snippet: {actions:?}");
    assert_eq!(own(&actions), OWN_SEARCH);
    for action in ["Select", "Function match", "Function snippet", "Function char", "Read t(_doc)", "Read t(title)", "Read t(body)"] {
        assert!(actions.iter().any(|a| a == action), "search: {action}: {actions:?}");
    }
    let actions = authorized(&conn, &seen, SEARCH_WITH_SNIPPET);
    assert!(own(&actions).is_empty(), "second search: {actions:?}");
    assert!(!actions.iter().any(|a| a.starts_with("Read t(")), "second search: the content statement is reused: {actions:?}");

    // A connection that wrote before the authorizer came: the next write shows the statements again, but not
    // the reads of `_t:fts_config`, which FTS5 read at its first use.
    let seen = record_auth(&conn);
    let actions = authorized(&conn, &seen, r#"INSERT INTO "t"("id", "title") VALUES ('d', 'grey fox')"#);
    println!("F23: insert after the authorizer is installed again: {actions:?}");
    assert_eq!(own(&actions), OWN_INSERT);
    assert!(intact(&conn));
}

/// An authorizer that refuses top-level access to every table whose name starts with `_` refuses FTS5's own
/// statements: the first insert into `t` fails with `SQLITE_AUTH`.
#[test]
fn f23_an_authorizer_that_refuses_top_level_access_to_underscore_tables_refuses_the_first_insert() {
    let conn = fts_db(TOKENIZE_WORDS, Some("2 3"));
    conn.authorizer(Some(|context: AuthContext<'_>| {
        let table = match context.action {
            AuthAction::Insert { table_name } | AuthAction::Delete { table_name } => Some(table_name),
            AuthAction::Update { table_name, .. } | AuthAction::Read { table_name, .. } => Some(table_name),
            _ => None,
        };
        if context.accessor.is_none() && table.is_some_and(|name| name.starts_with('_')) {
            Authorization::Deny
        } else {
            Authorization::Allow
        }
    }));
    let error = conn.execute(r#"INSERT INTO "t"("id", "title") VALUES ('a', 'red fox')"#, []).expect_err("the insert is refused");
    println!("F23: refused: {error}");
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => {
            assert_eq!(failure.code, rusqlite::ErrorCode::AuthorizationForStatementDenied, "{failure:?}");
        }
        other => panic!("another error: {other:?}"),
    }
    assert_eq!(int(&conn, r#"SELECT count(*) FROM "t""#), 0);
}

// ---- F24 (plan) ----

#[test]
fn f24_replace_reports_a_delete_and_an_insert_to_the_preupdate_hook() {
    let conn = fts_db(TOKENIZE_WORDS, None);
    insert(&conn, "a", Some("old words"), None);
    let before = int(&conn, r#"SELECT "_doc" FROM "t" WHERE "id" = 'a'"#);
    let events = record(&conn);
    conn.execute(REPLACE_A, []).expect("replace");
    let on_t: Vec<_> = taken(&events).into_iter().filter(|e| e.starts_with("t:")).collect();
    assert_eq!(on_t, ["t:delete", "t:insert"]);
    let after = int(&conn, r#"SELECT "_doc" FROM "t" WHERE "id" = 'a'"#);
    assert_ne!(after, before, "the new row has another _doc");
    assert!(intact(&conn));

    // For the record: what the hook sees with the pragma off.
    let conn = fts_db(TOKENIZE_WORDS, None);
    conn.execute_batch("PRAGMA recursive_triggers = OFF").expect("pragma");
    insert(&conn, "a", Some("old words"), None);
    let events = record(&conn);
    conn.execute(REPLACE_A, []).expect("replace");
    let on_t: Vec<_> = taken(&events).into_iter().filter(|e| e.starts_with("t:")).collect();
    println!("F24: with recursive_triggers off the hook sees {on_t:?}");
}

// ---- F25 (plan) ----

#[test]
fn f25_a_trigram_term_of_fewer_than_three_characters() {
    let conn = fts_db(TOKENIZE_TRIGRAM, None);
    insert(&conn, "a", Some("the fox jumps"), None);
    // Alone, a short term matches nothing, also when the row holds it.
    assert!(found(&conn, r#"("ox")"#).is_empty());
    // Beside other terms it is ignored: `zz` is not in the row, `zzz` (3 characters) is a real term.
    assert_eq!(found(&conn, r#"("fox" "zz")"#), ["a"]);
    assert!(found(&conn, r#"("fox" "zzz")"#).is_empty());
    assert_eq!(found(&conn, r#"("fox" OR "zz")"#), ["a"]);
    // After NOT it excludes nothing: the row holds `ox`, and it stays.
    assert_eq!(found(&conn, r#"(("fox") NOT ("ox"))"#), ["a"]);
    assert!(found(&conn, r#"(("fox") NOT ("fox"))"#).is_empty(), "a term of 3 characters after NOT excludes");
}
