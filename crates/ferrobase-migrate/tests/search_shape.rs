//! The search objects of a table in the shape and in the comparison (spec sections 6.2 and 7).
use ferrobase_data::{Analyzer, PackageName, Schema, SearchIndex, engine};
use ferrobase_migrate::{Difference, ObjectKind, Shape, compare, create_statements, lex, read_shape, search_statements};
use rusqlite::Connection;

const TABLE: &str = "notes_notes";
const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;

/// The collection `notes/notes` with the text fields `title` and `body` and this search index.
fn schema(analyzer: Analyzer) -> Schema {
    let package = PackageName::parse("notes").expect("package");
    let body = format!(
        r#"{{"formatVersion":5,"collections":{{"notes":{{"fields":{{"title":{{"type":"text","required":false}},"body":{{"type":"text","required":false}}}},"indexes":[],{NO_RULES}}}}}}}"#
    );
    let mut schema = Schema::from_compiled(&package, &body).expect("schema");
    let collection = schema.collections.values_mut().next().expect("the collection");
    collection.search = Some(index(analyzer));
    schema
}

fn index(analyzer: Analyzer) -> SearchIndex {
    SearchIndex { fields: vec!["title".to_owned(), "body".to_owned()], analyzer, prefix_index: analyzer != Analyzer::Trigram }
}

/// An in-memory database with the `_doc` table `notes_notes` (and its `_seq` index) and no search object,
/// then these statements.
fn database_with(statements: &[String]) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    let mut table = create_statements(&schema(Analyzer::Words), TABLE).expect("ddl");
    table.truncate(table.len() - canonical().len());
    for statement in table.iter().chain(statements) {
        conn.execute_batch(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    conn
}

fn canonical() -> Vec<String> {
    search_statements(&schema(Analyzer::Words), TABLE).expect("search statements")
}

fn shape_of(statements: &[String]) -> Shape {
    read_shape(&database_with(statements)).expect("read")
}

#[test]
fn the_search_objects_of_a_table_are_read_with_their_stored_sql() {
    let statements = canonical();
    assert_eq!(statements, engine().objects(TABLE, &index(Analyzer::Words)).create);
    let shape = shape_of(&statements);
    let search = &shape.tables[TABLE].search;
    let kinds: Vec<(ObjectKind, &str)> = search.iter().map(|o| (o.kind, o.name.as_str())).collect();
    assert_eq!(
        kinds,
        [
            (ObjectKind::Trigger, "_notes_notes:fts_ad"),
            (ObjectKind::Trigger, "_notes_notes:fts_ai"),
            (ObjectKind::Trigger, "_notes_notes:fts_au"),
            (ObjectKind::VirtualTable, "_notes_notes:fts"),
        ]
    );
    for object in search {
        let statement = statements.iter().find(|s| s.contains(&format!("\"{}\"", object.name))).expect("its statement");
        assert_eq!(format!("{};", object.sql), *statement, "the stored SQL as written, with no `;`");
        assert_eq!(object.normal, lex::normalize(&object.sql).expect("normal"));
    }
    assert_eq!(shape.objects, []);
    // A collection with no search has no search statements.
    let mut plain = schema(Analyzer::Words);
    plain.collections.values_mut().for_each(|c| c.search = None);
    assert_eq!(search_statements(&plain, TABLE).expect("search statements"), Vec::<String>::new());
}

#[test]
fn the_same_objects_in_other_spacing_and_keyword_case_are_equal() {
    let by_hand = [
        r#"create virtual table "_notes_notes:fts" using fts5("title",   "body", content='notes_notes', content_rowid='_doc', tokenize='unicode61 remove_diacritics 2', prefix='2 3');"#,
        r#"create trigger "_notes_notes:fts_ai" after insert on "notes_notes" begin insert into "_notes_notes:fts"(rowid, "title", "body") values (new."_doc", new."title", new."body"); end;"#,
        r#"create trigger "_notes_notes:fts_ad" after delete on "notes_notes" begin insert into "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") values ('delete', old."_doc", old."title", old."body"); end;"#,
        r#"create trigger "_notes_notes:fts_au" after update of "title", "body", "_doc" on "notes_notes" when old."title" is not new."title" or old."body" is not new."body" or old."_doc" is not new."_doc" begin insert into "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") values ('delete', old."_doc", old."title", old."body"); insert into "_notes_notes:fts"(rowid, "title", "body") values (new."_doc", new."title", new."body"); end;"#,
    ]
    .map(str::to_owned);
    let (current, wanted) = (shape_of(&by_hand), shape_of(&canonical()));
    assert_ne!(current.tables[TABLE].search[0].sql, wanted.tables[TABLE].search[0].sql, "the texts differ");
    assert_eq!(current.tables[TABLE], wanted.tables[TABLE]);
    assert_eq!(compare(&current, &wanted), []);
}

#[test]
fn another_tokenizer_is_a_changed_object() {
    let english = search_statements(&schema(Analyzer::English), TABLE).expect("search statements");
    let differences = compare(&shape_of(&english), &shape_of(&canonical()));
    let [Difference::SearchChanged { table, name, .. }] = differences.as_slice() else {
        panic!("expected one SearchChanged, got {differences:?}");
    };
    assert_eq!((table.as_str(), name.as_str()), (TABLE, "_notes_notes:fts"));
    let sentence = differences[0].to_string();
    assert!(sentence.contains("'porter unicode61 remove_diacritics 2'"), "{sentence}");
    assert!(sentence.contains("'unicode61 remove_diacritics 2'"), "{sentence}");
}

#[test]
fn a_missing_trigger_is_a_missing_object() {
    let without_au: Vec<String> = canonical().into_iter().filter(|s| !s.contains("fts_au")).collect();
    let differences = compare(&shape_of(&without_au), &shape_of(&canonical()));
    let [missing @ Difference::SearchMissing { table, object }] = differences.as_slice() else {
        panic!("expected one SearchMissing, got {differences:?}");
    };
    assert_eq!((table.as_str(), object.kind, object.name.as_str()), (TABLE, ObjectKind::Trigger, "_notes_notes:fts_au"));
    assert_eq!(missing.to_string(), "the table notes_notes has no trigger _notes_notes:fts_au of its search index");
}

#[test]
fn an_index_that_the_schema_does_not_declare_is_extra() {
    let differences = compare(&shape_of(&canonical()), &shape_of(&[]));
    assert_eq!(differences.len(), 4, "{differences:?}");
    assert!(differences.iter().all(|d| matches!(d, Difference::SearchExtra { table, .. } if table == TABLE)), "{differences:?}");
    let sentences: Vec<String> = differences.iter().map(ToString::to_string).collect();
    assert!(
        sentences.contains(
            &"the table notes_notes has the virtual table _notes_notes:fts of a search index, which the schema does not declare".to_owned()
        ),
        "{sentences:?}"
    );
    assert!(
        sentences.contains(
            &"the table notes_notes has the trigger _notes_notes:fts_ai of a search index, which the schema does not declare".to_owned()
        ),
        "{sentences:?}"
    );
}

#[test]
fn a_trigger_with_another_name_is_still_an_object_not_declared() {
    let audit = [r#"CREATE TRIGGER "audit" AFTER INSERT ON "notes_notes" BEGIN SELECT 1; END;"#.to_owned()];
    let shape = shape_of(&audit);
    assert_eq!(shape.tables[TABLE].search, []);
    let objects: Vec<(ObjectKind, &str, &str)> = shape.objects.iter().map(|o| (o.kind, o.name.as_str(), o.table.as_str())).collect();
    assert_eq!(objects, [(ObjectKind::Trigger, "audit", TABLE)]);
}

#[test]
fn an_index_whose_table_is_gone_is_an_object() {
    let conn = database_with(&canonical());
    conn.execute_batch(r#"DROP TABLE "notes_notes";"#).expect("drop");
    let shape = read_shape(&conn).expect("read");
    assert!(shape.tables.is_empty());
    let objects: Vec<(ObjectKind, &str)> = shape.objects.iter().map(|o| (o.kind, o.name.as_str())).collect();
    assert_eq!(objects, [(ObjectKind::VirtualTable, "_notes_notes:fts")]);
}

#[test]
fn the_normal_form_reads_a_trigger_with_its_body() {
    for analyzer in [Analyzer::Words, Analyzer::English, Analyzer::Trigram] {
        for statement in search_statements(&schema(analyzer), TABLE).expect("search statements") {
            let normal = lex::normalize(&statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
            assert!(!normal.is_empty());
        }
    }
}
