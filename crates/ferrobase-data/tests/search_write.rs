//! The settings of the writer connection that a search index needs: `recursive_triggers` is on, also after a
//! `with_writer` closure that turned it off, so an `INSERT OR REPLACE` that removes a row runs the delete
//! trigger and the index stays equal to its rows (spec section 6.2, fact F4); and `SQLITE_DBCONFIG_DEFENSIVE`
//! is on, so raw SQL on the writer cannot write a shadow table of an index (spec section 21.3).
use ferrobase_data::search::{Analyzer, SearchIndex, WRITER_PRAGMAS, index_is_intact, rebuild_index};
use ferrobase_data::{Database, Options, Schema};
use rusqlite::config::DbConfig;
use tempfile::TempDir;

#[path = "support/fts_fixture.rs"]
mod fts_fixture;

use fts_fixture::{TOKENIZE_WORDS, index_sql};

/// The table `t` of the facts test, in the layout with `_doc`.
const TABLE: &str = r#"
    CREATE TABLE "t" ("id" TEXT NOT NULL UNIQUE, "title" TEXT, "body" TEXT,
        "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0, "_doc" INTEGER PRIMARY KEY) STRICT;
"#;

fn open() -> (TempDir, Database) {
    let dir = TempDir::new().expect("temporary directory");
    let db = Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open");
    (dir, db)
}

fn recursive_triggers(db: &Database) -> i64 {
    db.with_writer(|conn| conn.query_row("PRAGMA recursive_triggers", [], |r| r.get::<_, i64>(0)))
        .expect("the writer runs the closure")
        .expect("the pragma reads")
}

#[test]
fn the_writer_connection_has_recursive_triggers_on() {
    let (_dir, db) = open();
    assert_eq!(recursive_triggers(&db), 1);
}

#[test]
fn a_closure_that_turns_recursive_triggers_off_gets_them_back() {
    let (_dir, db) = open();
    let off = db
        .with_writer(|conn| {
            conn.execute_batch("PRAGMA recursive_triggers = OFF")?;
            conn.query_row("PRAGMA recursive_triggers", [], |r| r.get::<_, i64>(0))
        })
        .expect("the writer runs the closure")
        .expect("the pragma is set and reads");
    assert_eq!(off, 0, "the closure turned recursive triggers off");
    assert_eq!(recursive_triggers(&db), 1);
}

#[test]
fn a_replace_in_a_closure_keeps_an_index_equal() {
    let (_dir, db) = open();
    let (rows, intact) = db
        .with_writer(|conn| -> rusqlite::Result<(i64, rusqlite::Result<usize>)> {
            conn.execute_batch(TABLE)?;
            conn.execute_batch(&index_sql(TOKENIZE_WORDS, None))?;
            conn.execute(r#"INSERT INTO "t"("id", "title", "body") VALUES ('a', 'old words', NULL)"#, [])?;
            conn.execute(r#"INSERT OR REPLACE INTO "t"("id", "title", "body") VALUES ('a', 'new words', NULL)"#, [])?;
            let rows = conn.query_row(r#"SELECT count(*) FROM "t""#, [], |r| r.get(0))?;
            let intact = conn.execute(r#"INSERT INTO "_t:fts"("_t:fts", rank) VALUES ('integrity-check', 1)"#, []);
            Ok((rows, intact))
        })
        .expect("the writer runs the closure")
        .expect("the statements run");
    assert_eq!(rows, 1, "the replace removed the old row");
    assert!(intact.is_ok(), "integrity-check: {intact:?}");
}

/// The index with one row, made through the writer.
fn with_index(db: &Database) {
    db.with_writer(|conn| -> rusqlite::Result<()> {
        conn.execute_batch(TABLE)?;
        conn.execute_batch(&index_sql(TOKENIZE_WORDS, None))?;
        conn.execute(r#"INSERT INTO "t"("id", "title", "body") VALUES ('a', 'quick fox', NULL)"#, [])?;
        Ok(())
    })
    .expect("the writer runs the closure")
    .expect("the index is made");
}

fn defensive(db: &Database) -> bool {
    db.with_writer(|conn| conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE))
        .expect("the writer runs the closure")
        .expect("the setting reads")
}

/// The writer has `SQLITE_DBCONFIG_DEFENSIVE` (spec 21.3): only FTS5 writes the shadow tables of an index. Raw SQL
/// on the writer that writes, empties or drops one is refused, and FTS5's own writes through the triggers still run.
#[test]
fn a_raw_write_to_a_shadow_table_through_the_writer_is_refused() {
    let (_dir, db) = open();
    with_index(&db);
    let raw = [
        r#"INSERT INTO "_t:fts_data"("id", "block") VALUES (999, x'00')"#,
        r#"UPDATE "_t:fts_docsize" SET "sz" = NULL"#,
        r#"DELETE FROM "_t:fts_idx""#,
        r#"INSERT OR REPLACE INTO "_t:fts_config"("k", "v") VALUES ('version', 99)"#,
        r#"DROP TABLE "_t:fts_config""#,
    ];
    let results = db
        .with_writer(move |conn| raw.map(|sql| (sql, conn.execute_batch(sql).map_err(|error| error.to_string()))))
        .expect("the writer runs the closure");
    for (sql, result) in &results {
        let refused = result.as_ref().err().is_some_and(|message| message.contains("may not be"));
        assert!(refused, "{sql}: {result:?}");
    }
    let (rows, intact) = db
        .with_writer(|conn| -> rusqlite::Result<(i64, rusqlite::Result<usize>)> {
            conn.execute(r#"INSERT INTO "t"("id", "title", "body") VALUES ('b', 'lazy dog', NULL)"#, [])?;
            let rows = conn.query_row(r#"SELECT count(*) FROM "_t:fts" WHERE "_t:fts" MATCH 'fox OR dog'"#, [], |r| r.get(0))?;
            let intact = conn.execute(r#"INSERT INTO "_t:fts"("_t:fts", rank) VALUES ('integrity-check', 1)"#, []);
            Ok((rows, intact))
        })
        .expect("the writer runs the closure")
        .expect("the statements run");
    assert_eq!(rows, 2, "the triggers still write the index");
    assert!(intact.is_ok(), "integrity-check: {intact:?}");
}

#[test]
fn a_closure_that_turns_defensive_off_gets_it_back() {
    let (_dir, db) = open();
    assert!(defensive(&db));
    let off = db
        .with_writer(|conn| {
            conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, false)?;
            conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE)
        })
        .expect("the writer runs the closure")
        .expect("the setting changes and reads");
    assert!(!off, "the closure turned the setting off");
    assert!(defensive(&db));
}

/// `data reindex` drops and makes again the shadow tables (`IndexNames::reset`), which the writer refuses. It runs on
/// a connection of its own, which has no `SQLITE_DBCONFIG_DEFENSIVE`, so the repair still works.
#[test]
fn the_repair_runs_on_its_own_connection_and_not_on_the_writer() {
    let (dir, db) = open();
    with_index(&db);
    let index = SearchIndex { fields: vec!["title".to_owned(), "body".to_owned()], analyzer: Analyzer::Words, prefix_index: false };
    let on_writer = {
        let index = index.clone();
        db.with_writer(move |conn| rebuild_index(conn, "t", &index).map_err(|error| error.to_string()))
            .expect("the writer runs the closure")
    };
    assert!(on_writer.as_ref().is_err_and(|message| message.contains("may not be")), "{on_writer:?}");
    drop(db);
    let conn = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).expect("own connection");
    conn.execute_batch(WRITER_PRAGMAS).expect("the pragmas of a writer");
    rebuild_index(&conn, "t", &index).expect("the repair runs");
    assert!(index_is_intact(&conn, "t").expect("the check runs"));
    let rows: i64 =
        conn.query_row(r#"SELECT count(*) FROM "_t:fts" WHERE "_t:fts" MATCH 'fox'"#, [], |r| r.get(0)).expect("the search runs");
    assert_eq!(rows, 1);
}
