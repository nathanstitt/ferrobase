//! A read with SQL as a user (`user_read`, design sections 3, 5 and 6 of plan user-sql-read): the assembly of the pieces
//! of one statement and its prepare under the read layer of the authorizer. Only the tables of the fragments are read,
//! nothing writes, and every value is bound.
use std::{collections::BTreeSet, path::Path, sync::Arc};

use ferrobase_data::{
    CollectionName, Database, DbError, MAX_READ_PIECES, MAX_READ_TEXT_BYTES, MAX_READ_VALUES, Options, PackageAccess, PackageName, Piece,
    Schema, SqlRow, SqlScope, SqlValue, Statement, User, test_id, test_user,
};

use crate::{auth_fixture, support, timer::TestTimer};

/// `notes` (no rule), `mine` (the rows of the user; its field `books_notes` has the name of a table) and `wide` (60
/// fields of long names: a long fragment).
fn app() -> String {
    let wide: Vec<String> = (0..60).map(|n| format!(r#""f{n:02}_{}": {{ "type": "text", "required": false }}"#, "x".repeat(120))).collect();
    format!(
        r#"{{
    "formatVersion": 6,
    "collections": {{
        "notes": {{
            "fields": {{ "title": {{ "type": "text", "required": false }}, "n": {{ "type": "int", "required": false }} }},
            "indexes": [],
            "rules": {{ "read": {{}} }}
        }},
        "mine": {{
            "fields": {{ "owner": {{ "type": "text", "required": false }}, "body": {{ "type": "text", "required": false }},
                "books_notes": {{ "type": "text", "required": false }} }},
            "indexes": [],
            "rules": {{ "read": {{ "owner": {{ "_eq": {{ "_user": "id" }} }} }} }}
        }},
        "wide": {{ "fields": {{ {} }}, "indexes": [], "rules": {{ "read": {{}} }} }}
    }}
}}"#,
        wide.join(", ")
    )
}

fn books() -> PackageName {
    PackageName::parse("books").unwrap()
}

fn name(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn schema() -> Schema {
    Schema::from_compiled(&books(), &app()).unwrap()
}

/// The scope of code of `books`, with no peer.
fn scope() -> SqlScope {
    SqlScope { package: books(), access: Arc::new(PackageAccess::single(books())) }
}

fn user(short: &str) -> User {
    test_user(test_id(short), "member")
}

/// A database with the tables of `schema` and the rows `rows` (static SQL of the test).
fn open_with(dir: &Path, schema: Schema, rows: &'static str) -> Database {
    open_options(dir, schema, rows, Options::default())
}

fn open_options(dir: &Path, schema: Schema, rows: &'static str, options: Options) -> Database {
    let db = Database::open(&dir.join("data"), schema.clone(), options).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(rows))).unwrap().unwrap();
    db
}

fn open(dir: &Path) -> Database {
    open_with(dir, schema(), "")
}

fn text(part: &str) -> Piece {
    Piece::Text(part.to_string())
}

fn table(address: &str) -> Piece {
    Piece::Table(name(address))
}

fn read(db: &Database, pieces: &[Piece], values: &[SqlValue]) -> Result<Vec<SqlRow>, DbError> {
    db.read_once_for_tests(&user("u1"), &scope(), pieces, values)
}

/// Asserts that `result` is the refusal `code` with `reason`, and returns its message.
fn refused<T: std::fmt::Debug>(result: Result<T, DbError>, code: &str, reason: Option<&str>, what: &str) -> String {
    match result {
        Ok(found) => panic!("{what}: accepted, {found:?}"),
        Err(error) => {
            assert_eq!((error.code, error.reason.as_deref()), (code, reason), "{what}: {}", error.message);
            error.message
        }
    }
}

/// A statement built by hand that reads `tables`: it skips the scan and the assembly.
fn by_hand(text: &str, tables: &[&str]) -> Statement {
    Statement {
        text: text.to_string(),
        values: vec![],
        tables: tables.iter().map(|table| (*table).to_string()).collect(),
        collections: BTreeSet::new(),
    }
}

#[test]
fn each_write_form_is_refused_read_only() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    // (a) Through the pieces: the write pass of the scan (ruling 22). It runs before the name pass, which would refuse
    // the table name with `invalid_request`.
    let forms = [
        "INSERT INTO books_notes (title) VALUES (1)",
        "INSERT INTO books_notes (title) SELECT 1",
        "INSERT INTO books_notes (title) VALUES (1) RETURNING title",
        "INSERT OR REPLACE INTO books_notes (title) VALUES (1)",
        "REPLACE INTO books_notes (title) VALUES (1)",
        "UPDATE books_notes SET title = 1",
        "UPDATE OR REPLACE books_notes SET title = 1",
        "UPDATE books_notes SET title = m.body FROM books_mine AS m",
        "DELETE FROM books_notes",
        "DELETE FROM books_notes RETURNING title",
        "INSERT INTO books_notes (id) VALUES (1) ON CONFLICT DO UPDATE SET title = 2",
        "WITH v AS (SELECT 1) INSERT INTO books_notes (title) SELECT * FROM v",
        "WITH v AS (SELECT 1) UPDATE books_notes SET title = 1",
        "WITH v AS (SELECT 1) DELETE FROM books_notes",
    ];
    for form in forms {
        for written in [form.to_string(), form.to_lowercase()] {
            refused(read(&db, &[text(&written)], &[]), "forbidden_sql", Some("read_only"), &written);
        }
    }
    // (b) Past the scan: the read layer, with the target table among the tables of the statement.
    for form in [
        r#"INSERT INTO main."books_notes" ("id", "title") VALUES ('a', 'b')"#,
        r#"UPDATE main."books_notes" SET "title" = 'b'"#,
        r#"DELETE FROM main."books_notes""#,
    ] {
        let message = refused(db.prepare_statement_for_tests(by_hand(form, &["books_notes"])), "forbidden_sql", Some("read_only"), form);
        assert!(message.contains("cannot write the table"), "{form}: {message}");
    }
}

/// The statements that a read refuses, each with its code: the scan refuses a write word (`read_only`) and an internal
/// name; the read layer refuses the rest (no reason).
#[test]
fn each_other_form_is_refused_with_its_code() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let cases: [(&str, &str, Option<&str>); 22] = [
        ("PRAGMA user_version", "forbidden_sql", Some("read_only")),
        // The scan refuses the name of each virtual table module and each `pragma_` name (the guard of a READ with no
        // column); past the scan the read layer refuses a READ of their columns (`eponymous_virtual_tables_…`).
        ("SELECT * FROM pragma_table_info('x')", "invalid_request", None),
        ("SELECT * FROM dbstat", "invalid_request", None),
        ("ATTACH ':memory:' AS other", "forbidden_sql", Some("read_only")),
        ("DETACH other", "forbidden_sql", Some("read_only")),
        ("VACUUM", "forbidden_sql", Some("read_only")),
        ("VACUUM INTO 'f'", "forbidden_sql", Some("read_only")),
        ("CREATE TEMP TABLE t2 (a)", "forbidden_sql", Some("read_only")),
        ("CREATE TEMP VIEW v2 AS SELECT 1", "forbidden_sql", Some("read_only")),
        ("CREATE TEMP TRIGGER g AFTER INSERT ON t2 BEGIN SELECT 1; END", "forbidden_sql", Some("read_only")),
        ("BEGIN", "forbidden_sql", Some("read_only")),
        ("COMMIT", "forbidden_sql", Some("read_only")),
        ("ROLLBACK", "forbidden_sql", Some("read_only")),
        ("SAVEPOINT s", "forbidden_sql", Some("read_only")),
        ("RELEASE s", "forbidden_sql", Some("read_only")),
        ("ANALYZE", "forbidden_sql", Some("read_only")),
        ("REINDEX", "forbidden_sql", Some("read_only")),
        ("SELECT load_extension('x') AS a", "forbidden_sql", None),
        ("SELECT fts3_tokenizer('x') AS a", "forbidden_sql", None),
        ("SELECT sqlite_log('x', 'x') AS a", "invalid_request", None),
        ("SELECT 1 AS a; SELECT 2 AS b", "forbidden_sql", None),
        ("SELECT title FROM books_notes", "invalid_request", None),
    ];
    for (form, code, reason) in cases {
        refused(read(&db, &[text(form)], &[]), code, reason, form);
    }
    // Past the scan, a function off the list is refused by the read layer.
    let denied = ferrobase_data::DENIED_SQL_FUNCTIONS;
    assert!(denied.contains(&"sqlite_log"));
    refused(db.prepare_statement_for_tests(by_hand("SELECT sqlite_log(1, 'x') AS a", &[])), "forbidden_sql", None, "sqlite_log");
    let rows = read(&db, &[text("SELECT length(randomblob(4)) AS n")], &[]).unwrap();
    assert_eq!(rows[0]["n"], 4, "randomblob is on the list");
}

/// The eponymous virtual tables of SQLite: a `PRAGMA` table and `dbstat` are refused by the read layer itself, also past
/// the scan; `json_each` and `json_tree` are allowed.
#[test]
fn eponymous_virtual_tables_are_refused_except_json() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    for form in ["SELECT * FROM pragma_table_info('books_notes')", "SELECT * FROM dbstat", "SELECT name FROM pragma_table_list"] {
        let message = refused(db.prepare_statement_for_tests(by_hand(form, &["books_notes"])), "forbidden_sql", None, form);
        assert!(message.contains("cannot read"), "{form}: {message}");
    }
    db.prepare_statement_for_tests(by_hand("SELECT value FROM json_each('[1]')", &[])).unwrap();
    db.prepare_statement_for_tests(by_hand("SELECT key FROM json_tree('[1]')", &[])).unwrap();
}

/// `count(*)` over a CTE works: SQLite asks for a `READ` of the CTE name with no column and no database, and the layer
/// allows that `READ` for a name that is not a table or view of the schema.
#[test]
fn count_over_a_cte_works() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_with(dir.path(), schema(), "INSERT INTO books_notes (id, title) VALUES ('n1', 'a'), ('n2', 'b');");
    let pieces = [text("WITH c AS (SELECT id FROM"), table("books/notes"), text("AS n) SELECT count(*) AS k FROM c")];
    let rows = read(&db, &pieces, &[]).unwrap();
    assert_eq!(rows[0]["k"], serde_json::json!(2));
    let pieces = [text("SELECT count(*) AS k FROM json_each("), Piece::Value(0), text(")")];
    assert_eq!(read(&db, &pieces, &[SqlValue::Text("[1,2,3]".into())]).unwrap()[0]["k"], serde_json::json!(3));
}

/// The scan is the guard of a `READ` with no column: no word, quoted name or whole string names a virtual table module
/// (other than `json_each` and `json_tree`) or a `pragma_` table.
#[test]
fn a_virtual_table_name_is_refused_by_the_scan() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    for form in [
        "SELECT count(*) AS k FROM dbstat",
        "SELECT count(*) AS k FROM pragma_table_info('x')",
        r#"SELECT count(*) AS k FROM "dbstat""#,
        "SELECT count(*) AS k FROM 'dbstat'",
        "SELECT count(*) AS k FROM [fts5vocab]",
        "SELECT count(*) AS k FROM 'pragma_module_list'",
        "SELECT (WITH dbstat AS (SELECT 1) SELECT 1) AS a, (SELECT count(*) FROM dbstat) AS b",
        // The schema tables of SQLite are not rows of `sqlite_schema`: the `sqlite_` prefix refuses them.
        "SELECT count(*) AS k FROM 'sqlite_master'",
        "SELECT count(*) AS k FROM main.'sqlite_schema'",
        r#"SELECT count(*) AS k FROM "sqlite_temp_master""#,
        "SELECT count(*) AS k FROM sqlite_temp_schema",
    ] {
        refused(read(&db, &[text(form)], &[]), "invalid_request", None, form);
    }
}

/// A `READ` with no column of a table of the schema still needs a fragment of the statement that holds the table.
#[test]
fn count_of_a_schema_table_that_no_fragment_holds_is_refused_by_the_layer() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    for form in ["SELECT count(*) AS k FROM books_notes", "SELECT count(*) AS k FROM main.books_notes"] {
        let message = refused(db.prepare_statement_for_tests(by_hand(form, &["books_mine"])), "forbidden_sql", None, form);
        assert!(message.contains("cannot read"), "{form}: {message}");
    }
    db.prepare_statement_for_tests(by_hand("SELECT count(*) AS k FROM main.books_notes", &["books_notes"])).unwrap();
}

/// Past the scan, the layer refuses a `READ` with no column of a name that starts with `sqlite_`: the schema tables of
/// SQLite are not rows of `sqlite_schema`, so the schema check alone would let them through.
#[test]
fn count_of_an_internal_schema_table_is_refused_by_the_layer() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    for form in [
        "SELECT count(*) AS k FROM 'sqlite_master'",
        "SELECT count(*) AS k FROM main.'sqlite_schema'",
        "SELECT count(*) AS k FROM sqlite_temp_master",
        "SELECT count(*) AS k FROM temp.sqlite_temp_schema",
    ] {
        let message = refused(db.prepare_statement_for_tests(by_hand(form, &["books_notes"])), "forbidden_sql", None, form);
        assert!(message.contains("cannot read"), "{form}: {message}");
    }
}

#[test]
fn a_direct_table_name_is_refused_with_its_word_piece_and_position() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let message = refused(read(&db, &[text("SELECT title FROM books_notes")], &[]), "invalid_request", None, "direct");
    assert!(message.contains("\"books_notes\"") && message.contains("piece 0") && message.contains("byte 18"), "{message}");
    // A later text piece (as the separator of `read.join`) goes through the scan too; the message names its index in the
    // piece list, not among the text pieces.
    let pieces = [text("SELECT "), Piece::Value(0), text(" AS a UNION ALL SELECT n FROM books_notes")];
    let message = refused(read(&db, &pieces, &[SqlValue::Int(1)]), "invalid_request", None, "later piece");
    assert!(message.contains("piece 2") && message.contains("byte 30"), "{message}");
}

/// A statement that reads a table that no fragment of it holds is refused by the read layer, also when the text never
/// went through the scan.
#[test]
fn a_table_that_no_fragment_holds_is_refused_by_the_layer() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let trick = r#"SELECT "title" FROM main."books_notes""#;
    let message = refused(db.prepare_statement_for_tests(by_hand(trick, &["books_mine"])), "forbidden_sql", None, "trick");
    assert!(message.contains("books_notes"), "{message}");
    db.prepare_statement_for_tests(by_hand(trick, &["books_notes"])).unwrap();
}

#[test]
fn a_private_auth_table_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = auth_fixture::open(dir.path(), true);
    let demo = PackageName::parse("demo").unwrap();
    let scope = SqlScope { package: demo.clone(), access: Arc::new(PackageAccess::single(demo)) };
    let result = db.read_once_for_tests(&user("u1"), &scope, &[text("SELECT * FROM _secrets")], &[]);
    let message = refused(result, "invalid_request", None, "_secrets");
    assert!(message.contains("_secrets"), "{message}");
}

#[test]
fn the_sizes_of_a_statement_are_bounded() {
    let dir = ferrobase_testlog::private_tempdir();
    // A held timer: the test is of sizes, and the time limit of a read must not end it on a loaded machine.
    let options = Options { hook_timer: Arc::new(TestTimer::default()), ..Options::default() };
    let db = open_options(dir.path(), schema(), "", options);
    // The text pieces together: at most 512 KiB.
    let head = "SELECT 1 AS a";
    let long = format!("{head}{}", " ".repeat(MAX_READ_TEXT_BYTES + 1 - head.len()));
    refused(read(&db, &[text(&long)], &[]), "invalid_request", None, "text");
    let fits = format!("{head}{}", " ".repeat(MAX_READ_TEXT_BYTES - head.len()));
    assert_eq!(read(&db, &[text(&fits)], &[]).unwrap().len(), 1);
    // A text under 512 KiB whose made statement passes 2 MiB: many uses of one fragment.
    let (fragment, _) = db.fragment_for_tests(&user("u1"), &name("books/notes")).unwrap();
    let uses = 2 * 1_048_576 / fragment.len() + 2;
    let mut pieces = vec![text("SELECT 1 AS a FROM "), table("books/notes")];
    for _ in 1..uses {
        pieces.push(text(","));
        pieces.push(table("books/notes"));
    }
    let message = refused(read(&db, &pieces, &[]), "forbidden_sql", None, "made statement");
    assert!(message.contains("longer than 2097152 bytes"), "{message}");
    // The assembly stops as soon as the text passes 2 MiB: a piece list (at the piece limit) whose fragments would make
    // hundreds of MB is refused while it is made, not after.
    let (wide, _) = db.fragment_for_tests(&user("u1"), &name("books/wide")).unwrap();
    let mut pieces = vec![text("SELECT 1 AS a FROM "), table("books/wide")];
    while pieces.len() < MAX_READ_PIECES {
        pieces.push(text(","));
        pieces.push(table("books/wide"));
    }
    pieces.truncate(MAX_READ_PIECES);
    let tables = pieces.iter().filter(|piece| matches!(piece, Piece::Table(_))).count();
    assert!(tables * wide.len() > 400_000_000, "{} bytes", tables * wide.len());
    let message = refused(read(&db, &pieces, &[]), "forbidden_sql", None, "wide");
    assert!(message.contains("longer than 2097152 bytes while it is made"), "{message}");
    // The pieces of one statement: at most 65,536.
    let mut pieces = vec![text("SELECT 1 AS a")];
    pieces.resize(MAX_READ_PIECES + 1, text(""));
    refused(read(&db, &pieces, &[]), "invalid_request", None, "pieces");
    pieces.truncate(MAX_READ_PIECES);
    assert_eq!(read(&db, &pieces, &[]).unwrap().len(), 1);
    // Values: at most 32,766, the values of the fragments included.
    let values = |count: usize| -> (Vec<Piece>, Vec<SqlValue>) {
        let mut pieces = vec![text("SELECT 1 AS a WHERE 1 NOT IN (")];
        for index in 0..count {
            if index > 0 {
                pieces.push(text(","));
            }
            pieces.push(Piece::Value(index));
        }
        pieces.push(text(")"));
        (pieces, (0..count).map(|index| SqlValue::Int(i64::try_from(index).unwrap() + 2)).collect())
    };
    let (pieces, bound) = values(MAX_READ_VALUES + 1);
    let message = refused(read(&db, &pieces, &bound), "forbidden_sql", None, "values");
    assert!(message.contains("more than 32766 values"), "{message}");
    let (pieces, bound) = values(MAX_READ_VALUES);
    assert_eq!(read(&db, &pieces, &bound).unwrap().len(), 1);
    // With a fragment, its value counts: the user id of `mine`.
    let (listed, bound) = values(MAX_READ_VALUES);
    let mut pieces = vec![text("SELECT 1 AS a WHERE 1 NOT IN (SELECT 2 FROM "), table("books/mine"), text(") AND")];
    pieces.extend(listed.into_iter().skip(1));
    pieces.insert(3, text(" 1 NOT IN ("));
    refused(read(&db, &pieces, &bound), "forbidden_sql", None, "values with a fragment");
}

#[test]
fn a_like_pattern_is_at_most_1000_bytes() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let like = |pattern: String| read(&db, &[text("SELECT 'a' LIKE "), Piece::Value(0), text(" AS m")], &[SqlValue::Text(pattern)]);
    assert_eq!(like("a".repeat(1000)).unwrap()[0]["m"], 0);
    let failure = like("a".repeat(1001)).unwrap_err();
    assert_eq!(failure.code, "storage", "{failure:?}");
    assert!(failure.message.contains("LIKE or GLOB pattern too complex"), "{failure:?}");
}

#[test]
fn json_each_and_json_tree_read_one_bound_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let list = serde_json::to_string(&(0..100_000).collect::<Vec<i64>>()).unwrap();
    let rows = read(&db, &[text("SELECT value FROM json_each("), Piece::Value(0), text(")")], &[SqlValue::Text(list)]).unwrap();
    assert_eq!(rows.len(), 100_000);
    assert!(rows.iter().enumerate().all(|(index, row)| row["value"] == index));
    let tree = r#"{"a":[1,2],"b":3}"#.to_string();
    let rows = read(
        &db,
        &[text("SELECT fullkey AS k FROM json_tree("), Piece::Value(0), text(") WHERE type = 'integer' ORDER BY fullkey")],
        &[SqlValue::Text(tree)],
    )
    .unwrap();
    let keys: Vec<&serde_json::Value> = rows.iter().map(|row| &row["k"]).collect();
    assert_eq!(keys, ["$.a[0]", "$.a[1]", "$.b"]);
}

/// `json_each` also reads a column of a fragment (the README says so): the elements of the JSON text of each row.
#[test]
fn json_each_reads_a_column_of_a_fragment() {
    let dir = ferrobase_testlog::private_tempdir();
    let rows = r#"INSERT INTO "books_notes" ("id", "title") VALUES ('a', '[1,2]'), ('b', '[3]');"#;
    let db = open_with(dir.path(), schema(), rows);
    let pieces = [text("SELECT sum(j.value) AS total FROM"), table("books/notes"), text("AS t, json_each(t.title) AS j")];
    assert_eq!(read(&db, &pieces, &[]).unwrap()[0]["total"], 6);
}

/// A name that reaches Rust is checked again (ruling 21): an unknown collection or field and a bad alias are
/// `invalid_request`; a collection that the package cannot address is `collection_not_a_peer`.
#[test]
fn each_name_of_a_piece_is_checked_in_rust() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let field = |address: &str, field: &str| Piece::Field(name(address), field.to_string());
    let alias = |alias: &str| Piece::Alias(alias.to_string());
    let cases: Vec<(Piece, &str)> = vec![
        (table("books/nope"), "invalid_request"),
        (field("books/nope", "title"), "invalid_request"),
        (field("books/notes", "nope"), "invalid_request"),
        (alias("1a"), "invalid_request"),
        (alias(&format!("a{}", "b".repeat(64))), "invalid_request"),
        (alias("books_notes"), "invalid_request"),
        (alias("BOOKS_NOTES"), "invalid_request"),
        (alias("a\"b"), "invalid_request"),
        (alias("_x"), "invalid_request"),
        (alias("_"), "invalid_request"),
        (alias("sqlite_x"), "invalid_request"),
        (alias("SQLITE_SCHEMA"), "invalid_request"),
        (field("books/mine", "books_notes"), "invalid_request"),
        (Piece::Value(3), "invalid_request"),
        (table("other/things"), "collection_not_a_peer"),
        (field("other/things", "title"), "collection_not_a_peer"),
    ];
    for (piece, code) in cases {
        let what = format!("{piece:?}");
        refused(read(&db, &[text("SELECT 1 AS a FROM (SELECT 1) AS "), piece], &[]), code, None, &what);
    }
    let good = [text("SELECT 1 AS a FROM (SELECT 1) AS "), alias(&format!("a{}", "b".repeat(63)))];
    assert_eq!(read(&db, &good, &[]).unwrap().len(), 1);
}

/// Rust puts one space before and after each piece that is not text: a text piece never joins the token of the piece
/// before it.
#[test]
fn a_piece_never_joins_the_token_of_the_text_beside_it() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    // `?1` and `5` joined would be `?15`, the fifteenth value.
    let values: Vec<SqlValue> = (1..=15).map(SqlValue::Int).collect();
    let mut pieces = vec![text("SELECT "), Piece::Value(0), text("5 AS n WHERE 0 NOT IN (")];
    for index in 1..15 {
        if index > 1 {
            pieces.push(text(","));
        }
        pieces.push(Piece::Value(index));
    }
    pieces.push(text(")"));
    let joined = read(&db, &pieces, &values);
    assert!(joined.is_err(), "a value and the text 5 stay two tokens: {joined:?}");
    // `"a"` and `"b"` joined would be one name `a"b`.
    let pieces = [text("SELECT 1 AS "), Piece::Alias("a".into()), text("\"b\"")];
    let joined = read(&db, &pieces, &[]);
    let failure = joined.expect_err("an alias and a quoted name stay two names, a syntax error");
    assert_eq!(failure.code, "storage", "{failure:?}");
    assert!(failure.message.contains("syntax error"), "{failure:?}");
    // With the spaces, the pieces work beside text.
    let pieces = [text("SELECT "), Piece::Value(0), text("+5 AS "), Piece::Alias("n".into()), text("")];
    assert_eq!(read(&db, &pieces, &[SqlValue::Int(1)]).unwrap()[0]["n"], 6);
}

/// Two text pieces side by side never join: a word, a string, a quoted name or a blob cannot span two pieces. Joined, the
/// first case would read the raw table of a fragment of the statement, with no rule and no mask.
#[test]
fn adjacent_text_pieces_never_join() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    // Each case with the error that the two tokens give: the split word names a table `main.books_` that does not exist,
    // and `X 'ab'` and `'a' 'b'` are syntax errors.
    let cases = [
        (
            "a table word split over two pieces",
            vec![text("SELECT count(*) AS c FROM main.books_"), text("notes, "), table("books/notes"), text(" AS x")],
            "no such table: main.books_",
        ),
        ("X and a string", vec![text("SELECT length(X"), text("'ab') AS n")], "syntax error"),
        ("two strings", vec![text("SELECT 'a'"), text("'b' AS s")], "syntax error"),
    ];
    let mut wrong = Vec::new();
    for (what, pieces, expected) in &cases {
        match read(&db, pieces, &[]) {
            Err(failure) if failure.code == "storage" && failure.message.contains(expected) => {}
            other => wrong.push((*what, format!("{other:?}"))),
        }
    }
    assert!(wrong.is_empty(), "these did not give their error (a join gives rows): {wrong:?}");
}

/// The error of a statement that SQLite cannot prepare holds SQLite's message, never the made text: the fragment SQL
/// (the rule and the facts of the user that it holds) does not reach server code, which can forward the error.
#[test]
fn a_prepare_error_holds_no_text_of_a_fragment() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let pieces = [text("SELECT FROM "), table("books/mine"), text(" AS x")];
    for result in [read(&db, &pieces, &[]), db.explain_once_for_tests(&user("u1"), &scope(), &pieces, &[])] {
        let failure = result.expect_err("a syntax error");
        assert_eq!(failure.code, "storage", "{failure:?}");
        assert!(failure.message.contains("syntax error"), "{failure:?}");
        for part in ["main.\"", "r.\"", "owner", "books_mine", " at offset"] {
            assert!(!failure.message.contains(part), "{part}: {}", failure.message);
        }
    }
}

/// The fragment of a collection holds the read rule of the user: a statement reads only the rows that the user may read.
#[test]
fn a_statement_reads_the_rows_of_the_fragments_only() {
    let dir = ferrobase_testlog::private_tempdir();
    let rows = r#"
        INSERT INTO "books_mine" ("id", "owner", "body") VALUES ('m1', 'u1', 'one'), ('m2', 'u2', 'two'), ('m3', 'u1', 'three');
        INSERT INTO "books_notes" ("id", "title", "n") VALUES ('n1', 'a', 1);
    "#;
    let schema = schema();
    let db = Database::open(&dir.path().join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    let rows = rows.replace("'u1'", &format!("'{}'", test_id("u1"))).replace("'u2'", &format!("'{}'", test_id("u2")));
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(&rows))).unwrap().unwrap();
    let pieces = [
        text("SELECT "),
        Piece::Field(name("books/mine"), "body".into()),
        text(" AS b, "),
        Piece::Alias("t".into()),
        text(".title FROM "),
        table("books/mine"),
        text(" JOIN "),
        table("books/notes"),
        text(" AS "),
        Piece::Alias("t".into()),
        text(" ORDER BY b"),
    ];
    let found = read(&db, &pieces, &[]).unwrap();
    let bodies: Vec<&serde_json::Value> = found.iter().map(|row| &row["b"]).collect();
    assert_eq!(bodies, ["one", "three"]);
}

/// `users` is a collection: its fragment has its field rules. A member reads the `email` of another user as null and its
/// own as text; a manager reads both.
#[test]
fn hidden_users_fields_are_null_for_a_member() {
    let dir = ferrobase_testlog::private_tempdir();
    let core = include_str!("../../ferrobase/core/schema.compiled.json").replace("\"$managerRoles\"", "\"manager\"");
    let schema = Schema::from_compiled(&PackageName::builtin(), &core).unwrap();
    let (a, b, m) = (test_id("ua"), test_id("ub"), test_id("um"));
    let rows = format!(
        r#"INSERT INTO "users" ("id", "name", "role", "email") VALUES ('{a}', 'A', 'member', 'a@x'), ('{b}', 'B', 'member', 'b@x'),
            ('{m}', 'M', 'manager', 'm@x');"#
    );
    let db = Database::open(&dir.path().join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(&rows))).unwrap().unwrap();
    let pieces = [text("SELECT id, email FROM "), table("users"), text(" AS u WHERE id <> "), Piece::Value(0), text(" ORDER BY name")];
    let emails = |reader: &User| -> Vec<serde_json::Value> {
        db.read_once_for_tests(reader, &scope(), &pieces, &[SqlValue::Text(m.clone())])
            .unwrap()
            .into_iter()
            .map(|row| row["email"].clone())
            .collect()
    };
    let member = test_user(b.clone(), "member");
    assert_eq!(emails(&member), [serde_json::Value::Null, serde_json::Value::from("b@x")]);
    let manager = test_user(m.clone(), "manager");
    assert_eq!(emails(&manager), [serde_json::Value::from("a@x"), serde_json::Value::from("b@x")]);
}

#[test]
fn explain_does_not_run_the_statement() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let failing = [text("SELECT abs(-9223372036854775807 - 1) AS a")];
    assert!(read(&db, &failing, &[]).is_err(), "the statement fails at its first step");
    let plan = db.explain_once_for_tests(&user("u1"), &scope(), &failing, &[]).unwrap();
    assert!(!plan.is_empty());
    let pieces = [text("SELECT "), Piece::Field(name("books/notes"), "title".into()), text(" FROM "), table("books/notes")];
    let plan = db.explain_once_for_tests(&user("u1"), &scope(), &pieces, &[]).unwrap();
    assert!(!plan.is_empty());
    for row in &plan {
        assert_eq!(row.keys().map(String::as_str).collect::<BTreeSet<_>>(), BTreeSet::from(["id", "parent", "detail"]), "{row:?}");
    }
    // The plan is prepared under the read layer too.
    refused(
        db.explain_once_for_tests(&user("u1"), &scope(), &[text("SELECT load_extension('x') AS a")], &[]),
        "forbidden_sql",
        None,
        "plan",
    );
}
