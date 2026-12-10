//! `ferrobase data reindex --data <dir> [--collection <address>] [--check] [--json]`: the check and the repair of the
//! search indexes (spec section 7.4).
mod common;

use std::path::Path;

use common::{example_copy, exit_output, ferrobase, start_app};
use ferrobase_data::{
    CollectionName, Database, Direction, MAX_SEARCH_OPS, Nulls, Op, Options, OrderTerm, PackageName, Schema, SearchSpec, User, Value,
    test_id,
};
use ferrobase_sync::test_support::Client;
use serde_json::{Value as Json, json};

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

/// Package `notes`: `notes` with `title: text` and a search index on `title`; `authors` with `name: text` and no
/// search. Core: `users`.
fn schema() -> Schema {
    let allow = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;
    let core = format!(r#"{{"formatVersion": 5, "collections": {{ "users": {{ "fields": {{}}, "indexes": [], {allow} }} }} }}"#);
    let package = format!(
        r#"{{"formatVersion": 5, "collections": {{
            "notes": {{
                "fields": {{ "title": {{ "type": "text", "required": true }} }},
                "indexes": [],
                {allow},
                "search": {{ "fields": ["title"], "analyzer": "words", "prefixIndex": true }}
            }},
            "authors": {{ "fields": {{ "name": {{ "type": "text", "required": true }} }}, "indexes": [], {allow} }}
        }} }}"#
    );
    let mut schema = Schema::from_compiled(&PackageName::core(), &core).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), &package).unwrap()).unwrap();
    schema.validate().unwrap();
    schema
}

fn alice() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
}

/// A data directory with the tables of `schema()`, made in one `with_writer` closure as the migration runner does,
/// and 20 notes. The database is closed when the function returns.
fn data_dir_with_search() -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    let schema = schema();
    let mut statements = Vec::new();
    for name in schema.collections.keys() {
        statements.extend(ferrobase_migrate::create_statements(&schema, &name.table()).unwrap());
    }
    let db = Database::open(&data.path().join("db"), schema, Options::default()).unwrap();
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        for statement in &statements {
            conn.execute_batch(statement)?;
        }
        conn.execute("INSERT INTO users (id) VALUES (?1)", [test_id("alice")])?;
        Ok(())
    })
    .unwrap()
    .unwrap();
    let ops = (0..20)
        .map(|n| Op::Insert {
            collection: notes(),
            row: [
                ("id".to_string(), Value::Text(test_id(&format!("n{n}")))),
                ("title".to_string(), Value::Text(format!("note {n} apple"))),
            ]
            .into_iter()
            .collect(),
        })
        .collect();
    db.write(&alice(), ops).unwrap();
    drop(db);
    data
}

fn file(data: &Path) -> std::path::PathBuf {
    data.join("db/data.sqlite")
}

fn reindex(data: &Path, more: &[&str]) -> std::process::Output {
    let mut args = vec!["data", "reindex", "--data", text(data)];
    args.extend_from_slice(more);
    exit_output(&mut ferrobase(&args))
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Drops the update trigger of the index and changes a title: the index then differs from its rows.
fn break_the_index(data: &Path) {
    let conn = rusqlite::Connection::open(file(data)).unwrap();
    conn.execute_batch(r#"DROP TRIGGER "_notes_notes:fts_au""#).unwrap();
    conn.execute(r#"UPDATE "notes_notes" SET "title" = 'zebra' WHERE "id" = ?1"#, [test_id("n3")]).unwrap();
}

/// The ids of the notes whose title holds `word`, by the search of the data core (the `IN` form, spec 8.4).
fn found(data: &Path, word: &str) -> Vec<Value> {
    let db = Database::open(&data.join("db"), schema(), Options::default()).unwrap();
    let collection = notes();
    let spec: SearchSpec = serde_json::from_value(json!({"text": word})).unwrap();
    let search = db.schema().collections[&collection].checked_search(&collection, &spec).unwrap();
    let order = [OrderTerm { field: "id".into(), direction: Direction::Asc, nulls: Nulls::Last }];
    let snapshot = db.search(&alice(), &collection, None, &search, &order, 100, MAX_SEARCH_OPS).unwrap();
    snapshot.rows.iter().map(|row| row["id"].clone()).collect()
}

#[test]
fn check_passes_on_a_good_index() {
    let data = data_dir_with_search();
    let output = reindex(data.path(), &["--check"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "ok notes_notes\n");
}

#[test]
fn check_exits_1_after_a_trigger_is_dropped_and_a_row_changes() {
    let data = data_dir_with_search();
    break_the_index(data.path());
    let before = std::fs::read(file(data.path())).unwrap();
    let output = reindex(data.path(), &["--check"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "differs notes_notes\n");
    assert!(std::fs::read(file(data.path())).unwrap() == before, "the check wrote to the database file");
}

#[test]
fn reindex_repairs_the_index() {
    let data = data_dir_with_search();
    break_the_index(data.path());
    let output = reindex(data.path(), &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "reindexed notes_notes\n");
    let check = reindex(data.path(), &["--check"]);
    assert_eq!(check.status.code(), Some(0), "{}", stderr(&check));
    assert_eq!(stdout(&check), "ok notes_notes\n");
    assert_eq!(found(data.path(), "zebra"), [Value::Text(test_id("n3"))]);
}

#[test]
fn one_collection_only() {
    let data = data_dir_with_search();
    let one = reindex(data.path(), &["--collection", "notes/notes", "--check"]);
    assert_eq!(one.status.code(), Some(0), "{}", stderr(&one));
    assert_eq!(stdout(&one), "ok notes_notes\n");
    let repaired = reindex(data.path(), &["--collection", "notes/notes"]);
    assert_eq!(repaired.status.code(), Some(0), "{}", stderr(&repaired));
    assert_eq!(stdout(&repaired), "reindexed notes_notes\n");

    let no_index = reindex(data.path(), &["--collection", "notes/authors"]);
    assert_eq!(no_index.status.code(), Some(1));
    assert!(stderr(&no_index).lines().any(|l| l == "error: the collection notes/authors has no search index"), "{}", stderr(&no_index));
    assert_eq!(stdout(&no_index), "");

    let bad = reindex(data.path(), &["--collection", "Not An Address"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(stderr(&bad).lines().any(|l| l.starts_with("error: ") && l.contains("Not An Address")), "{}", stderr(&bad));
    assert_eq!(stdout(&bad), "");
}

#[test]
fn json_output() {
    let data = data_dir_with_search();
    let document = |output: &std::process::Output| -> Json { serde_json::from_slice(&output.stdout).unwrap() };
    let ok = reindex(data.path(), &["--check", "--json"]);
    assert_eq!(ok.status.code(), Some(0), "{}", stderr(&ok));
    assert_eq!(document(&ok), json!({"status": "ok", "indexes": [{"table": "notes_notes", "status": "ok"}]}));
    break_the_index(data.path());
    let differs = reindex(data.path(), &["--check", "--json"]);
    assert_eq!(differs.status.code(), Some(1), "{}", stderr(&differs));
    assert_eq!(document(&differs), json!({"status": "differs", "indexes": [{"table": "notes_notes", "status": "differs"}]}));
    let repaired = reindex(data.path(), &["--json"]);
    assert_eq!(repaired.status.code(), Some(0), "{}", stderr(&repaired));
    assert_eq!(document(&repaired), json!({"status": "reindexed", "indexes": [{"table": "notes_notes", "status": "reindexed"}]}));
    let error = reindex(data.path(), &["--collection", "notes/authors", "--json"]);
    assert_eq!(error.status.code(), Some(1));
    assert_eq!(document(&error), json!({"status": "error", "message": "the collection notes/authors has no search index"}));
}

#[test]
fn a_database_with_no_index_exits_0_with_no_line() {
    let app = example_copy();
    let data = tempfile::tempdir().unwrap();
    drop(start_app(app.path(), data.path()));
    rusqlite::Connection::open(file(data.path()))
        .unwrap()
        .execute_batch(
            r#"DROP TRIGGER "_notes_notes:fts_ai"; DROP TRIGGER "_notes_notes:fts_ad"; DROP TRIGGER "_notes_notes:fts_au";
            DROP TABLE "_notes_notes:fts";"#,
        )
        .unwrap();
    for check in [&[][..], &["--check"][..]] {
        let output = reindex(data.path(), check);
        assert_eq!(output.status.code(), Some(0), "{check:?}: {}", stderr(&output));
        assert_eq!(stdout(&output), "", "{check:?}");
    }
    let json = reindex(data.path(), &["--check", "--json"]);
    assert_eq!(serde_json::from_slice::<Json>(&json.stdout).unwrap(), json!({"status": "ok", "indexes": []}));
}

#[tokio::test]
async fn the_command_is_refused_while_a_server_holds_the_directory() {
    let app = example_copy();
    let data = tempfile::tempdir().unwrap();
    let server = start_app(app.path(), data.path());
    for more in [&[][..], &["--check"][..]] {
        let refused = reindex(data.path(), more);
        assert_eq!(refused.status.code(), Some(1), "{more:?}");
        let stderr = stderr(&refused);
        assert!(stderr.contains("another ferrobase server") && stderr.contains(text(data.path())), "{stderr}");
        assert_eq!(stdout(&refused), "");
    }
    // The server still serves: a client connects.
    drop(Client::connect(server.port(), &test_id("alice")).await);
    drop(server);
    // After the server stops, the command runs.
    assert_eq!(reindex(data.path(), &["--check"]).status.code(), Some(0));
}

#[test]
fn a_directory_with_no_database_is_an_error() {
    let empty = tempfile::tempdir().unwrap();
    let missing = reindex(empty.path(), &["--check"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("db/data.sqlite"), "{}", stderr(&missing));
    assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0, "the command makes nothing");
}
