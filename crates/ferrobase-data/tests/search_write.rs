//! The pragmas of the writer connection that a search index needs: `recursive_triggers` is on, also after a
//! `with_writer` closure that turned it off, so an `INSERT OR REPLACE` that removes a row runs the delete
//! trigger and the index stays equal to its rows (spec section 6.2, fact F4).
use ferrobase_data::{Database, Options, Schema};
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
