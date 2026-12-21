//! The snapshot of a search (spec sections 8.1 to 8.7 and 9): the checked request, the rows under the read
//! rule, the window, the snippets, and the budget of operations.
#[path = "support/search_fixture.rs"]
mod search_fixture;
mod support;

use std::sync::atomic::{AtomicBool, Ordering};

use ferrobase_data::{
    Analyzer, CheckedSearch, CollectionName, Database, Direction, Expr, MAX_SEARCH_OPS, Nulls, Op, Options, OrderTerm, OrderedSnapshot,
    PackageName, QueryError, Row, RowId, SEARCH_OPS_INTERVAL, Scalar, Schema, Scope, SearchError, SearchSpec, User, Value, Window,
    WindowEnd, condition_from_str, engine, read_text, test_id,
};
use search_fixture::{integrity, notes_schema, search_db};
use serde_json::json;

// ---- The schema and the rows ----

const ALLOW_WRITES: &str = r#""create": {}, "update": {}, "delete": {}"#;

/// `demo/notes` as in the fixture of Task 11 (title, body, state, owner), with `private`, the read rule
/// `private = false OR owner = user.id`, a field read rule on `state` (only the owner reads it), and a search
/// index of `words` on `title` and `body`. `demo/projects` has no search.
fn ruled_schema() -> Schema {
    let core = format!(
        r#"{{"formatVersion": 6, "collections": {{ "users": {{ "fields": {{}}, "indexes": [], "rules": {{ "read": {{}}, {ALLOW_WRITES} }} }} }} }}"#
    );
    let app = format!(
        r#"{{"formatVersion": 6, "collections": {{
            "projects": {{ "fields": {{ "name": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {{ "read": {{}}, {ALLOW_WRITES} }} }},
            "notes": {{
                "fields": {{
                    "title": {{ "type": "text", "required": true }},
                    "body": {{ "type": "text", "required": false }},
                    "state": {{ "type": "text", "required": false, "read": {{ "owner": {{ "_eq": {{ "_user": "id" }} }} }} }},
                    "owner": {{ "type": "relation", "target": "users", "onDelete": "setNull", "required": false }},
                    "private": {{ "type": "bool", "required": true }}
                }},
                "indexes": [],
                "rules": {{
                    "read": {{ "_or": [{{ "private": {{ "_eq": false }} }}, {{ "owner": {{ "_eq": {{ "_user": "id" }} }} }}] }},
                    {ALLOW_WRITES}
                }},
                "search": {{ "fields": ["title", "body"], "analyzer": "words", "prefixIndex": true }}
            }}
        }} }}"#
    );
    let mut schema = Schema::from_compiled(&PackageName::core(), &core).expect("core schema");
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").expect("package"), &app).expect("app schema")).expect("merge");
    schema.validate().expect("valid");
    schema
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").expect("notes")
}

fn projects() -> CollectionName {
    CollectionName::parse("demo/projects").expect("projects")
}

fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn alice() -> User {
    user("alice")
}

fn bob() -> User {
    user("bob")
}

fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

/// One note of the ruled schema.
struct Note<'a> {
    id: String,
    title: &'a str,
    body: Option<&'a str>,
    state: &'a str,
    owner: &'a str,
    private: bool,
}

fn note<'a>(id: &str, title: &'a str, body: Option<&'a str>, owner: &'a str, private: bool) -> Note<'a> {
    Note { id: test_id(id), title, body, state: "draft", owner, private }
}

/// A database of the ruled schema with the users alice and bob and these notes, inserted by one `with_writer` closure.
fn ruled_db(notes: &[Note<'_>]) -> (tempfile::TempDir, Database) {
    let (dir, db) = search_db(ruled_schema(), Options::default());
    insert(&db, notes);
    (dir, db)
}

fn insert(db: &Database, notes: &[Note<'_>]) {
    type Values = (String, String, Option<String>, String, String, bool);
    let rows: Vec<Values> = notes
        .iter()
        .map(|n| (n.id.clone(), n.title.to_owned(), n.body.map(str::to_owned), n.state.to_owned(), test_id(n.owner), n.private))
        .collect();
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        let tx = conn.transaction()?;
        for name in ["alice", "bob"] {
            tx.execute(r#"INSERT OR IGNORE INTO "users" ("id") VALUES (?1)"#, [test_id(name)])?;
        }
        {
            let mut statement = tx.prepare(
                r#"INSERT INTO "demo_notes" ("id", "title", "body", "state", "owner", "private") VALUES (?1, ?2, ?3, ?4, ?5, ?6)"#,
            )?;
            for (id, title, body, state, owner, private) in rows {
                statement.execute(rusqlite::params![id, title, body, state, owner, private])?;
            }
        }
        tx.commit()
    })
    .expect("writer")
    .expect("insert");
}

// ---- The request ----

fn spec(value: serde_json::Value) -> SearchSpec {
    serde_json::from_value(value).expect("a search spec")
}

fn checked_in(db: &Database, collection: &CollectionName, value: serde_json::Value) -> Result<CheckedSearch, SearchError> {
    db.schema().collections[collection].checked_search(collection, &spec(value))
}

fn checked(db: &Database, value: serde_json::Value) -> CheckedSearch {
    checked_in(db, &notes(), value).expect("a valid search")
}

fn order(field: &str, direction: Direction) -> Vec<OrderTerm> {
    vec![OrderTerm { field: field.to_owned(), direction, nulls: Nulls::Last }]
}

fn id_desc() -> Vec<OrderTerm> {
    order("id", Direction::Desc)
}

/// `search` of `text` on `demo/notes` for `user`, in id order descending, under `MAX_SEARCH_OPS`.
fn search(db: &Database, user: &User, text: &str, limit: usize) -> Result<OrderedSnapshot, QueryError> {
    let search = checked(db, json!({ "text": text }));
    db.search(user, &notes(), None, &search, &id_desc(), limit, MAX_SEARCH_OPS)
}

fn ids(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match &row["id"] {
            Value::Text(id) => id.clone(),
            other => panic!("an id that is not text: {other:?}"),
        })
        .collect()
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| test_id(name)).collect()
}

/// The `_snippets` member of a row, as JSON.
fn snippets(row: &Row) -> &serde_json::Value {
    match row.get("_snippets") {
        Some(Value::Json(json)) => json,
        other => panic!("_snippets is not JSON: {other:?}"),
    }
}

// ---- The rows ----

#[test]
fn a_search_gives_the_matching_rows_in_the_order_with_the_end_of_the_window() {
    let mut rows: Vec<Note<'_>> = (1..=5).map(|i| note(&format!("n{i}"), "the fox", None, "alice", false)).collect();
    rows.push(note("n6", "a cat", None, "alice", false));
    let (_dir, db) = ruled_db(&rows);
    let snapshot = search(&db, &alice(), "fox", 2).expect("search");
    assert_eq!(ids(&snapshot.rows), names(&["n5", "n4"]));
    assert_eq!(snapshot.end, WindowEnd::Until(Scalar::Text(test_id("n4"))));
    assert_eq!(snapshot.seq, db.seq().expect("seq"));
    let all = search(&db, &alice(), "fox", 10).expect("search");
    assert_eq!(ids(&all.rows), names(&["n5", "n4", "n3", "n2", "n1"]));
    assert_eq!(all.end, WindowEnd::Open);
}

#[test]
fn a_row_that_matches_and_that_the_user_cannot_read_is_absent() {
    let (_dir, db) = ruled_db(&[note("a1", "fox", None, "alice", false), note("b1", "fox", None, "bob", true)]);
    assert_eq!(ids(&search(&db, &bob(), "fox", 10).expect("bob").rows), names(&["b1", "a1"]));
    assert_eq!(ids(&search(&db, &alice(), "fox", 10).expect("alice").rows), names(&["a1"]));
}

#[test]
fn the_answer_holds_only_fields_version_and_snippets() {
    let (_dir, db) = ruled_db(&[note("a1", "fox", Some("a fox here"), "alice", false), note("b1", "fox", Some("fox"), "bob", false)]);
    let with_snippet = checked(&db, json!({ "text": "fox", "snippets": [{ "field": "body", "tokens": 8 }] }));
    let snapshot = db.search(&alice(), &notes(), None, &with_snippet, &id_desc(), 10, MAX_SEARCH_OPS).expect("search");
    assert_eq!(snapshot.rows.len(), 2);
    let allowed = ["id", "title", "body", "state", "owner", "private", "_version", "_snippets"];
    for row in &snapshot.rows {
        for key in row.keys() {
            assert!(allowed.contains(&key.as_str()), "the key {key} is in a row");
            assert!(!key.starts_with("__"), "the key {key} is in a row");
        }
    }
    let bobs = snapshot.rows.iter().find(|row| row["id"] == text(&test_id("b1"))).expect("bob's note");
    assert!(!bobs.contains_key("state"), "alice reads bob's note without state: {bobs:?}");
    let own = snapshot.rows.iter().find(|row| row["id"] == text(&test_id("a1"))).expect("alice's note");
    assert_eq!(own.get("state"), Some(&text("draft")));
}

#[test]
fn too_many_rows_counts_only_the_rows_that_the_user_can_read() {
    let ids: Vec<String> = (0..10_006).map(|i| format!("t{i:05}")).collect();
    let rows: Vec<Note<'_>> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| if i < 10_001 { note(id, "tie", Some("same"), "bob", true) } else { note(id, "tie", Some("same"), "alice", false) })
        .collect();
    let (_dir, db) = ruled_db(&rows);
    let by_body = order("body", Direction::Asc);
    let tie = checked(&db, json!({ "text": "tie" }));
    let alices = db.search(&alice(), &notes(), None, &tie, &by_body, 1, MAX_SEARCH_OPS).expect("alice");
    assert_eq!(alices.rows.len(), 5);
    let bobs = db.search(&bob(), &notes(), None, &tie, &by_body, 1, MAX_SEARCH_OPS);
    assert!(matches!(bobs, Err(QueryError::TooManyRows { .. })), "{bobs:?}");
}

#[test]
fn a_text_with_no_term_gives_no_row() {
    let (_dir, db) = ruled_db(&[note("a1", "cat", None, "alice", false), note("a2", "dog", None, "alice", false)]);
    for text in ["-fox", "", "   "] {
        let snapshot = search(&db, &alice(), text, 10).expect("search");
        assert!(snapshot.rows.is_empty(), "{text:?}");
        assert_eq!(snapshot.end, WindowEnd::Open, "{text:?}");
        assert_eq!(snapshot.seq, db.seq().expect("seq"));
    }
}

#[test]
fn a_text_of_punctuation_gives_no_row_and_no_error() {
    let (_dir, db) = ruled_db(&[note("a1", "fox ( ) : * ^ !!! - \"", None, "alice", false)]);
    for text in ["!!!", "\"", "-", "( ) : * ^"] {
        let snapshot = search(&db, &alice(), text, 10).unwrap_or_else(|e| panic!("{text:?}: {e}"));
        assert!(snapshot.rows.is_empty(), "{text:?}");
    }
}

#[test]
fn a_filter_on_a_masked_field_and_a_snippet_bind_their_values_in_order() {
    let mut rows = vec![
        note("a1", "fox", Some("fox alpha"), "alice", false),
        note("a2", "fox", Some("fox beta"), "alice", false),
        note("a3", "fox", Some("fox gamma"), "alice", false),
        note("b1", "fox", Some("fox delta"), "bob", false),
        note("a4", "cat", Some("cat epsilon"), "alice", false),
    ];
    rows[1].state = "done";
    let (_dir, db) = ruled_db(&rows);
    let filter: Expr = condition_from_str(r#"{"state": {"_eq": "draft"}}"#).expect("filter");
    let search = checked(&db, json!({ "text": "fox", "snippets": [{ "field": "body", "tokens": 16 }] }));
    let snapshot = db.search(&alice(), &notes(), Some(&filter), &search, &id_desc(), 10, MAX_SEARCH_OPS).expect("search");
    // The model: alice's notes with fox and the state draft; bob's state is hidden from alice, so null.
    assert_eq!(ids(&snapshot.rows), names(&["a3", "a1"]));
    for row in &snapshot.rows {
        let Value::Text(body) = &row["body"] else { panic!("body") };
        let parts: Vec<String> =
            snippets(row)["body"].as_array().expect("parts").iter().map(|p| p.as_str().expect("text").to_owned()).collect();
        assert_eq!(parts.concat(), *body, "the snippet is of the row");
        assert_eq!(parts[1], "fox");
    }
}

#[test]
fn a_snippet_is_a_list_of_plain_and_hit_parts() {
    let (_dir, db) = ruled_db(&[note("a1", "note", Some("Then the quick brown fox went home"), "alice", false)]);
    let run = |tokens: u32| {
        let search = checked(&db, json!({ "text": "quick fox", "snippets": [{ "field": "body", "tokens": tokens }] }));
        let snapshot = db.search(&alice(), &notes(), None, &search, &id_desc(), 10, MAX_SEARCH_OPS).expect("search");
        snippets(&snapshot.rows[0])["body"].clone()
    };
    assert_eq!(run(16), json!(["Then the ", "quick", " brown ", "fox", " went home"]));
    let short = run(2);
    let parts = short.as_array().expect("parts");
    assert!(parts.iter().step_by(2).any(|p| p.as_str().is_some_and(|p| p.contains('…'))), "{short}");
}

#[test]
fn a_snippet_of_a_field_that_fields_leaves_out_has_no_hit() {
    let (_dir, db) = ruled_db(&[note("a1", "fox", Some("the fox runs"), "alice", false)]);
    let search = checked(&db, json!({ "text": "fox", "fields": ["title"], "snippets": [{ "field": "body", "tokens": 16 }] }));
    let snapshot = db.search(&alice(), &notes(), None, &search, &id_desc(), 10, MAX_SEARCH_OPS).expect("search");
    assert_eq!(ids(&snapshot.rows), names(&["a1"]));
    let parts = snippets(&snapshot.rows[0])["body"].as_array().expect("parts").clone();
    assert_eq!(parts.len(), 1, "no hit part: {parts:?}");
}

#[test]
fn a_null_field_has_no_snippet_key() {
    let (_dir, db) = ruled_db(&[note("a1", "fox", None, "alice", false)]);
    let search = checked(&db, json!({ "text": "fox", "snippets": [{ "field": "body", "tokens": 16 }, { "field": "title", "tokens": 4 }] }));
    let snapshot = db.search(&alice(), &notes(), None, &search, &id_desc(), 10, MAX_SEARCH_OPS).expect("search");
    assert_eq!(snippets(&snapshot.rows[0]), &json!({ "title": ["", "fox", ""] }));
}

#[test]
fn a_search_with_no_snippets_has_no_snippets_key() {
    let (_dir, db) = ruled_db(&[note("a1", "fox", Some("fox"), "alice", false)]);
    let snapshot = search(&db, &alice(), "fox", 10).expect("search");
    assert_eq!(snapshot.rows.len(), 1);
    assert!(!snapshot.rows[0].contains_key("_snippets"));
}

#[test]
fn a_field_value_with_the_mark_characters_gives_text_parts_only() {
    let (_dir, db) = ruled_db(&[note("a1", "fox", Some("odd \u{1}fox\u{2} and \u{1} fox"), "alice", false)]);
    let search = checked(&db, json!({ "text": "fox", "snippets": [{ "field": "body", "tokens": 16 }] }));
    let snapshot = db.search(&alice(), &notes(), None, &search, &id_desc(), 10, MAX_SEARCH_OPS).expect("search");
    for part in snippets(&snapshot.rows[0])["body"].as_array().expect("parts") {
        let part = part.as_str().expect("a part is a string");
        assert!(!part.contains('\u{1}') && !part.contains('\u{2}'), "{part:?}");
    }
}

// ---- The checks of the request ----

/// The `checked_search` error of this request, and its code where the server sends it.
fn refused(db: &Database, value: serde_json::Value) -> SearchError {
    let error = checked_in(db, &notes(), value.clone()).expect_err(&format!("{value} is accepted"));
    assert_eq!(QueryError::InvalidSearch(error.clone()).code(), "invalid_search");
    error
}

#[test]
fn a_text_that_is_too_long_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    assert_eq!(refused(&db, json!({ "text": "a".repeat(257) })), SearchError::TextTooLong { limit: 256 });
}

#[test]
fn a_text_with_a_nul_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    assert_eq!(refused(&db, json!({ "text": "fox\u{0}" })), SearchError::Nul);
}

#[test]
fn a_text_with_17_pieces_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    assert_eq!(refused(&db, json!({ "text": vec!["a"; 17].join(" ") })), SearchError::TooManyTerms { limit: 16 });
}

#[test]
fn empty_fields_are_refused() {
    let (_dir, db) = ruled_db(&[]);
    assert_eq!(refused(&db, json!({ "text": "fox", "fields": [] })), SearchError::NoFields);
}

#[test]
fn a_field_outside_the_index_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    for field in ["state", "nope", "id"] {
        assert_eq!(refused(&db, json!({ "text": "fox", "fields": [field] })), SearchError::UnknownField { field: field.into() });
    }
}

#[test]
fn a_field_given_two_times_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    assert_eq!(refused(&db, json!({ "text": "fox", "fields": ["title", "title"] })), SearchError::DuplicateField { field: "title".into() });
}

#[test]
fn three_snippets_are_refused() {
    let (_dir, db) = ruled_db(&[]);
    let three = json!([{ "field": "title", "tokens": 4 }, { "field": "body", "tokens": 4 }, { "field": "title", "tokens": 8 }]);
    assert_eq!(refused(&db, json!({ "text": "fox", "snippets": three })), SearchError::TooManySnippets { limit: 2 });
}

#[test]
fn a_snippet_of_a_field_outside_the_index_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    let value = json!({ "text": "fox", "snippets": [{ "field": "state", "tokens": 4 }] });
    assert_eq!(refused(&db, value), SearchError::UnknownField { field: "state".into() });
}

#[test]
fn a_snippet_field_given_two_times_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    let value = json!({ "text": "fox", "snippets": [{ "field": "body", "tokens": 4 }, { "field": "body", "tokens": 8 }] });
    assert_eq!(refused(&db, value), SearchError::DuplicateField { field: "body".into() });
}

#[test]
fn a_snippet_of_0_or_65_tokens_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    for tokens in [0, 65] {
        let value = json!({ "text": "fox", "snippets": [{ "field": "body", "tokens": tokens }] });
        assert_eq!(refused(&db, value), SearchError::SnippetTokens { field: "body".into(), tokens, max: 64 });
    }
    checked(&db, json!({ "text": "fox", "snippets": [{ "field": "body", "tokens": 64 }] }));
}

#[test]
fn an_explicit_null_and_an_unknown_key_of_a_request_are_refused() {
    for value in [
        json!({ "text": "fox", "fields": null }),
        json!({ "text": "fox", "snippets": null }),
        json!({ "text": "fox", "rank": true }),
        json!({ "text": "fox", "snippets": [{ "field": "body", "tokens": 4, "mark": "b" }] }),
        json!({ "prefix": true }),
    ] {
        assert!(serde_json::from_value::<SearchSpec>(value.clone()).is_err(), "{value} is read");
    }
}

#[test]
fn a_collection_with_no_search_is_refused() {
    let (_dir, db) = ruled_db(&[]);
    let error = checked_in(&db, &projects(), json!({ "text": "fox" })).expect_err("no index");
    assert_eq!(error, SearchError::NoIndex { collection: "demo/projects".into() });
    // `Database::search` refuses it too, with a search that was checked for another collection.
    let fox = checked(&db, json!({ "text": "fox" }));
    let answer = db.search(&alice(), &projects(), None, &fox, &id_desc(), 10, MAX_SEARCH_OPS);
    assert_eq!(answer, Err(QueryError::InvalidSearch(SearchError::NoIndex { collection: "demo/projects".into() })));
    assert_eq!(answer.expect_err("refused").code(), "invalid_search");
}

#[test]
fn limit_1001_is_invalid_order() {
    let (_dir, db) = ruled_db(&[note("a1", "fox", None, "alice", false)]);
    let answer = search(&db, &alice(), "fox", 1001);
    assert!(matches!(answer, Err(QueryError::InvalidOrder(_))), "{answer:?}");
    search(&db, &alice(), "fox", 1000).expect("1000 is the most");
}

#[test]
fn debug_of_a_request_holds_no_text() {
    let (_dir, db) = ruled_db(&[]);
    let value = json!({ "text": "zebra-secret", "prefix": true, "fields": ["title"], "snippets": [{ "field": "body", "tokens": 4 }] });
    let request = spec(value.clone());
    let checked = checked(&db, value);
    for shown in [format!("{request:?}"), format!("{checked:?}"), format!("{request:#?}"), format!("{checked:#?}")] {
        assert!(!shown.contains("zebra") && !shown.contains("secret"), "{shown}");
    }
    assert_eq!((checked.has_term(), checked.terms(), checked.snippets()), (true, 1, 1));
}

#[test]
fn a_short_trigram_term_is_ignored_and_named() {
    let (_dir, db) = search_db(notes_schema(Analyzer::Trigram), Options::default());
    let id = test_id("n1");
    db.with_writer(move |conn| conn.execute(r#"INSERT INTO "demo_notes" ("id", "title") VALUES (?1, 'the fox jumps')"#, [id]))
        .expect("writer")
        .expect("insert");
    let run = |text: &str| {
        let search = checked(&db, json!({ "text": text }));
        let snapshot = db.search(&alice(), &notes(), None, &search, &id_desc(), 10, MAX_SEARCH_OPS).expect("search");
        (snapshot.rows.len(), search.ignored().to_vec())
    };
    assert_eq!(run("fox zz"), (1, vec!["zz".to_owned()]));
    assert_eq!(run("fox -ox"), (1, vec!["ox".to_owned()]));
    assert_eq!(run("zz"), (0, vec!["zz".to_owned()]));
    assert_eq!(run("fox zzz"), (0, Vec::new()));
    assert_eq!(run("z fox -ab"), (1, vec!["z".to_owned(), "ab".to_owned()]), "in the order of the text");

    let (_dir, words) = search_db(notes_schema(Analyzer::Words), Options::default());
    assert!(checked(&words, json!({ "text": "fox zz" })).ignored().is_empty());
}

/// Commit k inserts the note `n{k}` with `fox` and the note `c{k}` without it. So at the sequence number
/// `start + s` a search for `fox` gives `n1` to `n{s}`, and nothing else: the rows and `seq` of one answer
/// agree only when they come from one read transaction.
#[test]
fn the_snapshot_and_seq_are_one_read_transaction() {
    let (_dir, db) = ruled_db(&[]);
    let start = db.seq().expect("seq");
    let key = |prefix: &str, k: u64| test_id(&format!("{prefix}{k:04}"));
    let row = |id: String, title: &str| -> Row {
        [
            ("id", text(&id)),
            ("title", text(title)),
            ("body", Value::Null),
            ("state", text("draft")),
            ("owner", text(&test_id("alice"))),
            ("private", Value::Bool(false)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    };
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let writer = ferrobase_spawn::spawn_scoped(scope, || {
            let mut k = 0;
            while !stop.load(Ordering::Relaxed) && k < 900 {
                k += 1;
                let ops = vec![
                    Op::Insert { collection: notes(), row: row(key("n", k), "a fox") },
                    Op::Insert { collection: notes(), row: row(key("c", k), "a cat") },
                ];
                db.write(&alice(), ops).expect("write");
            }
            k
        });
        let (mut checked, mut seen) = (0, std::collections::BTreeSet::new());
        while !writer.is_finished() {
            let search = checked_search(&db);
            let snapshot =
                db.search(&alice(), &notes(), None, &search, &order("id", Direction::Asc), 1000, MAX_SEARCH_OPS).expect("search");
            let s = snapshot.seq - start;
            seen.insert(s);
            let expected: Vec<String> = (1..=s).map(|k| key("n", k)).collect();
            assert_eq!(ids(&snapshot.rows), expected, "seq {}", snapshot.seq);
            checked += 1;
        }
        stop.store(true, Ordering::Relaxed);
        let commits = writer.join().expect("writer");
        assert!(checked > 0 && seen.len() > 1, "the test read {checked} answers at {} numbers of {commits} commits", seen.len());
    });
}

fn checked_search(db: &Database) -> CheckedSearch {
    checked(db, json!({ "text": "fox" }))
}

// ---- The budget (spec 8.7) ----

/// 4000 public notes with `many` and 20 with `few`.
fn budget_db() -> (tempfile::TempDir, Database) {
    let ids: Vec<String> = (0..4020).map(|i| format!("m{i:05}")).collect();
    let rows: Vec<Note<'_>> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| note(id, if i < 4000 { "many words" } else { "few words" }, Some("text"), "alice", false))
        .collect();
    let (dir, db) = ruled_db(&rows);
    assert!(integrity(&db, "demo_notes"));
    (dir, db)
}

fn budgeted(db: &Database, user: &User, text: &str, budget: u64) -> Result<OrderedSnapshot, QueryError> {
    let search = checked(db, json!({ "text": text }));
    db.search(user, &notes(), None, &search, &id_desc(), 50, budget)
}

#[test]
fn a_search_under_the_budget_passes() {
    let (_dir, db) = budget_db();
    assert_eq!(budgeted(&db, &alice(), "few", 100_000).expect("few").rows.len(), 20);
}

#[test]
fn a_search_over_the_budget_is_too_many_rows() {
    let (_dir, db) = budget_db();
    let answer = budgeted(&db, &alice(), "many", 20_000);
    let Err(error @ QueryError::SearchBudget { budget: 20_000, ops }) = answer else { panic!("{answer:?}") };
    assert!(20_000 < ops && ops <= 20_000 + SEARCH_OPS_INTERVAL, "ops {ops}");
    assert_eq!(error.code(), "too_many_rows");
    assert_eq!(error.to_string(), "the search reads too many rows; narrow the search");
    assert_eq!(budgeted(&db, &alice(), "many", MAX_SEARCH_OPS).expect("many").rows.len(), 50);
}

#[test]
fn a_rule_that_refuses_most_rows_does_not_let_a_search_read_past_the_budget() {
    let ids: Vec<String> = (0..4001).map(|i| format!("p{i:05}")).collect();
    let rows: Vec<Note<'_>> =
        ids.iter().enumerate().map(|(i, id)| note(id, "many", None, if i < 4000 { "bob" } else { "alice" }, i < 4000)).collect();
    let (_dir, db) = ruled_db(&rows);
    let answer = budgeted(&db, &alice(), "many", 20_000);
    let Err(QueryError::SearchBudget { budget: 20_000, ops }) = answer else { panic!("{answer:?}") };
    assert!(ops <= 20_000 + SEARCH_OPS_INTERVAL, "ops {ops}");
    assert_eq!(budgeted(&db, &alice(), "many", MAX_SEARCH_OPS).expect("one row").rows.len(), 1);
}

#[test]
fn a_failed_search_leaves_the_reader_usable() {
    let (_dir, db) = budget_db();
    for _ in 0..3 {
        assert!(matches!(budgeted(&db, &alice(), "many", 20_000), Err(QueryError::SearchBudget { .. })));
        assert_eq!(db.query(&alice(), &notes(), None).expect("query").rows.len(), 4020);
        assert_eq!(budgeted(&db, &alice(), "few", MAX_SEARCH_OPS).expect("few").rows.len(), 20);
    }
}

// ---- Each analyzer (Review Focus 5) ----

/// A database of the fixture's schema with `analyzer` and one note for each title; the note ids are `t0`, `t1`, ...
fn analyzer_db(analyzer: Analyzer, titles: &[&str]) -> (tempfile::TempDir, Database) {
    let (dir, db) = search_db(notes_schema(analyzer), Options::default());
    let rows: Vec<(String, String)> =
        titles.iter().enumerate().map(|(i, title)| (test_id(&format!("t{i}")), (*title).to_owned())).collect();
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        for (id, title) in rows {
            conn.execute(r#"INSERT INTO "demo_notes" ("id", "title") VALUES (?1, ?2)"#, [id, title])?;
        }
        Ok(())
    })
    .expect("writer")
    .expect("rows");
    (dir, db)
}

/// The names (`t<i>`) of the notes that `text` finds.
fn found(db: &Database, text: &str, prefix: bool) -> Vec<String> {
    let search = checked(db, json!({ "text": text, "prefix": prefix }));
    let snapshot = db.search(&alice(), &notes(), None, &search, &order("id", Direction::Asc), 100, MAX_SEARCH_OPS);
    let rows = snapshot.unwrap_or_else(|e| panic!("{text:?}: {e}")).rows;
    let all: Vec<String> = (0..10).map(|i| test_id(&format!("t{i}"))).collect();
    ids(&rows).iter().map(|id| format!("t{}", all.iter().position(|a| a == id).expect("a note of the test"))).collect()
}

#[test]
fn words_folds_case_and_diacritics_and_keeps_whole_words() {
    let titles = ["Ünïcödé", "Straße", "foxes", "東京都に住んでいます", "مرحبا بالعالم", "שלום עולם", "🦊 here"];
    let (_dir, db) = analyzer_db(Analyzer::Words, &titles);
    assert_eq!(found(&db, "unicode", false), ["t0"]);
    assert!(found(&db, "STRASSE", false).is_empty(), "ß is not ss");
    assert!(found(&db, "fox", false).is_empty(), "words has no stemmer");
    assert!(found(&db, "東京", false).is_empty(), "a run of CJK characters is one token");
    assert_eq!(found(&db, "مرحبا", false), ["t4"]);
    assert_eq!(found(&db, "שלום", false), ["t5"]);
    // An emoji is a token of the analyzer (each character outside the Basic Multilingual Plane is): it finds the row that
    // holds it, and an emoji that no row holds gives no row and no error.
    assert_eq!(found(&db, "🦊", false), ["t6"]);
    assert!(found(&db, "🐱", false).is_empty());
}

#[test]
fn english_finds_the_stem() {
    let (_dir, db) = analyzer_db(Analyzer::English, &["foxes", "run"]);
    assert_eq!(found(&db, "fox", false), ["t0"]);
    assert_eq!(found(&db, "running", false), ["t1"]);
}

#[test]
fn trigram_finds_substrings_and_ignores_short_terms() {
    let (_dir, db) = analyzer_db(Analyzer::Trigram, &["東京都に住んでいます", "the fox jumps"]);
    assert_eq!(found(&db, "東京都", false), ["t0"]);
    // A quoted term keeps its space: `ox ju` is a substring of `fox jumps`.
    assert_eq!(found(&db, "\"ox ju\"", false), ["t1"]);
    // No `*` with trigram: a prefix search is the same search.
    let index = db.schema().collections[&notes()].search.clone().expect("index");
    let prefixed = engine().condition("demo_notes", &index, &read_text("fox jum", true).expect("text"), Scope::All);
    let [Scalar::Text(text)] = prefixed.params.as_slice() else { panic!("{prefixed:?}") };
    assert!(!text.contains('*'), "{text}");
    assert_eq!(found(&db, "fox jum", true), found(&db, "fox jum", false));
    assert_eq!(found(&db, "fox jum", true), ["t1"]);
    // Fact F25, for the row `the fox jumps`.
    assert!(found(&db, "ox", false).is_empty(), "a term of 2 characters alone gives no row");
    assert_eq!(found(&db, "fox zz", false), ["t1"], "a term of 2 characters beside a longer term is ignored");
    assert!(found(&db, "fox zzz", false).is_empty(), "a term of 3 characters is read");
    assert_eq!(found(&db, "fox -ox", false), ["t1"], "an excluded term of 2 characters is ignored");
}

// ---- A live window and changed ids ----

fn window_of(order: Vec<OrderTerm>, end: WindowEnd) -> Window {
    Window { order, end }
}

fn row_ids(names: &[&str]) -> Vec<RowId> {
    names.iter().map(|name| RowId::from(test_id(name).as_str())).collect()
}

#[test]
fn a_live_window_over_the_budget_is_too_many_rows() {
    let (_dir, db) = budget_db();
    let many = checked(&db, json!({ "text": "many" }));
    let window = window_of(id_desc(), WindowEnd::Open);
    let answer = db.search_window(&alice(), &notes(), None, &many, &window, 20_000);
    let Err(QueryError::SearchBudget { budget: 20_000, ops }) = answer else { panic!("{answer:?}") };
    assert!(ops <= 20_000 + SEARCH_OPS_INTERVAL, "ops {ops}");
    let three = row_ids(&["m00001", "m00002", "m00003"]);
    let rows = db.search_window_ids(&alice(), &notes(), None, &many, &window, &three, 20_000).expect("the id query passes");
    assert_eq!(ids(&rows.rows), names(&["m00001", "m00002", "m00003"]));
}

#[test]
fn the_id_query_keeps_the_window() {
    let rows: Vec<Note<'_>> = (1..=5).map(|i| note(&format!("n{i}"), "fox", None, "alice", false)).collect();
    let (_dir, db) = ruled_db(&rows);
    let fox = checked(&db, json!({ "text": "fox" }));
    let snapshot = db.search(&alice(), &notes(), None, &fox, &id_desc(), 2, MAX_SEARCH_OPS).expect("search");
    assert_eq!(snapshot.end, WindowEnd::Until(Scalar::Text(test_id("n4"))));
    let window = window_of(id_desc(), snapshot.end);
    let all = db.search_window(&alice(), &notes(), None, &fox, &window, MAX_SEARCH_OPS).expect("window");
    assert_eq!(ids(&all.rows), names(&["n4", "n5"]), "in id order");
    let asked = row_ids(&["n5", "n1", "n4", "n5"]);
    let by_ids = db.search_window_ids(&alice(), &notes(), None, &fox, &window, &asked, MAX_SEARCH_OPS).expect("ids");
    assert_eq!(ids(&by_ids.rows), names(&["n4", "n5"]), "n1 is after the end of the window");
}

#[test]
fn an_id_that_does_not_exist_or_that_the_user_cannot_read_gives_no_row() {
    let (_dir, db) =
        ruled_db(&[note("a1", "fox", None, "alice", false), note("b1", "fox", None, "bob", true), note("a2", "cat", None, "alice", false)]);
    let fox = checked(&db, json!({ "text": "fox" }));
    let window = window_of(id_desc(), WindowEnd::Open);
    let asked = row_ids(&["a1", "b1", "a2", "nobody"]);
    let rows = db.search_window_ids(&alice(), &notes(), None, &fox, &window, &asked, MAX_SEARCH_OPS).expect("ids");
    assert_eq!(ids(&rows.rows), names(&["a1"]));
    assert_eq!(rows.seq, db.seq().expect("seq"));
    let none = checked(&db, json!({ "text": "-fox" }));
    let empty = db.search_window_ids(&alice(), &notes(), None, &none, &window, &asked, MAX_SEARCH_OPS).expect("no term");
    assert!(empty.rows.is_empty());
    assert_eq!(empty.seq, db.seq().expect("seq"));
    assert!(db.search_window(&alice(), &notes(), None, &none, &window, MAX_SEARCH_OPS).expect("no term").rows.is_empty());
}

#[test]
fn the_id_query_gives_the_snippets() {
    let (_dir, db) = ruled_db(&[note("a1", "note", Some("Then the quick brown fox went home"), "alice", false)]);
    let search = checked(&db, json!({ "text": "quick fox", "snippets": [{ "field": "body", "tokens": 16 }] }));
    let window = window_of(id_desc(), WindowEnd::Open);
    let rows = db.search_window_ids(&alice(), &notes(), None, &search, &window, &row_ids(&["a1"]), MAX_SEARCH_OPS).expect("ids");
    assert_eq!(snippets(&rows.rows[0])["body"], json!(["Then the ", "quick", " brown ", "fox", " went home"]));
    let all = db.search_window(&alice(), &notes(), None, &search, &window, MAX_SEARCH_OPS).expect("window");
    assert_eq!(all.rows, rows.rows);
}

#[test]
fn a_collection_with_no_search_is_refused_by_the_window_forms() {
    let (_dir, db) = ruled_db(&[]);
    let fox = checked(&db, json!({ "text": "fox" }));
    let window = window_of(id_desc(), WindowEnd::Open);
    let refused = || Err(QueryError::InvalidSearch(SearchError::NoIndex { collection: "demo/projects".into() }));
    assert_eq!(db.search_window(&alice(), &projects(), None, &fox, &window, MAX_SEARCH_OPS).map(|s| s.rows), refused());
    let asked = row_ids(&["a1"]);
    assert_eq!(db.search_window_ids(&alice(), &projects(), None, &fox, &window, &asked, MAX_SEARCH_OPS).map(|s| s.rows), refused());
}
