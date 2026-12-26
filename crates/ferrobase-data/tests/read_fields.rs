//! `fields` of `get` and `find` of server code (lane g123, Task 2): a field list narrows the fields of each row to the
//! listed ones, `id` and `_version`. The read rule, the field read rules, the filter and the order work as in a read with
//! no list.
use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::path::Path;

use ferrobase_data::{
    Authority, CollectionName, Database, Direction, ExpandBound, Expr, FindQuery, MAX_EXPANDED_BYTES, MAX_FIND_ROWS, Nulls, Op, Options,
    OrderTerm, PackageName, QueryError, ReadBound, ReadOptionError, ReadShape, Row, RowId, Schema, User, Value, test_id,
};
use serde_json::json;

use crate::support;

/// The schema of `tests/server_read.rs`: `notes`, whose `secret` is readable by the row's owner and `vault` by an admin.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true, "default": false },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "vault": { "type": "text", "required": false, "read": { "_user": { "role": { "_eq": "admin" } } } },
                "label": { "type": "text", "required": false },
                "other": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "meta": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "private": { "_eq": false } }] },
                "create": {},
                "update": {},
                "delete": {}
            }
        },
        "tagged": {
            "fields": {
                "expand": { "type": "text", "required": false },
                "body": { "type": "text", "required": false, "read": { "expand": { "_eq": "open" } } }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {} }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn bob() -> User {
    ferrobase_data::test_user(test_id("bob"), "member")
}

fn admin() -> User {
    ferrobase_data::test_user(test_id("carol"), "admin")
}

fn open(dir: &Path) -> Database {
    let db =
        Database::open(&dir.join("data"), schema(), Options { durability: ferrobase_data::Durability::Off, ..Options::default() }).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn note(id: &str, owner: &User, extra: &[(&str, Value)]) -> Op {
    let mut row: Row = [("id", text(&test_id(id))), ("owner", text(owner.id.as_str())), ("title", text("t"))]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    row.extend(extra.iter().map(|(key, value)| ((*key).to_string(), value.clone())));
    Op::Insert { collection: notes(), row }
}

/// The `sample` of `tests/server_read.rs`: `a1` (alice's, private, secret "sa", rank 3), `b1` (bob's, public, secret
/// "sb", rank 1), `b2` (bob's, private, secret "sb2", rank 2), each with vault "v"; and a `meta` on each.
fn sample(db: &Database) {
    let vault = ("vault", text("v"));
    let meta = ("meta", Value::Json(json!({ "k": 1 })));
    db.write_as(
        &Authority::Full,
        vec![
            note(
                "a1",
                &alice(),
                &[("private", Value::Bool(true)), ("secret", text("sa")), vault.clone(), ("rank", Value::Int(3)), meta.clone()],
            ),
            note("b1", &bob(), &[("secret", text("sb")), vault.clone(), ("rank", Value::Int(1)), meta.clone()]),
            note("b2", &bob(), &[("private", Value::Bool(true)), ("secret", text("sb2")), vault, ("rank", Value::Int(2)), meta]),
        ],
    )
    .unwrap();
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_string()).collect()
}

fn keys(row: &Row) -> BTreeSet<&str> {
    row.keys().map(String::as_str).collect()
}

fn set<'a>(list: &[&'a str]) -> BTreeSet<&'a str> {
    list.iter().copied().collect()
}

fn id_of(row: &Row) -> String {
    match &row["id"] {
        Value::Text(id) => id.clone(),
        other => panic!("an id: {other:?}"),
    }
}

/// The row of `name` in `rows`.
fn row_of<'a>(rows: &'a [Row], name: &str) -> &'a Row {
    let id = test_id(name);
    rows.iter().find(|row| id_of(row) == id).unwrap_or_else(|| panic!("no row {name}"))
}

/// `find_records_shaped` with no filter, order, limit or expand, and the field list `fields`.
fn find(db: &Database, authority: &Authority, fields: &[&str]) -> Result<Vec<Row>, QueryError> {
    let shape = ReadShape { fields: Some(names(fields)), ..ReadShape::default() };
    db.find_records_shaped(authority, &notes(), &FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape })
}

fn get(db: &Database, authority: &Authority, name: &str, fields: &[&str]) -> Result<Option<Row>, QueryError> {
    db.get_record_shaped(authority, &notes(), &RowId::from(test_id(name).as_str()), Some(&names(fields)), None)
}

#[test]
fn find_with_fields_gives_the_listed_fields_id_and_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::Full, &["title", "meta"]).unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(keys(row), set(&["id", "title", "meta", "_version"]));
    }
    assert_eq!(row_of(&rows, "a1")["meta"], Value::Json(json!({ "k": 1 })));
}

#[test]
fn an_empty_list_gives_id_and_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::Full, &[]).unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(keys(row), set(&["id", "_version"]));
    }
    let row = get(&db, &Authority::Full, "b1", &[]).unwrap().unwrap();
    assert_eq!(keys(&row), set(&["id", "_version"]));
}

#[test]
fn where_and_order_by_can_use_a_field_that_is_not_listed() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let filter: Expr = ferrobase_data::condition_from_str(&json!({ "rank": { "_gt": 1 } }).to_string()).unwrap();
    let order = [OrderTerm { field: "rank".into(), direction: Direction::Desc, nulls: Nulls::Last }];
    let shape = ReadShape { fields: Some(names(&["title"])), ..ReadShape::default() };
    let rows = db
        .find_records_shaped(
            &Authority::Full,
            &notes(),
            &FindQuery { filter: Some(&filter), order: &order, limit: None, expand: None, shape: &shape },
        )
        .unwrap();
    assert_eq!(rows.iter().map(id_of).collect::<Vec<_>>(), vec![test_id("a1"), test_id("b2")]);
    assert!(rows.iter().all(|row| !row.contains_key("rank")), "{rows:?}");
}

#[test]
fn an_unknown_or_duplicate_name_is_invalid_request() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let full = Authority::Full;
    for list in [&["title", "nope"][..], &["title", "title"][..], &["_version", "_version"][..]] {
        let found = find(&db, &full, list).unwrap_err();
        assert_eq!(found.code(), "invalid_request", "find {list:?}: {found}");
        let got = get(&db, &full, "b1", list).unwrap_err();
        assert_eq!(got.code(), "invalid_request", "get {list:?}: {got}");
    }
    // `_version` is accepted with no effect, as `id` is (owner answer O5).
    for row in find(&db, &full, &["_version"]).unwrap() {
        assert_eq!(keys(&row), set(&["id", "_version"]));
    }
    let row = get(&db, &full, "b1", &["_version", "id"]).unwrap().unwrap();
    assert_eq!(keys(&row), set(&["id", "_version"]));
}

#[test]
fn a_hidden_field_in_the_list_is_absent_as_in_a_read_with_no_list() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::User(bob()), &["title", "vault"]).unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|row| !row.contains_key("vault")), "{rows:?}");
    let got = get(&db, &Authority::User(bob()), "b1", &["title", "vault"]).unwrap().unwrap();
    assert!(!got.contains_key("vault"), "{got:?}");
    let rows = find(&db, &Authority::User(admin()), &["title", "vault"]).unwrap();
    assert_eq!(row_of(&rows, "b1").get("vault"), Some(&text("v")));
}

#[test]
fn a_field_rule_sees_its_columns_when_they_are_not_listed() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::User(bob()), &["secret"]).unwrap();
    assert_eq!(row_of(&rows, "b1").get("secret"), Some(&text("sb")));
    assert!(rows.iter().all(|row| !row.contains_key("owner")), "{rows:?}");
    let got = get(&db, &Authority::User(bob()), "b1", &["secret"]).unwrap().unwrap();
    assert_eq!(keys(&got), set(&["id", "secret", "_version"]));
    let rows = find(&db, &Authority::User(alice()), &["secret"]).unwrap();
    assert!(!row_of(&rows, "b1").contains_key("secret"), "{rows:?}");
    assert!(rows.iter().all(|row| !row.contains_key("owner")), "{rows:?}");
}

/// A field named `expand` is a field like any other: when only a read rule reads it, it is a rule column (ruling R4),
/// and the row does not return it. The key `expand` of related records cannot collide with it: `check_reserved` refuses
/// a plan over a collection with such a field.
#[test]
fn a_field_named_expand_that_only_a_rule_reads_is_not_returned() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let tagged = CollectionName::parse("demo/tagged").unwrap();
    let row = |id: &str, tag: &str| Op::Insert {
        collection: tagged.clone(),
        row: [("id", text(&test_id(id))), ("expand", text(tag)), ("body", text("b"))]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    };
    db.write_as(&Authority::Full, vec![row("t1", "open"), row("t2", "shut")]).unwrap();
    let as_bob = Authority::User(bob());
    let shape = ReadShape { fields: Some(names(&["body"])), ..ReadShape::default() };
    let rows = db
        .find_records_shaped(&as_bob, &tagged, &FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape })
        .unwrap();
    assert_eq!(keys(row_of(&rows, "t1")), set(&["id", "body", "_version"]));
    assert_eq!(keys(row_of(&rows, "t2")), set(&["id", "_version"]));
    let t1 = RowId::from(test_id("t1").as_str());
    let got = db.get_record_shaped(&as_bob, &tagged, &t1, Some(&names(&["body"])), None).unwrap().unwrap();
    assert_eq!(keys(&got), set(&["id", "body", "_version"]));
    // Listed, the field is returned.
    let t2 = RowId::from(test_id("t2").as_str());
    let got = db.get_record_shaped(&as_bob, &tagged, &t2, Some(&names(&["expand"])), None).unwrap().unwrap();
    assert_eq!(got.get("expand"), Some(&text("shut")));
}

#[test]
fn get_with_fields_gives_the_listed_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let row = get(&db, &Authority::Full, "a1", &["title"]).unwrap().unwrap();
    assert_eq!(keys(&row), set(&["id", "title", "_version"]));
    assert_eq!(row["title"], text("t"));
}

/// The schema of the expand tests (Task 3), as in `ferrobase-js/tests/reads_of_a_user.rs`: `notes.author` is a forward
/// relation to `authors`, and `comments.note` (with an index) makes `comments_via_note` a back relation of `notes`.
/// `authors.secret` is readable only by the author's owner.
const EXPAND_SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "authors": {
            "fields": {
                "name": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {} }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["author"], "unique": false }],
            "rules": { "read": {}, "create": {} }
        },
        "comments": {
            "fields": {
                "body": { "type": "text", "required": true },
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": { "read": {}, "create": {} }
        }
    }
}"#;

fn expand_schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), EXPAND_SCHEMA).unwrap()
}

fn in_demo(short: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{short}")).unwrap()
}

/// A database of `EXPAND_SCHEMA` with authors `A1` (alice's, secret "sa") and `A2` (bob's, secret "sb"), notes `n1` (by
/// A1) and `n2` (by A2), and comments `c1`, `c2` on n1 and `c3` on n2.
fn open_expand(dir: &Path) -> Database {
    let schema = expand_schema();
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.join("data"), schema.clone(), options).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let insert = |short: &str, fields: &[(&str, Value)]| Op::Insert {
        collection: in_demo(short),
        row: fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect(),
    };
    let id = |name: &str| text(&test_id(name));
    let (alice, bob) = (alice(), bob());
    db.write_as(
        &Authority::Full,
        vec![
            insert("authors", &[("id", id("A1")), ("name", text("A1")), ("owner", text(alice.id.as_str())), ("secret", text("sa"))]),
            insert("authors", &[("id", id("A2")), ("name", text("A2")), ("owner", text(bob.id.as_str())), ("secret", text("sb"))]),
            insert("notes", &[("id", id("n1")), ("title", text("t1")), ("author", id("A1"))]),
            insert("notes", &[("id", id("n2")), ("title", text("t2")), ("author", id("A2"))]),
            insert("comments", &[("id", id("c1")), ("body", text("b1")), ("note", id("n1"))]),
            insert("comments", &[("id", id("c2")), ("body", text("b2")), ("note", id("n1"))]),
            insert("comments", &[("id", id("c3")), ("body", text("b3")), ("note", id("n2"))]),
        ],
    )
    .unwrap();
    db
}

/// The node field lists of `find_expanded`: a path and its list.
type NodeLists<'a> = &'a [(&'a str, &'a [&'a str])];

/// A find on `demo/<root>` with the expand paths `paths`, the root list `fields` and the node lists `expand_fields`.
fn find_expanded(
    db: &Database,
    authority: &Authority,
    root: &str,
    paths: &[&str],
    fields: Option<&[&str]>,
    expand_fields: NodeLists<'_>,
) -> Result<Vec<Row>, QueryError> {
    let plan = expand_schema().expand_plan(&in_demo(root), &names(paths)).unwrap();
    let shape = ReadShape {
        fields: fields.map(names),
        expand_fields: expand_fields.iter().map(|(path, list)| ((*path).to_string(), names(list))).collect(),
        ..ReadShape::default()
    };
    let query = FindQuery { filter: None, order: &[], limit: None, expand: Some(&plan), shape: &shape };
    db.find_records_shaped(authority, &in_demo(root), &query)
}

/// The `expand` object of `row`.
fn expand_of(row: &Row) -> &serde_json::Map<String, serde_json::Value> {
    match row.get("expand") {
        Some(Value::Json(serde_json::Value::Object(object))) => object,
        other => panic!("no expand object: {other:?}"),
    }
}

fn json_keys(value: &serde_json::Value) -> BTreeSet<&str> {
    value.as_object().unwrap_or_else(|| panic!("an object: {value}")).keys().map(String::as_str).collect()
}

#[test]
fn an_expand_node_with_fields_gives_only_its_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let rows = find_expanded(&db, &Authority::Full, "notes", &["author"], None, &[("author", &["name"])]).unwrap();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(json_keys(&expand_of(row)["author"]), set(&["id", "name", "_version"]), "{row:?}");
    }
    assert_eq!(expand_of(row_of(&rows, "n1"))["author"]["name"], json!("A1"));
    // A back node: the comments keep no `note`, which the node selects to group its rows (ruling R6).
    let lists: NodeLists<'_> = &[("comments_via_note", &["body"])];
    let rows = find_expanded(&db, &Authority::Full, "notes", &["comments_via_note"], None, lists).unwrap();
    let mut seen = 0;
    for row in &rows {
        for comment in expand_of(row)["comments_via_note"].as_array().unwrap() {
            assert_eq!(json_keys(comment), set(&["id", "body", "_version"]), "{row:?}");
            seen += 1;
        }
    }
    assert_eq!(seen, 3);
    let n1 = expand_of(row_of(&rows, "n1"))["comments_via_note"].as_array().unwrap();
    assert_eq!(n1.iter().map(|comment| &comment["body"]).collect::<Vec<_>>(), vec![&json!("b1"), &json!("b2")]);
}

/// Ruling R6 at the root: the root selects the forward link field of the plan, which drives the expansion, and strips it
/// when it is not listed.
#[test]
fn a_link_field_that_is_not_listed_drives_the_expand_and_is_not_returned() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let rows = find_expanded(&db, &Authority::Full, "notes", &["author"], Some(&["title"]), &[]).unwrap();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(keys(row), set(&["id", "title", "_version", "expand"]), "{row:?}");
    }
    assert_eq!(expand_of(row_of(&rows, "n1"))["author"]["name"], json!("A1"));
    assert_eq!(expand_of(row_of(&rows, "n2"))["author"]["name"], json!("A2"));
}

#[test]
fn a_listed_node_still_reads_the_link_of_its_child() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let rows = find_expanded(&db, &Authority::Full, "comments", &["note.author"], None, &[("note", &["title"])]).unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(json_keys(&expand_of(row)["note"]), set(&["id", "title", "_version", "expand"]), "{row:?}");
    }
    assert_eq!(expand_of(row_of(&rows, "c1"))["note"]["expand"]["author"]["name"], json!("A1"));
    assert_eq!(expand_of(row_of(&rows, "c3"))["note"]["expand"]["author"]["name"], json!("A2"));
    // The author node has no list of its own: it comes in full.
    let author = &expand_of(row_of(&rows, "c1"))["note"]["expand"]["author"];
    assert_eq!(json_keys(author), set(&["id", "name", "owner", "secret", "_version"]));
}

/// Ruling R6 below the first level: a node at depth 2 with its own list, and a back node with a list and a child node,
/// give only their listed fields. No link column that is not listed is returned, and `expand` is there where a child is.
#[test]
fn deeper_nodes_and_a_back_node_with_a_child_give_only_their_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let lists: NodeLists<'_> = &[("note", &["title"]), ("note.author", &["name"])];
    let rows = find_expanded(&db, &Authority::Full, "comments", &["note.author"], Some(&["body"]), lists).unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(keys(row), set(&["id", "body", "_version", "expand"]), "{row:?}");
        let note = &expand_of(row)["note"];
        assert_eq!(json_keys(note), set(&["id", "title", "_version", "expand"]), "{row:?}");
        assert_eq!(json_keys(&note["expand"]["author"]), set(&["id", "name", "_version"]), "{row:?}");
    }
    // The back node `notes_via_author` groups its rows by `author`, which its list does not hold.
    let paths = &["notes_via_author.comments_via_note"];
    let lists: NodeLists<'_> = &[("notes_via_author", &["title"])];
    let rows = find_expanded(&db, &Authority::Full, "authors", paths, Some(&["name"]), lists).unwrap();
    assert_eq!(rows.len(), 2);
    let mut seen = 0;
    for row in &rows {
        assert_eq!(keys(row), set(&["id", "name", "_version", "expand"]), "{row:?}");
        for note in expand_of(row)["notes_via_author"].as_array().unwrap() {
            assert_eq!(json_keys(note), set(&["id", "title", "_version", "expand"]), "{row:?}");
            // The child has no list: it comes in full.
            for comment in note["expand"]["comments_via_note"].as_array().unwrap() {
                assert_eq!(json_keys(comment), set(&["id", "body", "note", "_version"]), "{row:?}");
                seen += 1;
            }
        }
    }
    assert_eq!(seen, 3);
}

/// A guard: it passes on the stub, which reads every node in full.
#[test]
fn a_node_with_no_list_comes_in_full() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let lists: NodeLists<'_> = &[("comments_via_note", &["body"])];
    let rows = find_expanded(&db, &Authority::Full, "notes", &["author", "comments_via_note"], None, lists).unwrap();
    let author = &expand_of(row_of(&rows, "n1"))["author"];
    assert_eq!(json_keys(author), set(&["id", "name", "owner", "secret", "_version"]));
    assert_eq!(author["secret"], json!("sa"));
}

#[test]
fn an_unknown_field_of_a_node_is_invalid_request() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let error = find_expanded(&db, &Authority::Full, "notes", &["author"], None, &[("author", &["nope"])]).unwrap_err();
    assert_eq!(error.code(), "invalid_request", "{error}");
    assert!(error.to_string().contains("demo/authors"), "{error}");
    let error = find_expanded(&db, &Authority::Full, "notes", &["author"], None, &[("author", &["name", "name"])]).unwrap_err();
    assert_eq!(error.code(), "invalid_request", "{error}");
}

/// Fail closed: a list of a path that the plan does not hold, a path with two lists, and node lists with no expand are
/// refused, never read as a full node.
#[test]
fn a_node_list_that_does_not_fit_the_plan_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let error = find_expanded(&db, &Authority::Full, "notes", &["author"], None, &[("comments_via_note", &["body"])]).unwrap_err();
    assert!(matches!(error, QueryError::Internal(_)), "{error:?}");
    let twice: NodeLists<'_> = &[("author", &["name"]), ("author", &["owner"])];
    let error = find_expanded(&db, &Authority::Full, "notes", &["author"], None, twice).unwrap_err();
    assert_eq!(error.code(), "invalid_request", "{error}");
    let shape = ReadShape { expand_fields: vec![("author".into(), names(&["name"]))], ..ReadShape::default() };
    let query = FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape };
    let error = db.find_records_shaped(&Authority::Full, &in_demo("notes"), &query).unwrap_err();
    assert!(matches!(error, QueryError::Internal(_)), "{error:?}");
}

/// A guard: it passes on the stub. A listed field that the user may not read is absent, as in a read with no list, and
/// the rule column `owner` that judges it is not returned (ruling R4).
#[test]
fn a_hidden_field_of_a_node_is_absent_for_a_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let rows = find_expanded(&db, &Authority::User(bob()), "notes", &["author"], None, &[("author", &["secret"])]).unwrap();
    let alices = &expand_of(row_of(&rows, "n1"))["author"];
    assert_eq!(json_keys(alices), set(&["id", "_version"]), "{alices}");
    let bobs = &expand_of(row_of(&rows, "n2"))["author"];
    assert_eq!(json_keys(bobs), set(&["id", "secret", "_version"]), "{bobs}");
    assert_eq!(bobs["secret"], json!("sb"));
}

// Task 7: `maxBytes` of a find (rulings R7, R9, R10; owner answer O6).

/// The stored bytes of `row` as the read selected it: the byte length of a text, 8 for an integer or a boolean (SQLite
/// stores it as an integer), 0 for null.
fn stored_bytes(row: &Row) -> u64 {
    row.values()
        .map(|value| match value {
            Value::Null => 0,
            Value::Bool(_) | Value::Int(_) | Value::Real(_) => 8,
            Value::Text(text) => text.len() as u64,
            Value::Json(json) => panic!("the maxBytes tests write no json value: {json}"),
            Value::StoredJson(json) => panic!("the maxBytes tests write no json value: {}", json.text()),
        })
        .sum()
}

/// The notes `m1`, `m2`, `m3` of alice, each with a `label` of 1,000 bytes; then each row of a full read, in id order.
fn wide_notes(db: &Database) -> Vec<Row> {
    let label = "l".repeat(1_000);
    db.write_as(&Authority::Full, ["m1", "m2", "m3"].iter().map(|name| note(name, &alice(), &[("label", text(&label))])).collect())
        .unwrap();
    let rows = db
        .find_records_shaped(
            &Authority::Full,
            &notes(),
            &FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &ReadShape::default() },
        )
        .unwrap();
    assert_eq!(rows.len(), 3);
    rows
}

/// A find with full authority, the field list `fields`, the limit `limit` and `maxBytes` `max_bytes`.
fn find_max(db: &Database, fields: Option<&[&str]>, limit: Option<usize>, max_bytes: u64) -> Result<Vec<Row>, QueryError> {
    let shape = ReadShape { fields: fields.map(names), max_bytes: Some(max_bytes), ..ReadShape::default() };
    db.find_records_shaped(&Authority::Full, &notes(), &FindQuery { filter: None, order: &[], limit, expand: None, shape: &shape })
}

fn ids_of(rows: &[Row]) -> Vec<String> {
    rows.iter().map(id_of).collect()
}

#[test]
fn find_with_max_bytes_gives_the_rows_that_fit() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let full = wide_notes(&db);
    let all: u64 = full.iter().map(stored_bytes).sum();
    assert!(all > 3_000, "{all}");
    let rows = find_max(&db, None, None, all).unwrap();
    assert_eq!(rows, full);
}

#[test]
fn rows_past_max_bytes_are_result_too_large() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let full = wide_notes(&db);
    let (first, second) = (stored_bytes(&full[0]), stored_bytes(&full[1]));
    let error = find_max(&db, None, None, first + 1).unwrap_err();
    assert_eq!(error, QueryError::ResultTooLarge { bound: max_bytes_bound(first + 1), next_bytes: second });
    assert_eq!(error.code(), "result_too_large");
    let message = error.to_string();
    assert!(message.contains("maxBytes") && message.contains(&second.to_string()), "{message}");
    for row in &full {
        assert!(!message.contains(&id_of(row)), "{message}");
    }
}

#[test]
fn the_first_row_alone_above_max_bytes_is_result_too_large() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let full = wide_notes(&db);
    let first = stored_bytes(&full[0]);
    let error = find_max(&db, None, None, first - 1).unwrap_err();
    assert_eq!(error, QueryError::ResultTooLarge { bound: max_bytes_bound(first - 1), next_bytes: first });
    // A limit that stops the read before a row that does not fit is no error.
    let rows = find_max(&db, None, Some(1), first).unwrap();
    assert_eq!(ids_of(&rows), ids_of(&full[..1]));
}

#[test]
fn max_bytes_with_fields_measures_only_the_selected_columns() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let full = wide_notes(&db);
    let all: u64 = full.iter().map(stored_bytes).sum();
    // The label is 1,000 of the bytes of each row: the full read does not fit in a third of them.
    let bound = all / 3;
    assert_eq!(find_max(&db, None, None, bound).map_err(|error| error.code()), Err("result_too_large"));
    let rows = find_max(&db, Some(&["title"]), None, bound).unwrap();
    assert_eq!(ids_of(&rows), ids_of(&full));
    for row in &rows {
        assert_eq!(keys(row), set(&["id", "title", "_version"]));
    }
    // The bound is the stored bytes of `id`, `title` and `_version`: one byte less refuses the last row.
    let listed: u64 = rows.iter().map(stored_bytes).sum();
    let error = find_max(&db, Some(&["title"]), None, listed - 1).unwrap_err();
    assert_eq!(error, QueryError::ResultTooLarge { bound: max_bytes_bound(listed - 1), next_bytes: stored_bytes(&rows[2]) });
}

#[test]
fn max_bytes_out_of_range_or_with_expand_is_invalid_request() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    wide_notes(&db);
    let max = 9_007_199_254_740_991;
    for bytes in [0, max + 1] {
        let error = find_max(&db, None, None, bytes).unwrap_err();
        assert_eq!(error, QueryError::InvalidReadOption(ReadOptionError::MaxBytesRange { max }), "{bytes}");
        assert_eq!(error.code(), "invalid_request");
    }
    assert_eq!(find_max(&db, None, None, max).map(|rows| rows.len()), Ok(3));
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let plan = expand_schema().expand_plan(&in_demo("notes"), &names(&["author"])).unwrap();
    let shape = ReadShape { max_bytes: Some(1 << 20), ..ReadShape::default() };
    let query = FindQuery { filter: None, order: &[], limit: None, expand: Some(&plan), shape: &shape };
    let error = db.find_records_shaped(&Authority::Full, &in_demo("notes"), &query).unwrap_err();
    assert_eq!(error, QueryError::InvalidReadOption(ReadOptionError::MaxBytesWithExpand));
    assert_eq!(error.code(), "invalid_request");
}

/// Task 7 review: with no `limit`, a `maxBytes` that holds every row still gives `too_many_rows` for more than
/// `MAX_FIND_ROWS` rows. The byte bound is checked first, row by row; the row count after the read.
#[test]
fn max_bytes_with_no_limit_and_too_many_rows_is_too_many_rows() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let rows = MAX_FIND_ROWS + 1;
    for first in (0..rows).step_by(1_000) {
        db.write_as(&Authority::Full, (first..rows.min(first + 1_000)).map(|n| note(&format!("r{n}"), &alice(), &[])).collect()).unwrap();
    }
    let error = find_max(&db, Some(&["title"]), None, 1 << 30).unwrap_err();
    assert_eq!(error, QueryError::TooManyRows { limit: MAX_FIND_ROWS });
    assert_eq!(find_max(&db, Some(&["title"]), Some(MAX_FIND_ROWS), 1 << 30).map(|rows| rows.len()), Ok(MAX_FIND_ROWS));
}

// Task 8: the default byte bound of a find and a get of server code (owner answer O3, ruling T8-a and its owner change).

fn memory(bytes: u64) -> Option<NonZeroU64> {
    NonZeroU64::new(bytes)
}

fn max_bytes_bound(bytes: u64) -> ReadBound {
    ReadBound::MaxBytes(NonZeroU64::new(bytes).unwrap())
}

fn default_bound(bytes: u64, share: u64) -> ReadBound {
    ReadBound::Default { bytes: NonZeroU64::new(bytes).unwrap(), share }
}

/// A find with full authority, the field list `fields`, `maxBytes` `max_bytes` and the call memory `memory_bytes`.
fn find_in_call(db: &Database, fields: Option<&[&str]>, max_bytes: Option<u64>, memory_bytes: u64) -> Result<Vec<Row>, QueryError> {
    let shape = ReadShape { fields: fields.map(names), max_bytes, memory_bytes: memory(memory_bytes), ..ReadShape::default() };
    db.find_records_shaped(&Authority::Full, &notes(), &FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape })
}

#[test]
fn a_find_with_no_max_bytes_is_bounded_by_a_quarter_of_the_call_memory() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let full = wide_notes(&db);
    let (first, second) = (stored_bytes(&full[0]), stored_bytes(&full[1]));
    let all: u64 = full.iter().map(stored_bytes).sum();
    assert_eq!(
        find_in_call(&db, None, None, (first + 1) * 4),
        Err(QueryError::ResultTooLarge { bound: default_bound(first + 1, 4), next_bytes: second })
    );
    assert_eq!(find_in_call(&db, None, None, all * 4), Ok(full.clone()));
    // A field list makes the rows small: the same call memory holds them all.
    assert_eq!(find_in_call(&db, Some(&["title"]), None, (first + 1) * 4).map(|rows| rows.len()), Ok(3));
    // A read of Rust code has no call memory and no default bound.
    let shape = ReadShape::default();
    let query = FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape };
    assert_eq!(db.find_records_shaped(&Authority::Full, &notes(), &query), Ok(full));
}

#[test]
fn max_bytes_may_pass_the_default_but_not_the_call_memory() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let full = wide_notes(&db);
    let all: u64 = full.iter().map(stored_bytes).sum();
    // The default (a quarter) holds one row; an explicit maxBytes of all the rows is below the memory.
    let call = (stored_bytes(&full[0]) + 1) * 4;
    assert!(all <= call, "{all} {call}");
    assert_eq!(find_in_call(&db, None, None, call).map_err(|error| error.code()), Err("result_too_large"));
    assert_eq!(find_in_call(&db, None, Some(all), call).map(|rows| rows.len()), Ok(3));
    assert_eq!(find_in_call(&db, None, Some(call), call).map(|rows| rows.len()), Ok(3));
    let error = find_in_call(&db, None, Some(call + 1), call);
    assert_eq!(error, Err(QueryError::InvalidReadOption(ReadOptionError::MaxBytesAboveMemory { memory_bytes: call })));
    let error = error.unwrap_err();
    assert_eq!(error.code(), "invalid_request");
    assert!(error.to_string().contains(&format!("at most {call}, the memory limit of the call")), "{error}");
}

#[test]
fn a_get_is_bounded_by_a_quarter_of_the_call_memory() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let full = wide_notes(&db);
    let bytes = stored_bytes(&full[0]);
    let m1 = RowId::from(test_id("m1").as_str());
    let get = |fields: Option<&[&str]>, memory_bytes: u64| {
        let fields = fields.map(names);
        db.get_record_shaped(&Authority::Full, &notes(), &m1, fields.as_deref(), memory(memory_bytes))
    };
    assert_eq!(get(None, bytes * 4), Ok(Some(full[0].clone())));
    assert_eq!(get(None, (bytes - 1) * 4), Err(QueryError::ResultTooLarge { bound: default_bound(bytes - 1, 4), next_bytes: bytes }));
    assert_eq!(get(Some(&["title"]), (bytes - 1) * 4).map(|row| row.map(|row| keys(&row).len())), Ok(Some(3)));
    let none = db.get_record_shaped(&Authority::Full, &notes(), &RowId::from(test_id("nope").as_str()), None, memory(4));
    assert_eq!(none, Ok(None));
    // The read rule is in the SQL: a row that the user may not read is never measured, so the bound tells nothing of it.
    db.write_as(&Authority::Full, vec![note("p1", &alice(), &[("private", Value::Bool(true)), ("label", text(&"l".repeat(1_000)))])])
        .unwrap();
    let p1 = RowId::from(test_id("p1").as_str());
    assert_eq!(db.get_record_shaped(&Authority::User(bob()), &notes(), &p1, None, memory(4)), Ok(None));
    let alice_reads = db.get_record_shaped(&Authority::User(alice()), &notes(), &p1, None, memory(4));
    assert_eq!(alice_reads.map_err(|error| error.code()), Err("result_too_large"));
}

/// `EXPAND_SCHEMA` with one more author `big` whose name has `name_bytes` bytes and one more note `nb` by it.
fn open_expand_with_big_author(dir: &Path, name_bytes: usize) -> Database {
    let db = open_expand(dir);
    let insert = |short: &str, fields: &[(&str, Value)]| Op::Insert {
        collection: in_demo(short),
        row: fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect(),
    };
    db.write_as(
        &Authority::Full,
        vec![
            insert("authors", &[("id", text(&test_id("big"))), ("name", text(&"x".repeat(name_bytes))), ("owner", text("o"))]),
            insert("notes", &[("id", text(&test_id("nb"))), ("title", text("tb")), ("author", text(&test_id("big")))]),
        ],
    )
    .unwrap();
    db
}

/// A find of `demo/notes` with the expand paths `paths` in a call of `memory_bytes` (`None`: a read of Rust code).
fn find_notes_expanded(db: &Database, paths: &[&str], memory_bytes: Option<u64>) -> Result<Vec<Row>, QueryError> {
    let plan = expand_schema().expand_plan(&in_demo("notes"), &names(paths)).unwrap();
    let shape = ReadShape { memory_bytes: memory_bytes.and_then(NonZeroU64::new), ..ReadShape::default() };
    let query = FindQuery { filter: None, order: &[], limit: None, expand: Some(&plan), shape: &shape };
    db.find_records_shaped(&Authority::Full, &in_demo("notes"), &query)
}

/// Ruling T8-a: with `expand`, the root rows are bounded by an eighth of the call memory.
#[test]
fn the_root_rows_of_a_find_with_expand_are_bounded_by_an_eighth_of_the_call_memory() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let shape = ReadShape::default();
    let plain = db
        .find_records_shaped(
            &Authority::Full,
            &in_demo("notes"),
            &FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape },
        )
        .unwrap();
    let (first, second) = (stored_bytes(&plain[0]), stored_bytes(&plain[1]));
    let found = find_notes_expanded(&db, &["author"], Some((first + 1) * 8));
    assert_eq!(found, Err(QueryError::ResultTooLarge { bound: default_bound(first + 1, 8), next_bytes: second }));
    assert_eq!(find_notes_expanded(&db, &["author"], Some(1 << 20)).map(|rows| rows.len()), Ok(2));
}

/// Task 8 round 2: with no `maxBytes`, the message names the default read bound and its share of the call memory (a
/// quarter for a find and a get, an eighth for the root rows of a find with `expand`), never a `maxBytes` that the
/// caller did not give. With `maxBytes`, it names `maxBytes`.
#[test]
fn the_message_of_the_default_bound_names_the_default_read_bound() {
    let message = |found: Result<usize, QueryError>| found.map_err(|error| error.to_string()).unwrap_err();
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let full = wide_notes(&db);
    let first = stored_bytes(&full[0]);
    let call = (first + 1) * 4;
    let default = message(find_in_call(&db, None, None, call).map(|rows| rows.len()));
    let named = format!("the default read bound {} (call memory / 4)", first + 1);
    assert!(default.contains(&named) && !default.contains("maxBytes"), "{default}");
    let explicit = message(find_in_call(&db, None, Some(first + 1), call).map(|rows| rows.len()));
    assert!(explicit.contains(&format!("maxBytes {}", first + 1)) && !explicit.contains("default"), "{explicit}");
    let m1 = RowId::from(test_id("m1").as_str());
    let got = message(db.get_record_shaped(&Authority::Full, &notes(), &m1, None, memory((first - 1) * 4)).map(|row| row.iter().len()));
    let named = format!("the default read bound {} (call memory / 4)", first - 1);
    assert!(got.contains(&named) && !got.contains("maxBytes"), "{got}");
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand(dir.path());
    let shape = ReadShape::default();
    let query = FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape };
    let plain = db.find_records_shaped(&Authority::Full, &in_demo("notes"), &query).unwrap();
    let first = stored_bytes(&plain[0]);
    let expanded = message(find_notes_expanded(&db, &["author"], Some((first + 1) * 8)).map(|rows| rows.len()));
    let named = format!("the default read bound {} (call memory / 8)", first + 1);
    assert!(expanded.contains(&named) && !expanded.contains("maxBytes"), "{expanded}");
}

/// Owner change to ruling T8-a (a): the related rows of a find with `expand` are bounded by an eighth of the call memory.
/// A node above it is the catchable `result_too_large` that names the path and the bound, never a node that is left
/// out with no error.
#[test]
fn an_expand_node_above_an_eighth_of_the_call_memory_is_result_too_large() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_expand_with_big_author(dir.path(), 10_000);
    let call = 8 * 4_096;
    let found = find_notes_expanded(&db, &["author"], Some(call)).map(|rows| rows.len());
    let bound = ExpandBound::Bytes(4_096);
    assert_eq!(found, Err(QueryError::ExpandTooLarge { path: "author".into(), bound }));
    let error = QueryError::ExpandTooLarge { path: "author".into(), bound };
    assert_eq!(error.code(), "result_too_large");
    let message = error.to_string();
    assert!(message.contains("\"author\"") && message.contains("4096 bytes"), "{message}");
    // With more memory, the same read gives the node.
    let rows = find_notes_expanded(&db, &["author"], Some(8 << 20)).unwrap();
    assert_eq!(expand_of(row_of(&rows, "nb"))["author"]["name"].as_str().map(str::len), Some(10_000));
}

/// Owner change to ruling T8-a (b): the old bound of every expansion, `MAX_EXPANDED_BYTES`, is an error for a find of
/// server code too, also with no call memory (a read of Rust code) and with a call memory whose eighth is larger.
#[test]
fn an_expand_node_above_max_expanded_bytes_is_result_too_large() {
    let dir = ferrobase_testlog::private_tempdir();
    // One row cannot pass the bound, which is also the store limit of a row: two related rows together pass it.
    let half = MAX_EXPANDED_BYTES / 2;
    let db = open_expand_with_big_author(dir.path(), half);
    let author = [("id", text(&test_id("big2"))), ("name", text(&"y".repeat(half))), ("owner", text("o"))].map(|(f, v)| (f.to_string(), v));
    let note = [("id", text(&test_id("nb2"))), ("title", text("tb2")), ("author", text(&test_id("big2")))].map(|(f, v)| (f.to_string(), v));
    db.write_as(
        &Authority::Full,
        vec![
            Op::Insert { collection: in_demo("authors"), row: author.into_iter().collect() },
            Op::Insert { collection: in_demo("notes"), row: note.into_iter().collect() },
        ],
    )
    .unwrap();
    let bound = ExpandBound::Bytes(MAX_EXPANDED_BYTES);
    for memory_bytes in [None, Some(256 << 20)] {
        let found = find_notes_expanded(&db, &["author"], memory_bytes).map(|rows| rows.len());
        assert_eq!(found, Err(QueryError::ExpandTooLarge { path: "author".into(), bound }), "{memory_bytes:?}");
    }
    // A path whose node fits is read in full: the error is about the path that passed the bound.
    let found = find_notes_expanded(&db, &["comments_via_note"], None).map(|rows| rows.len());
    assert_eq!(found, Ok(4));
}
