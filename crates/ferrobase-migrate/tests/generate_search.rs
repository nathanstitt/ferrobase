//! The generator and the search objects of a collection: one fixed case for each row of spec section 7.2,
//! the failed migration after a fill, and the objects written by hand.
//!
//! Each case compares the `up` and the `down` with `tests/fixtures/search/<case>.up.sql` and
//! `<case>.down.sql`. Set `FERROBASE_BLESS=1` to write the files again; review the diff by eye.
use ferrobase_data::{Analyzer, PackageName, Schema, SearchIndex, engine};
use ferrobase_migrate::{
    Decisions, Down, GenerateError, Migration, MigrationFile, PackageMigrations, compare, generate, read_shape, run_statements, up,
    wanted_shape,
};
use rusqlite::{Connection, types::Value as Sql};

const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;
const TITLE_AND_BODY: &str = r#""title": {"type": "text", "required": true}, "body": {"type": "text", "required": false}"#;
/// Three rows of `notes_notes`, the only table that a case starts with rows in.
const NOTES_ROWS: &str = r#"INSERT INTO "notes_notes" (id, title, body) VALUES ('n3', 'the quick fox', 'runs far'), ('n1', 'a slow dog', 'sleeps'), ('n2', 'owl', 'sees');"#;

fn package() -> PackageName {
    PackageName::parse("notes").expect("package")
}

/// Core `users`, and one collection of the package `notes` with these fields and indexes (JSON text inside
/// the braces and the brackets) and this search index.
fn schema(collection: &str, fields: &str, indexes: &str, search: Option<SearchIndex>) -> Schema {
    schema_of(&[(collection, fields, indexes, search)])
}

/// Core `users`, and these collections of the package `notes`.
fn schema_of(collections: &[(&str, &str, &str, Option<SearchIndex>)]) -> Schema {
    let compiled = |package: &PackageName, body: &str| {
        Schema::from_compiled(package, &format!(r#"{{"formatVersion":7,"collections":{{{body}}}}}"#)).expect("schema")
    };
    let mut schema = compiled(&PackageName::builtin(), &format!(r#""users":{{"fields":{{}},"indexes":[],{NO_RULES}}}"#));
    let body: Vec<String> = collections
        .iter()
        .map(|(name, fields, indexes, _)| format!(r#""{name}":{{"fields":{{{fields}}},"indexes":[{indexes}],{NO_RULES}}}"#))
        .collect();
    let mut own = compiled(&package(), &body.join(","));
    for (name, _, _, search) in collections {
        let entry = own.collections.iter_mut().find(|(n, _)| n.table() == format!("notes_{name}")).expect("the collection").1;
        entry.search.clone_from(search);
    }
    schema.merge(own).expect("merge");
    schema.validate().expect("valid");
    schema
}

fn index(fields: &[&str], analyzer: Analyzer, prefix_index: bool) -> Option<SearchIndex> {
    Some(SearchIndex { fields: fields.iter().map(|f| (*f).to_owned()).collect(), analyzer, prefix_index })
}

fn words() -> Option<SearchIndex> {
    index(&["title", "body"], Analyzer::Words, true)
}

fn notes(search: Option<SearchIndex>) -> Schema {
    schema("notes", TITLE_AND_BODY, "", search)
}

fn decisions(flags: &[&str]) -> Decisions {
    Decisions::from_args(flags.iter().flat_map(|flag| match flag.split_once(' ') {
        Some((name, value)) => vec![name, value],
        None => vec![*flag],
    }))
    .expect("flags")
}

fn generated(conn: &Connection, schema: &Schema, flags: &[&str]) -> Result<Option<Migration>, GenerateError> {
    generate(&read_shape(conn).expect("read"), schema, &package(), &decisions(flags))
}

/// A database at the wanted shape of `schema`, with the rows of `ROWS` in `table` when it is given.
fn database(schema: &Schema, table: Option<&str>) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = ON;").expect("pragmas");
    for name in schema.collections.keys() {
        for statement in ferrobase_migrate::create_statements(schema, &name.table()).expect("ddl") {
            conn.execute_batch(&statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
        }
    }
    if let Some(table) = table {
        assert_eq!(table, "notes_notes", "the static rows are for notes_notes");
        conn.execute_batch(NOTES_ROWS).expect("rows");
    }
    conn
}

fn assert_fixture(name: &str, text: &str) {
    let path = format!("{}/tests/fixtures/search/{name}.sql", env!("CARGO_MANIFEST_DIR"));
    if std::env::var_os("FERROBASE_BLESS").is_some() {
        std::fs::write(&path, text).expect("write");
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    assert_eq!(text, expected, "the generated text differs from {path}");
}

/// The rows of a table by id: (id, title, body, _version, _seq).
fn rows(conn: &Connection, table: &str) -> Vec<Vec<Sql>> {
    let select = match table {
        "notes_notes" => r#"SELECT "id", "title", "body", "_version", "_seq" FROM "notes_notes" ORDER BY "id""#,
        "notes_memos" => r#"SELECT "id", "title", "body", "_version", "_seq" FROM "notes_memos" ORDER BY "id""#,
        other => panic!("no static select for {other}"),
    };
    let mut statement = conn.prepare(select).expect("select");
    statement
        .query_map([], |r| (0..5).map(|i| r.get::<_, Sql>(i)).collect::<Result<Vec<_>, _>>())
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn down_statements(m: &Migration) -> &[String] {
    match &m.down {
        Down::Statements(statements) => statements,
        Down::Omitted(reason) => panic!("no down: {reason}"),
    }
}

fn searched(schema: &Schema, table: &str) -> bool {
    schema.collections.iter().any(|(name, c)| name.table() == table && c.search.is_some())
}

/// After a migration step: the shape is the wanted shape of `schema`, the rows of `table` are `before`, the
/// index passes its check, and the generator finds no change.
fn assert_at(conn: &Connection, schema: &Schema, table: Option<&str>, before: &[Vec<Sql>]) {
    assert_eq!(compare(&read_shape(conn).expect("read"), &wanted_shape(schema).expect("wanted")), []);
    if let Some(table) = table {
        assert_eq!(rows(conn, table), before, "the rows of {table}");
        if searched(schema, table) {
            conn.execute_batch(&engine().names(table).check).unwrap_or_else(|e| panic!("the check of {table}: {e}"));
        }
    }
    assert!(matches!(generated(conn, schema, &[]), Ok(None)), "a second generate finds a change");
}

/// One case of spec section 7.2: `old_table` holds the rows at `old`, the migration to `new` with `flags`, its
/// up and down compared with the fixtures, then both run.
fn case(name: &str, old: &Schema, old_table: Option<&str>, new: &Schema, new_table: Option<&str>, flags: &[&str]) -> Migration {
    let conn = database(old, old_table);
    let before = old_table.map(|t| rows(&conn, t)).unwrap_or_default();
    let m = generated(&conn, new, flags).unwrap_or_else(|e| panic!("{e}")).expect("a migration");
    assert_fixture(&format!("{name}.up"), &m.up.join("\n"));
    assert_fixture(&format!("{name}.down"), &down_statements(&m).join("\n"));
    assert_eq!(m.loses_on_up.iter().filter(|l| l.contains(":fts")).count(), 0, "an index is never a loss");
    run_statements(&conn, &m.up).unwrap_or_else(|e| panic!("up: {e}"));
    let after = if old_table.is_some() && new_table.is_some() { before.clone() } else { Vec::new() };
    assert_at(&conn, new, new_table, &after);
    run_statements(&conn, down_statements(&m)).unwrap_or_else(|e| panic!("down: {e}"));
    let back = if new_table.is_some() { before } else { Vec::new() };
    assert_at(&conn, old, old_table, &back);
    m
}

fn fts_statements(m: &Migration) -> Vec<&String> {
    m.up.iter().filter(|s| s.contains(":fts")).collect()
}

const FOUR_DROPS: [&str; 4] = [
    r#"DROP TRIGGER "_notes_notes:fts_ad";"#,
    r#"DROP TRIGGER "_notes_notes:fts_ai";"#,
    r#"DROP TRIGGER "_notes_notes:fts_au";"#,
    r#"DROP TABLE "_notes_notes:fts";"#,
];

#[test]
fn added() {
    let m = case("added", &notes(None), Some("notes_notes"), &notes(words()), Some("notes_notes"), &[]);
    assert_eq!(&down_statements(&m)[..4], FOUR_DROPS);
    assert_eq!(m.fills, ["notes_notes"]);
    assert_eq!(m.down_fills, Vec::<String>::new());
}

#[test]
fn new_collection() {
    let new = notes(words());
    let mut old = new.clone();
    old.collections.retain(|name, _| name.table() != "notes_notes");
    let m = case("new_collection", &old, None, &new, Some("notes_notes"), &[]);
    assert!(m.up.iter().any(|s| s.starts_with(r#"CREATE TABLE "notes_notes""#)));
    assert!(!m.up.iter().any(|s| s.contains("'rebuild'")), "a new table needs no fill");
    assert_eq!(fts_statements(&m).len(), 4);
    assert_eq!(m.fills, Vec::<String>::new(), "a new table has no rows to read");
}

#[test]
fn removed() {
    let m = case("removed", &notes(words()), Some("notes_notes"), &notes(None), Some("notes_notes"), &[]);
    assert_eq!(&m.up[..4], FOUR_DROPS);
    assert_eq!(fts_statements(&m).len(), 4);
    assert_eq!(m.fills, Vec::<String>::new());
    // The down makes the index again and fills it from the rows.
    assert!(down_statements(&m).contains(&engine().names("notes_notes").fill));
    assert_eq!(m.down_fills, ["notes_notes"]);
}

/// A change of the index alone: the four drops, the new objects and the fill; the table is not rebuilt.
fn index_only(name: &str, old: Option<SearchIndex>, new: Option<SearchIndex>) {
    let m = case(name, &notes(old), Some("notes_notes"), &notes(new), Some("notes_notes"), &[]);
    assert_eq!(&m.up[..4], FOUR_DROPS);
    assert!(m.up[4].starts_with(r#"CREATE VIRTUAL TABLE "_notes_notes:fts""#), "{:?}", m.up);
    assert_eq!(m.up[5], engine().names("notes_notes").fill);
    assert_eq!(m.up.len(), 9, "{:?}", m.up);
    assert!(!m.up.iter().any(|s| s.starts_with("CREATE TABLE")));
    assert_eq!(m.fills, ["notes_notes"]);
    assert!(down_statements(&m).contains(&engine().names("notes_notes").fill));
    assert_eq!(m.down_fills, ["notes_notes"]);
}

#[test]
fn fields_changed() {
    index_only("fields_changed", words(), index(&["title"], Analyzer::Words, true));
}

#[test]
fn analyzer_changed() {
    index_only("analyzer_changed", words(), index(&["title", "body"], Analyzer::Trigram, false));
}

#[test]
fn prefix_index_changed() {
    index_only("prefix_index_changed", words(), index(&["title", "body"], Analyzer::Words, false));
}

#[test]
fn rebuilt_for_another_reason() {
    let required = r#""title": {"type": "text", "required": true}, "body": {"type": "text", "required": true}"#;
    let new = schema("notes", required, "", words());
    let m = case(
        "rebuilt_for_another_reason",
        &notes(words()),
        Some("notes_notes"),
        &new,
        Some("notes_notes"),
        &[r#"--backfill notes.body="""#],
    );
    assert_eq!(&m.up[..4], FOUR_DROPS);
    let insert = m.up.iter().find(|s| s.starts_with(r#"INSERT INTO "_new_notes_notes""#)).expect("the copy");
    assert!(insert.contains(r#""_doc""#), "{insert}");
    assert!(m.up.contains(&engine().names("notes_notes").fill));
    assert_eq!(m.fills, ["notes_notes"]);
    assert_eq!(m.down_fills, ["notes_notes"]);
}

#[test]
fn renamed_collection() {
    let new = schema("memos", TITLE_AND_BODY, "", words());
    let m = case("renamed_collection", &notes(words()), Some("notes_notes"), &new, Some("notes_memos"), &["--rename notes:memos"]);
    assert_eq!(&m.up[..4], FOUR_DROPS);
    assert!(m.up.iter().any(|s| s.starts_with(r#"CREATE VIRTUAL TABLE "_notes_memos:fts""#)));
    assert!(m.up.contains(&engine().names("notes_memos").fill));
    assert_eq!(m.fills, ["notes_memos"]);
    assert_eq!(m.down_fills, ["notes_notes"]);
}

#[test]
fn dropped_collection() {
    // The package keeps a second collection, so that the table of `notes` is the package's (see `generate_part`).
    let other = ("other", r#""x": {"type": "text", "required": false}"#, "", None);
    let old = schema_of(&[("notes", TITLE_AND_BODY, "", words()), other.clone()]);
    let new = schema_of(&[other]);
    let m = case("dropped_collection", &old, Some("notes_notes"), &new, None, &["--allow-drop notes"]);
    assert_eq!(m.up, [FOUR_DROPS.as_slice(), &[r#"DROP TABLE "notes_notes";"#]].concat());
    assert_eq!(m.fills, Vec::<String>::new());
}

#[test]
fn field_added_in_place() {
    let more = format!(r#"{TITLE_AND_BODY}, "extra": {{"type": "text", "required": false}}"#);
    let m =
        case("field_added_in_place", &notes(words()), Some("notes_notes"), &schema("notes", &more, "", words()), Some("notes_notes"), &[]);
    assert_eq!(m.up, [r#"ALTER TABLE "notes_notes" ADD COLUMN "extra" TEXT;"#]);
    assert_eq!(m.fills, Vec::<String>::new());
    let refills = down_statements(&m).contains(&engine().names("notes_notes").fill);
    assert_eq!(m.down_fills, if refills { vec!["notes_notes".to_owned()] } else { Vec::new() }, "{:?}", m.down);
}

#[test]
fn index_changed() {
    let new = schema("notes", TITLE_AND_BODY, r#"{"fields": ["title"], "unique": false}"#, words());
    let m = case("index_changed", &notes(words()), Some("notes_notes"), &new, Some("notes_notes"), &[]);
    assert_eq!(fts_statements(&m), Vec::<&String>::new(), "{:?}", m.up);
}

#[test]
fn added_with_a_field_added_in_place_and_another_analyzer() {
    let more = format!(r#"{TITLE_AND_BODY}, "extra": {{"type": "text", "required": false}}"#);
    let new = schema("notes", &more, "", index(&["title", "body"], Analyzer::Trigram, false));
    let m = case(
        "added_with_a_field_added_in_place_and_another_analyzer",
        &notes(words()),
        Some("notes_notes"),
        &new,
        Some("notes_notes"),
        &[],
    );
    assert_eq!(&m.up[..4], FOUR_DROPS);
    assert_eq!(m.up[4], r#"ALTER TABLE "notes_notes" ADD COLUMN "extra" TEXT;"#);
    assert!(m.up[5].starts_with(r#"CREATE VIRTUAL TABLE "_notes_notes:fts""#), "{:?}", m.up);
    assert_eq!(m.up.len(), 10, "{:?}", m.up);
}

#[test]
fn a_hand_written_index_with_the_same_text_needs_no_migration() {
    let conn = database(&notes(None), Some("notes_notes"));
    let new = notes(words());
    let m = generated(&conn, &new, &[]).expect("generate").expect("a migration");
    run_statements(&conn, &m.up).expect("up");
    // The objects again, written by hand in other spacing and keyword case.
    let by_hand = [
        r#"drop trigger "_notes_notes:fts_ai"; drop trigger "_notes_notes:fts_ad"; drop trigger "_notes_notes:fts_au"; drop table "_notes_notes:fts";"#,
        r#"create virtual table "_notes_notes:fts" using fts5("title",  "body", content='notes_notes', content_rowid='_doc', tokenize='unicode61 remove_diacritics 2', prefix='2 3');"#,
        r#"insert into "_notes_notes:fts"("_notes_notes:fts") values ('rebuild');"#,
        r#"create trigger "_notes_notes:fts_ai" after insert on "notes_notes" begin insert into "_notes_notes:fts"(rowid, "title", "body") values (new."_doc", new."title", new."body"); end;"#,
        r#"create trigger "_notes_notes:fts_ad" after delete on "notes_notes" begin insert into "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") values ('delete', old."_doc", old."title", old."body"); end;"#,
        r#"create trigger "_notes_notes:fts_au" after update of "title", "body", "_doc" on "notes_notes" when old."title" is not new."title" or old."body" is not new."body" or old."_doc" is not new."_doc" begin insert into "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") values ('delete', old."_doc", old."title", old."body"); insert into "_notes_notes:fts"(rowid, "title", "body") values (new."_doc", new."title", new."body"); end;"#,
    ];
    for statement in by_hand {
        conn.execute_batch(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    let stored: String =
        conn.query_row("SELECT sql FROM sqlite_schema WHERE name = '_notes_notes:fts_ai'", [], |r| r.get(0)).expect("stored");
    assert!(stored.contains("after insert on"), "the objects are the hand-written ones: {stored}");
    assert!(matches!(generated(&conn, &new, &[]), Ok(None)));
}

#[test]
fn a_trigger_that_the_schema_does_not_declare_is_still_refused() {
    let conn = database(&notes(words()), Some("notes_notes"));
    conn.execute_batch(r#"CREATE TRIGGER "audit" AFTER INSERT ON "notes_notes" BEGIN SELECT 1; END;"#).expect("trigger");
    assert!(matches!(generated(&conn, &notes(words()), &[]), Err(GenerateError::ObjectsNotDeclared(_))));
}

/// A migration that fails after the fill rolls back to the old index (spec section 7.3, F10).
#[test]
fn a_migration_that_fails_after_the_fill_leaves_the_old_index() {
    let old = notes(words());
    // The notes table with the `Words` index and 100 rows.
    let db = database(&old, None);
    let mut insert = db.prepare(r#"INSERT INTO "notes_notes" (id, title, body) VALUES (?1, ?2, NULL)"#).expect("prepare");
    for n in 0..100 {
        insert.execute([format!("n{n:03}"), format!("word{n} common")]).expect("rows");
    }
    drop(insert);
    let before = read_shape(&db).expect("read");
    let m = generated(&db, &notes(index(&["title", "body"], Analyzer::Trigram, false)), &[]).expect("generate").expect("a migration");
    let mut failing = m.up.clone();
    failing.push(r#"INSERT INTO "no_such_table" VALUES (1);"#.to_owned());
    let package = PackageMigrations {
        package: package(),
        files: vec![MigrationFile::new("0001_x.sql", format!("-- ferrobase migration, format 1\n-- up\n{}\n", failing.join("\n")))],
        private_tables: None,
    };
    let mut db = db;
    let error = up(&mut db, &[package]).expect_err("the last statement fails");
    assert!(format!("{error:?}").contains("no such table: no_such_table"), "it fails at the last statement, after the fill: {error:?}");
    assert_eq!(read_shape(&db).expect("read"), before);
    db.execute_batch(&engine().names("notes_notes").check).expect("check");
    let q = ferrobase_data::read_text("word42", false).expect("text");
    let condition = engine().condition("notes_notes", &words().expect("index"), &q, ferrobase_data::Scope::All);
    // Allowed text built from a variable: the condition is the SQL that the search engine under test generates.
    let found: String = db
        .query_row(
            &format!(r#"SELECT r."id" FROM "notes_notes" AS r WHERE {}"#, condition.text),
            rusqlite::params_from_iter(&condition.params),
            |r| r.get(0),
        )
        .expect("the row");
    assert_eq!(found, "n042");
}
