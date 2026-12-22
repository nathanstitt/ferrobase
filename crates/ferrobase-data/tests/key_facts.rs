//! Facts for key subscriptions (Part B, spec section 17 item 3): the plan that SQLite makes for the read of
//! "the rows whose `<field>` is one of these values", given as one bound JSON array:
//! `r."<f>" IN (SELECT value FROM json_each(?))`.
//!
//! The statement is the statement of a snapshot read today (`select_statement` in `database.rs`): the
//! columns and `_version` of the table aliased `r`, `WHERE (<read rule>) AND (<filter>)`, `ORDER BY r."id"
//! COLLATE BINARY ASC`, `LIMIT ?`. The read rule's SQL comes from `RowRule::to_sql`. Each test asserts what
//! SQLite does today: a SQLite upgrade that changes the plan fails here.
use ferrobase_data::{CollectionName, PackageName, RowRule, Scalar, Schema, User, test_id};
use rusqlite::Connection;

use crate::support;

/// `notes` has a pure read rule (public, or mine) and a relation `author` with an index. `comments` is
/// dependent: a comment is readable when its note is public (`_exists` on `notes`).
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "authors": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "private": { "type": "bool", "required": true },
                "owner": { "type": "text", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["author"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": true },
                "body": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "notes", "_on": { "id": { "_field": "note" }, "private": false } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

const NOTES: usize = 20_000;
const AUTHORS: usize = 2_000;

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::parse("k").unwrap(), SCHEMA).unwrap();
    schema.validate().unwrap();
    schema
}

fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("k/{short}")).unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

/// A file database with the schema's tables, the two declared indexes (their names are not part of the
/// fact), `NOTES` notes over `AUTHORS` authors and one comment for each note.
fn fixture() -> (tempfile::TempDir, Schema, Connection) {
    let schema = schema();
    let dir = ferrobase_testlog::private_tempdir();
    let conn = ferrobase_data::connection::open(dir.path().join("keys.db")).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    conn.execute_batch(&support::ddl(&schema)).unwrap();
    conn.execute_batch(
        "CREATE INDEX \"k_notes_author\" ON \"k_notes\" (\"author\");
         CREATE INDEX \"k_comments_note\" ON \"k_comments\" (\"note\");",
    )
    .unwrap();
    conn.execute_batch("BEGIN").unwrap();
    for a in 0..AUTHORS {
        conn.execute("INSERT INTO k_authors (id, name) VALUES (?1, 'a')", [test_id(&format!("a{a}"))]).unwrap();
    }
    for n in 0..NOTES {
        let id = test_id(&format!("n{n}"));
        let private = i64::from(n % 3 == 0);
        let owner = if n % 2 == 0 { test_id("alice") } else { test_id("bob") };
        conn.execute(
            "INSERT INTO k_notes (id, title, private, owner, author) VALUES (?1, 't', ?2, ?3, ?4)",
            rusqlite::params![id, private, owner, test_id(&format!("a{}", n % AUTHORS))],
        )
        .unwrap();
        conn.execute("INSERT INTO k_comments (id, note, body) VALUES (?1, ?2, 'b')", [test_id(&format!("c{n}")), id]).unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    (dir, schema, conn)
}

/// The statement of a snapshot read of `collection` with the filter `r."<field>" IN (SELECT value FROM
/// json_each(?))`, and its bound values: the rule's values, the JSON array of `values`, the limit.
fn key_read(schema: &Schema, collection: &str, columns: &[&str], field: &str, values: &[String]) -> (String, Vec<Scalar>) {
    let collection = name(collection);
    let rule: &RowRule = schema.collections[&collection].rules.read.as_ref().unwrap();
    let (rule_sql, mut params) = rule.to_sql(schema, &collection, &alice());
    let columns: Vec<String> = columns.iter().map(|c| format!("r.\"{c}\"")).collect();
    // Allowed text built from a variable: the read rule is the SQL that the rule compiler under test generates, and the
    // statement is the shape of the product's own key read.
    let sql = format!(
        "SELECT {}, r.\"_version\" FROM \"{}\" AS r WHERE ({rule_sql}) AND (r.\"{field}\" IN (SELECT value FROM json_each(?))) ORDER BY r.\"id\" COLLATE BINARY ASC LIMIT ?",
        columns.join(", "),
        collection.table()
    );
    params.push(Scalar::Text(serde_json::to_string(values).unwrap()));
    params.push(Scalar::Int(10_001));
    (sql, params)
}

/// The detail column of `EXPLAIN QUERY PLAN`.
fn plan(conn: &Connection, sql: &str, params: &[Scalar]) -> Vec<String> {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    statement.query_map(rusqlite::params_from_iter(params.iter()), |row| row.get::<_, String>(3)).unwrap().map(Result::unwrap).collect()
}

fn count(conn: &Connection, sql: &str, params: &[Scalar]) -> usize {
    let mut statement = conn.prepare(sql).unwrap();
    statement.query_map(rusqlite::params_from_iter(params.iter()), |_| Ok(())).unwrap().count()
}

fn ids(prefix: &str, n: usize, modulo: usize) -> Vec<String> {
    (0..n).map(|i| test_id(&format!("{prefix}{}", i % modulo))).collect()
}

const SIZES: [usize; 3] = [1, 500, 10_000];

#[test]
fn keys_item3_an_in_json_each_on_id_searches_the_primary_key_index_for_1_500_and_10000_values() {
    let (_dir, schema, conn) = fixture();
    let columns = ["author", "owner", "private", "title"];
    for size in SIZES {
        let (sql, params) = key_read(&schema, "notes", &columns, "id", &ids("n", size, NOTES));
        let details = plan(&conn, &sql, &params);
        println!("notes by id, {size} values: {details:?}");
        // One search of the id index for each value of the list; the list is a subquery of json_each.
        assert_eq!(
            details,
            vec![
                "SEARCH r USING INDEX sqlite_autoindex_k_notes_1 (id=?)".to_string(),
                "LIST SUBQUERY 1".to_string(),
                "SCAN json_each VIRTUAL TABLE INDEX 1:".to_string(),
                "CREATE BLOOM FILTER".to_string(),
            ],
            "{size} values"
        );
        // The rule still applies: alice reads the public notes and her own (n % 3 != 0, or n even).
        let readable = (0..size.min(NOTES)).filter(|n| n % 3 != 0 || n % 2 == 0).count();
        assert_eq!(count(&conn, &sql, &params), readable, "{size} values");
    }
}

#[test]
fn keys_item3_an_in_json_each_on_an_indexed_relation_searches_its_index_for_1_500_and_10000_values() {
    let (_dir, schema, conn) = fixture();
    let columns = ["author", "owner", "private", "title"];
    for size in SIZES {
        // At most `AUTHORS` distinct values exist; a repeated value in the JSON array is read once by the
        // `IN` (it makes a set), so the plan and the rows are those of the distinct values.
        let (sql, params) = key_read(&schema, "notes", &columns, "author", &ids("a", size, AUTHORS));
        let details = plan(&conn, &sql, &params);
        println!("notes by author, {size} values: {details:?}");
        assert_eq!(
            details,
            vec![
                "SEARCH r USING INDEX k_notes_author (author=?)".to_string(),
                "LIST SUBQUERY 1".to_string(),
                "SCAN json_each VIRTUAL TABLE INDEX 1:".to_string(),
                "CREATE BLOOM FILTER".to_string(),
                "USE TEMP B-TREE FOR ORDER BY".to_string(),
            ],
            "{size} values"
        );
        let authors = size.min(AUTHORS);
        let readable = (0..NOTES).filter(|n| n % AUTHORS < authors && (n % 3 != 0 || n % 2 == 0)).count();
        // The statement's `LIMIT` is `MAX_SNAPSHOT_ROWS` + 1.
        assert_eq!(count(&conn, &sql, &params), readable.min(10_001), "{size} values");
    }
}

#[test]
fn keys_item3_an_in_json_each_on_a_dependent_collection_searches_the_relation_index_and_the_exists_by_primary_key() {
    let (_dir, schema, conn) = fixture();
    let columns = ["body", "note"];
    for size in SIZES {
        let (sql, params) = key_read(&schema, "comments", &columns, "note", &ids("n", size, NOTES));
        let details = plan(&conn, &sql, &params);
        println!("comments by note (dependent), {size} values: {details:?}");
        assert_eq!(
            details,
            vec![
                "SEARCH r USING INDEX k_comments_note (note=?)".to_string(),
                "LIST SUBQUERY 2".to_string(),
                "SCAN json_each VIRTUAL TABLE INDEX 1:".to_string(),
                "CREATE BLOOM FILTER".to_string(),
                "CORRELATED SCALAR SUBQUERY 1".to_string(),
                "SEARCH o0 USING INDEX sqlite_autoindex_k_notes_1 (id=?)".to_string(),
                "USE TEMP B-TREE FOR ORDER BY".to_string(),
            ],
            "{size} values"
        );
        // The `_exists` keeps the comments of public notes only (n % 3 != 0).
        let readable = (0..size.min(NOTES)).filter(|n| n % 3 != 0).count();
        assert_eq!(count(&conn, &sql, &params), readable, "{size} values");
    }
}

#[test]
fn keys_item3_the_plan_is_the_same_for_every_bound_list_also_after_analyze() {
    // The bundled SQLite has STAT4, which can plan a statement again for its bound values when the
    // database holds `sqlite_stat4`. No code of Ferrobase runs `ANALYZE` or `PRAGMA optimize` (crates/*/src at
    // e3882c4), so no such table exists, and the plan of one statement does not depend on the list. After an
    // `ANALYZE`, the plan for 10 000 values still searches the index.
    let (_dir, schema, conn) = fixture();
    let stat4: i64 =
        conn.query_row("SELECT count(*) FROM pragma_compile_options WHERE compile_options = 'ENABLE_STAT4'", [], |r| r.get(0)).unwrap();
    assert_eq!(stat4, 1, "the bundled SQLite is built with STAT4");
    let columns = ["author", "owner", "private", "title"];
    let (sql, mut params) = key_read(&schema, "notes", &columns, "author", &[]);
    let empty = plan(&conn, &sql, &params);
    let at = params.len() - 2;
    params[at] = Scalar::Text(serde_json::to_string(&ids("a", 10_000, AUTHORS)).unwrap());
    assert_eq!(plan(&conn, &sql, &params), empty);
    conn.execute_batch("ANALYZE").unwrap();
    let analyzed = plan(&conn, &sql, &params);
    println!("notes by author, 10000 values, after ANALYZE: {analyzed:?}");
    assert_eq!(analyzed, empty);
}
