//! Raw SQL of server code (part 3a, spec section 6.5) on a collection with a search index (part 1d): the triggers of
//! the index run under the authorizer of raw SQL, so a raw insert, update and delete keep the index equal to its rows,
//! and the index finds the row. Raw SQL still cannot write the index itself.
#[path = "support/search_fixture.rs"]
mod search_fixture;
mod support;

use ferrobase_data::{Analyzer, Database, Durability, Options, Origin, SqlValue, test_id};
use search_fixture::{integrity, notes_schema, search_db};

fn origin() -> Origin {
    Origin { request_id: "raw".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

fn open() -> (tempfile::TempDir, Database) {
    search_db(notes_schema(Analyzer::Words), Options { durability: Durability::Off, ..Options::default() })
}

/// The ids of the rows whose text matches `query` in the index of `demo_notes`.
fn matching(db: &Database, query: &str) -> Vec<String> {
    let query = query.to_string();
    db.read_for_tests(move |conn| {
        let mut statement = conn.prepare(
            r#"SELECT n."id" FROM "demo_notes" AS n JOIN "_demo_notes:fts" AS f ON f.rowid = n."_doc"
               WHERE "_demo_notes:fts" MATCH ?1 ORDER BY n."id""#,
        )?;
        statement.query_map([query], |row| row.get(0))?.collect()
    })
    .expect("the index reads")
}

#[test]
fn raw_sql_of_server_code_keeps_the_search_index_of_a_collection() {
    let (_dir, db) = open();
    let id = test_id("n1");
    db.sql(
        origin(),
        r#"INSERT INTO "demo_notes" ("id", "title") VALUES (?, ?)"#,
        &[SqlValue::Text(id.clone()), SqlValue::Text("quick fox".into())],
    )
    .expect("a raw insert into an indexed collection");
    assert_eq!(matching(&db, "quick"), std::slice::from_ref(&id));
    db.sql(
        origin(),
        r#"UPDATE "demo_notes" SET "title" = ? WHERE "id" = ?"#,
        &[SqlValue::Text("slow dog".into()), SqlValue::Text(id.clone())],
    )
    .expect("a raw update of an indexed field");
    assert!(matching(&db, "quick").is_empty());
    assert_eq!(matching(&db, "slow"), std::slice::from_ref(&id));
    db.sql(origin(), r#"DELETE FROM "demo_notes" WHERE "id" = ?"#, &[SqlValue::Text(id)]).expect("a raw delete");
    assert!(matching(&db, "slow").is_empty());
    assert!(integrity(&db, "demo_notes"), "the index is equal to its rows");
}

#[test]
fn raw_sql_cannot_write_the_search_index_itself() {
    let (_dir, db) = open();
    let refused = db.sql(origin(), r#"INSERT INTO "_demo_notes:fts" ("_demo_notes:fts") VALUES ('delete-all')"#, &[]);
    let error = refused.expect_err("a write of the index table");
    assert_eq!(error.code, "forbidden_sql", "{}", error.message);
}
