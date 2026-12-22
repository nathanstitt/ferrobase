//! The field type `yjs` and the `derived` text fields (plan 2d-3, Task 5; spec 10.1; rulings 10 and 11): the
//! compiled options, each load error, the format, a derived field that no user reads or writes, and the search of
//! a derived field.
use ferrobase_data::{
    AggregateError, AggregateFn, AggregateQuery, Authority, CollectionName, Database, Direction, ExpandLimits, ExprError, Extent,
    Extractor, FieldType, MAX_SEARCH_OPS, Measure, Nulls, Op, Options, OrderError, OrderTerm, PackageName, QueryError, Resume, Row, RowId,
    Schema, SchemaError, SearchSpec, User, Value, WriteError, YjsOptions, YjsText, test_id,
};
use serde_json::json;

use crate::search_fixture::search_db;

/// The fields of `demo/docs` as in spec 10.1: `body` writes its text to the derived `body_text`.
const FIELDS: &str = r#""title": {"type": "text", "required": true},
    "owner": {"type": "text", "required": true},
    "body": {"type": "yjs", "required": true, "protectedKeys": ["clientAuthors", "editEvents"],
             "text": {"field": "body_text", "from": "xmlFragment:prosemirror"}},
    "body_text": {"type": "text", "required": false, "derived": true}"#;

/// The search of `demo/docs`: a derived field may be in it.
const SEARCH: &str = r#"{"fields": ["title", "body_text"], "analyzer": "words", "prefixIndex": true}"#;

/// A compiled schema of `format` with the collection `docs`: these fields, indexes and search (the JSON after
/// `"search":`, or none). Every user reads and writes every row.
fn compiled(format: u32, fields: &str, indexes: &str, search: Option<&str>) -> String {
    let search = search.map(|search| format!(r#", "search": {search}"#)).unwrap_or_default();
    format!(
        r#"{{"formatVersion": {format}, "collections": {{"docs": {{"fields": {{{fields}}}, "indexes": [{indexes}],
        "rules": {{"read": {{}}, "create": {{}}, "update": {{}}, "delete": {{}}}}{search}}}}}}}"#
    )
}

fn parse(json: &str) -> Result<Schema, SchemaError> {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), json)
}

fn schema() -> Schema {
    parse(&compiled(7, FIELDS, "", Some(SEARCH))).unwrap()
}

fn docs() -> CollectionName {
    CollectionName::parse("demo/docs").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

/// The doc `d1` with the document `b1`, and with this `body_text` when given.
fn insert(body_text: Option<&str>) -> Op {
    let mut row =
        row(&[("id", text(&test_id("d1"))), ("title", text("plan")), ("owner", text(&test_id("alice"))), ("body", text(&test_id("b1")))]);
    if let Some(body_text) = body_text {
        row.insert("body_text".into(), text(body_text));
    }
    Op::Insert { collection: docs(), row }
}

fn update(set: &[(&str, Value)]) -> Op {
    Op::Update { collection: docs(), id: RowId::from(test_id("d1").as_str()), set: row(set) }
}

/// A database of `schema()` that holds `d1` with the body text `the quokka sleeps`, written by the server.
fn database() -> (tempfile::TempDir, Database) {
    let (dir, db) = search_db(schema(), Options::default());
    db.system_write(vec![insert(Some("the quokka sleeps"))], |_| Ok(())).unwrap();
    (dir, db)
}

fn has_body_text(row: &Row) -> bool {
    row.contains_key("body_text")
}

#[test]
fn a_yjs_field_compiles() {
    assert_eq!(ferrobase_data::schema::FORMAT_VERSION, 7);
    let schema = schema();
    let fields = &schema.collections[&docs()].fields;
    let body = &fields["body"];
    let wanted = YjsOptions {
        protected_keys: vec!["clientAuthors".into(), "editEvents".into()],
        text: Some(YjsText { field: "body_text".into(), from: Extractor::XmlFragment("prosemirror".into()) }),
    };
    assert_eq!(body.field_type, FieldType::Yjs(wanted));
    assert_eq!((body.field_type.name(), body.field_type.column_type(), body.required, body.derived), ("yjs", "TEXT", true, false));
    assert!(fields["body_text"].derived && fields["body_text"].field_type == FieldType::Text);
    assert!(!fields["title"].derived);
    for (from, extractor) in [
        ("text:t", Extractor::Text("t".into())),
        ("xmlFragment:x", Extractor::XmlFragment("x".into())),
        ("map:m", Extractor::Map("m".into())),
    ] {
        let fields = FIELDS.replace("xmlFragment:prosemirror", from);
        let schema = parse(&compiled(7, &fields, "", None)).unwrap();
        let FieldType::Yjs(options) = &schema.collections[&docs()].fields["body"].field_type else { panic!("not yjs") };
        assert_eq!(options.text.as_ref().map(|text| &text.from), Some(&extractor), "{from}");
    }
    let none = r#""body": {"type": "yjs", "required": true, "protectedKeys": []}"#;
    let schema = parse(&compiled(7, none, "", None)).unwrap();
    assert_eq!(schema.collections[&docs()].fields["body"].field_type, FieldType::Yjs(YjsOptions::default()));
    // The column of the document id holds text.
    let (_dir, db) = database();
    let column: String = db
        .with_writer(|conn| conn.query_row("SELECT type FROM pragma_table_info('demo_docs') WHERE name = 'body'", [], |r| r.get(0)))
        .unwrap()
        .unwrap();
    assert_eq!(column, "TEXT");
}

/// A field of type yjs with these options (the JSON after `"protectedKeys": [...]`, or nothing).
fn yjs(keys: &[String], rest: &str) -> String {
    format!(r#"{{"type": "yjs", "required": true, "protectedKeys": {}{rest}}}"#, json!(keys))
}

fn names(count: usize, bytes: usize) -> Vec<String> {
    (0..count).map(|i| format!("{i:0>bytes$}")).collect()
}

/// A case of `each_bad_yjs_option_is_refused`: the fields, the indexes, the search, the code, the field at fault, and a
/// part of the message.
type Case = (String, &'static str, Option<&'static str>, &'static str, &'static str, String);

#[test]
fn each_bad_yjs_option_is_refused() {
    let derived = r#""body_text": {"type": "text", "required": false, "derived": true}"#;
    let with_text = |from: &str| yjs(&[], &format!(r#", "text": {{"field": "body_text", "from": "{from}"}}"#));
    let long = "r".repeat(65);
    let cases: Vec<Case> = vec![
        (
            r#""body": {"type": "yjs", "required": true, "protectedKeys": [], "read": {}}"#.into(),
            "",
            None,
            "yjs_field_rule",
            "body",
            "a yjs field cannot have a field rule".into(),
        ),
        (
            r#""body": {"type": "yjs", "required": true, "protectedKeys": [], "write": {}}"#.into(),
            "",
            None,
            "yjs_field_rule",
            "body",
            "a yjs field cannot have a field rule".into(),
        ),
        (
            format!(r#""body": {}"#, yjs(&[], "")),
            r#"{"fields": ["body"], "unique": false}"#,
            None,
            "schema_invalid",
            "body",
            "an index cannot hold a yjs field".into(),
        ),
        (
            format!(r#""title": {{"type": "text", "required": false}}, "body": {}"#, yjs(&[], "")),
            "",
            Some(r#"{"fields": ["title", "body"], "analyzer": "words", "prefixIndex": false}"#),
            "schema_invalid",
            "body",
            "a search index holds only text fields; this field is of type yjs".into(),
        ),
        (
            format!(r#""body": {}, "other": {}, {derived}"#, with_text("text:a"), with_text("text:b")),
            "",
            None,
            "schema_invalid",
            "body",
            "the yjs field \"other\" also writes its text to \"body_text\"".into(),
        ),
        (
            format!(r#""body": {}"#, with_text("text:a")),
            "",
            None,
            "schema_invalid",
            "body",
            "text.field \"body_text\" must be a text field of this collection with derived: true".into(),
        ),
        (
            format!(r#""body": {}, "body_text": {{"type": "text", "required": false}}"#, with_text("text:a")),
            "",
            None,
            "schema_invalid",
            "body",
            "text.field \"body_text\" must be a text field of this collection with derived: true".into(),
        ),
        (
            r#""body_text": {"type": "text", "required": false, "derived": true, "read": {}}"#.into(),
            "",
            None,
            "schema_invalid",
            "body_text",
            "a derived field cannot have a read rule".into(),
        ),
        (
            r#""body_text": {"type": "text", "required": false, "derived": true, "write": {}}"#.into(),
            "",
            None,
            "schema_invalid",
            "body_text",
            "a derived field cannot have a write rule".into(),
        ),
        (
            r#""body_text": {"type": "text", "required": false, "derived": true, "default": ""}"#.into(),
            "",
            None,
            "schema_invalid",
            "body_text",
            "a derived field cannot have a default".into(),
        ),
        (
            r#""body_text": {"type": "text", "required": true, "derived": true}"#.into(),
            "",
            None,
            "schema_invalid",
            "body_text",
            "a derived field cannot be required".into(),
        ),
        (
            derived.into(),
            r#"{"fields": ["body_text"], "unique": true}"#,
            None,
            "schema_invalid",
            "body_text",
            "a unique index cannot hold a derived field".into(),
        ),
        (format!(r#""body": {}"#, yjs(&names(33, 2), "")), "", None, "schema_invalid", "body", "at most 32 protected keys".into()),
        (format!(r#""body": {}"#, yjs(&[String::new()], "")), "", None, "schema_invalid", "body", "must have 1 to 64 bytes".into()),
        (format!(r#""body": {}"#, yjs(&names(1, 65), "")), "", None, "schema_invalid", "body", "must have 1 to 64 bytes".into()),
        (
            format!(r#""body": {}, {derived}"#, with_text("map:")),
            "",
            None,
            "schema_invalid",
            "body",
            "the root \"\" of the extractor must have 1 to 64 bytes".into(),
        ),
        (
            format!(r#""body": {}, {derived}"#, with_text(&format!("text:{long}"))),
            "",
            None,
            "schema_invalid",
            "body",
            "of the extractor must have 1 to 64 bytes".into(),
        ),
        // Beyond the list of the plan: the checks of a compiled field.
        (
            format!(r#""body": {}, {derived}"#, with_text("html:x")),
            "",
            None,
            "schema_invalid",
            "body",
            "is not text:<root>, xmlFragment:<root> or map:<root>".into(),
        ),
        (
            r#""body": {"type": "yjs", "required": false, "protectedKeys": []}"#.into(),
            "",
            None,
            "schema_invalid",
            "body",
            "a field of type yjs must be required".into(),
        ),
        (
            r#""body": {"type": "yjs", "required": true, "protectedKeys": [], "default": "x"}"#.into(),
            "",
            None,
            "schema_invalid",
            "body",
            "cannot have a default".into(),
        ),
        (r#""body": {"type": "yjs", "required": true}"#.into(), "", None, "schema_invalid", "body", "needs \"protectedKeys\"".into()),
        (
            r#""n": {"type": "int", "required": false, "derived": true}"#.into(),
            "",
            None,
            "schema_invalid",
            "n",
            "only for a field of type text".into(),
        ),
        (
            r#""t": {"type": "text", "required": false, "protectedKeys": []}"#.into(),
            "",
            None,
            "schema_invalid",
            "t",
            "only for a field of type yjs".into(),
        ),
        (
            r#""t": {"type": "text", "required": false, "text": {"field": "t", "from": "text:a"}}"#.into(),
            "",
            None,
            "schema_invalid",
            "t",
            "the key \"text\" is only for a field of type yjs".into(),
        ),
        (
            format!(r#""body": {}"#, yjs(&["a".into(), "b".into(), "a".into()], "")),
            "",
            None,
            "schema_invalid",
            "body",
            "the protected key \"a\" is given twice".into(),
        ),
    ];
    // Each case that does not give its refusal is listed, so that one run shows every case that a change breaks.
    let wrong: Vec<String> = cases
        .iter()
        .enumerate()
        .filter_map(|(number, (fields, indexes, search, code, field, message))| {
            let Err(error) = parse(&compiled(7, fields, indexes, *search)) else {
                return Some(format!("case {number}: accepted: {fields} {indexes} {search:?}"));
            };
            let found = match &error {
                SchemaError::Invalid { field, .. } => field.as_deref(),
                SchemaError::YjsFieldRule { field, .. } => Some(field.as_str()),
                _ => None,
            };
            let right = error.code() == *code && found == Some(*field) && error.to_string().contains(message.as_str());
            (!right).then(|| format!("case {number}: {fields}: {error}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    // The twins: each limit at its edge, a derived field in a plain index and in the search, and a yjs field with
    // no text and with the most keys.
    let at_limits = format!(
        r#""title": {{"type": "text", "required": true}}, "body": {}, {derived}, "plain": {}"#,
        yjs(&names(32, 64), &format!(r#", "text": {{"field": "body_text", "from": "map:{}"}}"#, "r".repeat(64))),
        yjs(&names(1, 1), ""),
    );
    let twin = compiled(7, &at_limits, r#"{"fields": ["body_text"], "unique": false}"#, Some(SEARCH));
    parse(&twin).unwrap_or_else(|error| panic!("{twin}: {error}"));
    parse(&compiled(7, FIELDS, "", Some(SEARCH))).unwrap();
}

#[test]
fn format_6_is_refused() {
    let error = parse(&compiled(6, r#""title": {"type": "text", "required": true}"#, "", None)).unwrap_err().to_string();
    assert!(error.contains("formatVersion 6") && error.contains("reads formatVersion 7"), "{error}");
}

#[test]
fn a_derived_field_is_not_sent() {
    let (_dir, db) = search_db(schema(), Options::default());
    let before = db.seq().unwrap();
    db.system_write(vec![insert(Some("the quokka sleeps"))], |_| Ok(())).unwrap();
    let snapshot = db.query(&alice(), &docs(), None).unwrap();
    assert_eq!(snapshot.rows.len(), 1);
    assert!(!has_body_text(&snapshot.rows[0]), "{:?}", snapshot.rows[0]);
    assert_eq!(snapshot.rows[0].get("body"), Some(&text(&test_id("b1"))));
    let Resume::Delta(delta) = db.query_delta(&alice(), &docs(), None, before).unwrap() else { panic!("no delta") };
    assert_eq!(delta.rows.len(), 1);
    assert!(!has_body_text(&delta.rows[0]), "{:?}", delta.rows[0]);
    let id = RowId::from(test_id("d1").as_str());
    let as_user = db.get_record(&Authority::User(alice()), &docs(), &id).unwrap().unwrap();
    assert!(!has_body_text(&as_user), "{as_user:?}");
    assert!(as_user.contains_key("title"), "{as_user:?}");
    // Server code with full authority reads it.
    let full = db.get_record(&Authority::Full, &docs(), &id).unwrap().unwrap();
    assert_eq!(full.get("body_text"), Some(&text("the quokka sleeps")));
    // A filter, an order and an aggregate of a user cannot name it: their results would show the text. The twins
    // name `title`.
    let filter = |field: &str| ferrobase_data::condition_from_str(&json!({ field: { "_eq": "the quokka sleeps" } }).to_string()).unwrap();
    let refused = db.query(&alice(), &docs(), Some(&filter("body_text"))).unwrap_err();
    assert_eq!(refused, QueryError::InvalidExpression(ExprError::HiddenField { field: "body_text".into() }));
    assert!(db.query(&alice(), &docs(), Some(&filter("title"))).is_ok());
    let order = |field: &str| [OrderTerm { field: field.into(), direction: Direction::Asc, nulls: Nulls::Last }];
    let refused = db.query_ordered(&alice(), &docs(), None, &order("body_text"), &Extent::All).unwrap_err();
    assert_eq!(refused, QueryError::InvalidOrder(OrderError::HiddenField { field: "body_text".into() }));
    assert!(db.query_ordered(&alice(), &docs(), None, &order("title"), &Extent::All).is_ok());
    let group = |field: &str| AggregateQuery {
        group_by: vec![field.into()],
        measures: vec![Measure { function: AggregateFn::Count, field: None, name: "count".into() }],
    };
    let refused = db.query_aggregate(&alice(), &docs(), None, &group("body_text")).unwrap_err();
    assert_eq!(refused, QueryError::InvalidAggregate(AggregateError::DerivedField { field: "body_text".into() }));
    assert!(db.query_aggregate(&alice(), &docs(), None, &group("title")).is_ok());
    let max = |field: &str| AggregateQuery {
        group_by: vec![],
        measures: vec![Measure { function: AggregateFn::Max, field: Some(field.into()), name: "longest".into() }],
    };
    let refused = db.query_aggregate(&alice(), &docs(), None, &max("body_text")).unwrap_err();
    assert_eq!(refused, QueryError::InvalidAggregate(AggregateError::DerivedField { field: "body_text".into() }));
    assert!(db.query_aggregate(&alice(), &docs(), None, &max("title")).is_ok());
}

/// `docs` as in `schema()`, and `notes`, each of which links to a doc: for the expanded reads.
const LINKED: &str = r#"{"formatVersion": 7, "collections": {
    "docs": {"fields": {
        "title": {"type": "text", "required": true},
        "body": {"type": "yjs", "required": true, "protectedKeys": [], "text": {"field": "body_text", "from": "text:t"}},
        "body_text": {"type": "text", "required": false, "derived": true}},
        "indexes": [], "rules": {"read": {}, "create": {}, "update": {}, "delete": {}}},
    "notes": {"fields": {
        "doc": {"type": "relation", "target": "docs", "onDelete": "cascade", "required": true}},
        "indexes": [{"fields": ["doc"], "unique": false}], "rules": {"read": {}, "create": {}, "update": {}, "delete": {}}}
}}"#;

#[test]
fn a_keyed_read_and_an_expanded_node_hold_no_derived_field() {
    let (_dir, db) = search_db(parse(LINKED).unwrap(), Options::default());
    let notes = CollectionName::parse("demo/notes").unwrap();
    let doc =
        row(&[("id", text(&test_id("d1"))), ("title", text("plan")), ("body", text(&test_id("b1"))), ("body_text", text("the quokka"))]);
    let note = row(&[("id", text(&test_id("n1"))), ("doc", text(&test_id("d1")))]);
    let ops = vec![Op::Insert { collection: docs(), row: doc }, Op::Insert { collection: notes.clone(), row: note }];
    db.system_write(ops, |_| Ok(())).unwrap();
    // A key subscription by id of docs.
    let key = db.schema().key_field(&docs(), "id").unwrap();
    let keyed = db.query_keys(&alice(), &key, &[RowId::from(test_id("d1").as_str())]).unwrap();
    assert_eq!(keyed.rows.len(), 1);
    assert!(!has_body_text(&keyed.rows[0]) && keyed.rows[0].contains_key("title"), "{:?}", keyed.rows[0]);
    // The doc of each note, as an expanded node: its row does not hold the text.
    let plan = db.schema().expand_plan(&notes, &["doc".to_string()]).unwrap();
    let expanded = db.query_expanded(&alice(), &notes, None, None, &plan, ExpandLimits::default()).unwrap();
    let node = expanded.nodes.first().unwrap_or_else(|| panic!("no node: {expanded:?}"));
    assert_eq!(node.rows.len(), 1);
    assert!(!has_body_text(&node.rows[0]) && node.rows[0].contains_key("title"), "{:?}", node.rows[0]);
}

#[test]
fn a_client_write_of_a_derived_field_is_invalid_row() {
    let (_dir, db) = search_db(schema(), Options::default());
    let refused = |result: Result<u64, WriteError>| match result {
        Err(WriteError::InvalidRow { field, .. }) => assert_eq!(field.as_deref(), Some("body_text")),
        other => panic!("not invalid_row: {other:?}"),
    };
    refused(db.write(&alice(), vec![insert(Some("typed by a client"))]));
    db.write(&alice(), vec![insert(None)]).unwrap();
    refused(db.write(&alice(), vec![update(&[("body_text", text("typed by a client"))])]));
    refused(db.write(&alice(), vec![update(&[("title", text("x")), ("body_text", Value::Null)])]));
    db.write(&alice(), vec![update(&[("title", text("plan 2"))])]).unwrap();
    // The twin: the server writes it.
    db.system_write(vec![update(&[("body_text", text("from the server"))])], |_| Ok(())).unwrap();
    let full = db.get_record(&Authority::Full, &docs(), &RowId::from(test_id("d1").as_str())).unwrap().unwrap();
    assert_eq!(full.get("body_text"), Some(&text("from the server")));
}

#[test]
fn a_change_of_only_the_derived_field_sends_no_change_content() {
    let (_dir, db) = database();
    let old = db.query(&alice(), &docs(), None).unwrap().rows.remove(0);
    db.system_write(vec![update(&[("body_text", text("the quokka wakes"))])], |_| Ok(())).unwrap();
    let new = db.query(&alice(), &docs(), None).unwrap().rows.remove(0);
    assert_ne!(old.get("_version"), new.get("_version"), "the version moves");
    let content =
        |row: &Row| row.iter().filter(|(key, _)| key.as_str() != "_version").map(|(k, v)| (k.clone(), v.clone())).collect::<Row>();
    assert_eq!(content(&old), content(&new), "a user sees the same content");
}

#[test]
fn search_matches_and_snips_a_derived_field() {
    let (_dir, db) = database();
    let spec: SearchSpec = serde_json::from_value(json!({"text": "quokka", "snippets": [{"field": "body_text", "tokens": 8}]})).unwrap();
    let search = db.schema().collections[&docs()].checked_search(&docs(), &spec).unwrap();
    let order = [OrderTerm { field: "id".into(), direction: Direction::Asc, nulls: Nulls::Last }];
    let snapshot = db.search(&alice(), &docs(), None, &search, &order, 10, MAX_SEARCH_OPS).unwrap();
    assert_eq!(snapshot.rows.len(), 1, "the derived field matches");
    let found = &snapshot.rows[0];
    assert!(!has_body_text(found), "{found:?}");
    let Some(Value::Json(snippets)) = found.get("_snippets") else { panic!("no snippets: {found:?}") };
    let parts = snippets["body_text"].as_array().unwrap_or_else(|| panic!("no snippet of body_text: {snippets}"));
    assert!(parts.iter().any(|part| part.as_str().is_some_and(|part| part.contains("quokka"))), "{snippets}");
    let none: SearchSpec = serde_json::from_value(json!({"text": "giraffe"})).unwrap();
    let search = db.schema().collections[&docs()].checked_search(&docs(), &none).unwrap();
    assert!(db.search(&alice(), &docs(), None, &search, &order, 10, MAX_SEARCH_OPS).unwrap().rows.is_empty());
}
