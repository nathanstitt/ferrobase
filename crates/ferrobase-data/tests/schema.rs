//! The compiled schema: what `from_compiled` accepts and refuses, the names, and the checks of the merged schema.
use ferrobase_data::{CollectionName, FieldType, OnDelete, PackageName, Schema, SchemaError, Value};

/// The compiled JSON of the spec's example, as `client/tests/schema.test.ts` gives it.
const EXAMPLE: &str = r#"{
    "formatVersion": 1,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "private": { "type": "bool", "required": false, "default": false },
                "state": { "type": "enum", "values": ["draft", "done"], "required": false, "default": "draft" },
                "due": { "type": "date", "required": false },
                "owner": { "type": "relation", "target": "users", "onDelete": "cascade", "required": true }
            },
            "indexes": [
                { "fields": ["owner"], "unique": false },
                { "fields": ["owner", "title"], "unique": true }
            ],
            "rules": {
                "read": {
                    "or": [
                        { "eq": [{ "field": "private" }, { "value": false }] },
                        { "eq": [{ "field": "owner" }, { "user": "id" }] }
                    ]
                },
                "create": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "update": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "delete": { "eq": [{ "field": "owner" }, { "user": "id" }] }
            }
        }
    }
}"#;

fn package(name: &str) -> PackageName {
    PackageName::parse(name).unwrap()
}

fn address(text: &str) -> CollectionName {
    CollectionName::parse(text).unwrap()
}

/// A compiled schema with one collection `things` that has the given fields, indexes and read rule.
fn one(fields: &str, indexes: &str, read: &str) -> String {
    format!(
        r#"{{"formatVersion":1,"collections":{{"things":{{"fields":{{{fields}}},"indexes":[{indexes}],"rules":{{"read":{read},"create":null,"update":null,"delete":null}}}}}}}}"#
    )
}

/// The error and each of its sources, joined with ": ", as the binary prints it.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn refused(json: &str) -> String {
    match Schema::from_compiled(&package("notes"), json) {
        Ok(schema) => panic!("accepted: {schema:?}"),
        Err(error) => chain(&error),
    }
}

/// The error names the collection `notes/things`, the field, and says what is wrong.
fn refused_field(fields: &str, field: &str, what: &str) {
    let error = refused(&one(fields, "", "null"));
    assert!(error.contains("notes/things"), "{error}");
    assert!(error.contains(&format!("\"{field}\"")), "{error}");
    assert!(error.contains(what), "{error}");
}

/// The core schema with `users`, as Task 9 will compile it.
fn core_users() -> Schema {
    let json = r#"{"formatVersion":1,"collections":{"users":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    Schema::from_compiled(&PackageName::core(), json).unwrap()
}

#[test]
fn the_example_of_the_spec_compiles_with_every_field_option() {
    let schema = Schema::from_compiled(&package("notes"), EXAMPLE).unwrap();
    let notes = &schema.collections[&address("notes/notes")];
    let title = &notes.fields["title"];
    assert_eq!((&title.field_type, title.required, &title.default), (&FieldType::Text, true, &None));
    let private = &notes.fields["private"];
    assert_eq!((&private.field_type, private.required, &private.default), (&FieldType::Bool, false, &Some(Value::Bool(false))));
    assert!(!private.nullable(), "a field with a default is not nullable");
    let state = &notes.fields["state"];
    assert_eq!(state.field_type, FieldType::Enum(vec!["draft".into(), "done".into()]));
    assert_eq!(state.default, Some(Value::Text("draft".into())));
    assert!(notes.fields["due"].nullable());
    assert_eq!(notes.fields["due"].field_type, FieldType::Date);
    assert_eq!(notes.fields["owner"].field_type, FieldType::Relation { target: address("users"), on_delete: OnDelete::Cascade });
    assert!(!notes.fields["owner"].nullable());
    let id = &notes.fields["id"];
    assert_eq!((&id.field_type, id.required), (&FieldType::Text, true), "the model has the implicit id field");
    let indexes: Vec<(Vec<String>, bool)> = notes.indexes.iter().map(|i| (i.fields.clone(), i.unique)).collect();
    assert_eq!(indexes, vec![(vec!["owner".to_string()], false), (vec!["owner".to_string(), "title".to_string()], true)]);
    assert!(notes.rules.read.is_some() && notes.rules.delete.is_some());
}

#[test]
fn the_example_validates_after_a_merge_with_the_core_users() {
    let mut merged = core_users();
    merged.merge(Schema::from_compiled(&package("notes"), EXAMPLE).unwrap()).unwrap();
    merged.validate().unwrap();
}

#[test]
fn a_relation_to_a_collection_that_does_not_exist_is_refused_by_validate() {
    let schema = Schema::from_compiled(&package("notes"), EXAMPLE).unwrap();
    let error = schema.validate().unwrap_err().to_string();
    assert!(error.contains("notes/notes") && error.contains("\"owner\"") && error.contains("\"users\""), "{error}");
}

#[test]
fn a_relation_to_a_collection_of_another_package_is_refused_by_validate() {
    let mut merged = Schema::from_compiled(&package("billing"), &one(r#""amount":{"type":"int","required":true}"#, "", "null")).unwrap();
    let mut notes = Schema::from_compiled(&package("notes"), &one(r#""title":{"type":"text","required":true}"#, "", "null")).unwrap();
    let things = notes.collections.get_mut(&address("notes/things")).unwrap();
    things.fields.get_mut("title").unwrap().field_type =
        FieldType::Relation { target: address("billing/things"), on_delete: OnDelete::Restrict };
    merged.merge(notes).unwrap();
    let error = merged.validate().unwrap_err().to_string();
    assert!(error.contains("notes/things") && error.contains("\"title\"") && error.contains("billing/things"), "{error}");
}

#[test]
fn a_relation_target_resolves_to_the_same_package_first_then_to_core() {
    let json = r#"{"formatVersion":1,"collections":{
        "users":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}},
        "tags":{"fields":{"user":{"type":"relation","target":"users","onDelete":"restrict","required":false},
                          "member":{"type":"relation","target":"members","onDelete":"setNull","required":false}},
                "indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    let schema = Schema::from_compiled(&package("notes"), json).unwrap();
    let tags = &schema.collections[&address("notes/tags")];
    assert_eq!(tags.fields["user"].field_type, FieldType::Relation { target: address("notes/users"), on_delete: OnDelete::Restrict });
    assert_eq!(tags.fields["member"].field_type, FieldType::Relation { target: address("members"), on_delete: OnDelete::SetNull });
}

#[test]
fn an_unknown_format_version_is_refused_and_the_message_names_the_supported_one() {
    let error = refused(r#"{"formatVersion":2,"collections":{}}"#);
    assert!(error.contains('2') && error.contains("formatVersion 1"), "{error}");
    assert!(error.contains("package \"notes\""), "the message names the package whose schema has another version: {error}");
    let error = refused(r#"{"collections":{}}"#);
    assert!(error.contains("formatVersion 1"), "{error}");
}

#[test]
fn an_unknown_type_is_refused() {
    refused_field(r#""size":{"type":"float","required":false}"#, "size", "float");
}

#[test]
fn an_unknown_key_is_refused() {
    let error = refused(&one(r#""size":{"type":"int","required":false,"min":0}"#, "", "null"));
    assert!(error.contains("min"), "{error}");
    let error = refused(r#"{"formatVersion":1,"collections":{},"extra":1}"#);
    assert!(error.contains("extra"), "{error}");
}

#[test]
fn a_bad_field_name_is_refused() {
    for bad in ["Title", "9lives", "_secret", "sqlite_stat", "with-dash", "select", "order", "abort", "current_date"] {
        refused_field(&format!(r#""{bad}":{{"type":"text","required":false}}"#), bad, "name");
    }
}

#[test]
fn a_bad_collection_name_is_refused() {
    for bad in ["Things", "_things", "sqlite_things", "table", "a-b"] {
        let json = format!(
            r#"{{"formatVersion":1,"collections":{{"{bad}":{{"fields":{{}},"indexes":[],"rules":{{"read":null,"create":null,"update":null,"delete":null}}}}}}}}"#
        );
        let error = refused(&json);
        assert!(error.contains(bad), "{error}");
    }
}

#[test]
fn a_declared_id_is_refused() {
    refused_field(r#""id":{"type":"text","required":true}"#, "id", "id");
}

#[test]
fn a_default_of_the_wrong_type_is_refused() {
    refused_field(r#""size":{"type":"int","required":false,"default":"big"}"#, "size", "default");
    refused_field(r#""size":{"type":"int","required":false,"default":1.5}"#, "size", "default");
    refused_field(r#""flag":{"type":"bool","required":false,"default":1}"#, "flag", "default");
    refused_field(r#""title":{"type":"text","required":false,"default":null}"#, "title", "default");
    refused_field(r#""due":{"type":"date","required":false,"default":"today"}"#, "due", "default");
}

/// A default meets the value rules of a row value: the int and date ranges, the enum values, the
/// depth of a json value and text without a NUL character.
#[test]
fn a_default_that_the_write_path_would_refuse_is_refused_with_the_rule() {
    refused_field(r#""size":{"type":"int","required":false,"default":9007199254740992}"#, "size", "9007199254740991");
    refused_field(r#""size":{"type":"int","required":false,"default":-9007199254740992}"#, "size", "9007199254740991");
    refused_field(r#""due":{"type":"date","required":false,"default":8640000000000001}"#, "due", "8640000000000000");
    refused_field(r#""title":{"type":"text","required":false,"default":"a\u0000b"}"#, "title", "NUL");
    refused_field(r#""state":{"type":"enum","values":["a"],"required":false,"default":"b"}"#, "state", "enum");
    let deep = format!("{}1{}", "[".repeat(65), "]".repeat(65));
    refused_field(&format!(r#""data":{{"type":"json","required":false,"default":{deep}}}"#), "data", "64");
    let edge = format!("{}1{}", "[".repeat(64), "]".repeat(64));
    let fields = format!(
        r#""size":{{"type":"int","required":false,"default":9007199254740991}},"due":{{"type":"date","required":false,"default":-8640000000000000}},"data":{{"type":"json","required":false,"default":{edge}}}"#
    );
    Schema::from_compiled(&package("notes"), &one(&fields, "", "null")).unwrap();
}

#[test]
fn defaults_of_every_type_are_kept() {
    let fields = r#""a":{"type":"text","required":false,"default":"x"},"b":{"type":"int","required":true,"default":3},
        "c":{"type":"real","required":false,"default":1},"d":{"type":"date","required":false,"default":0},
        "e":{"type":"json","required":false,"default":{"a":[1,2]}}"#;
    let schema = Schema::from_compiled(&package("notes"), &one(fields, "", "null")).unwrap();
    let things = &schema.collections[&address("notes/things")];
    assert_eq!(things.fields["a"].default, Some(Value::Text("x".into())));
    assert_eq!(things.fields["b"].default, Some(Value::Int(3)));
    assert_eq!(things.fields["c"].default, Some(Value::Real(1.0)), "an integer default of a real field is a real");
    assert_eq!(things.fields["d"].default, Some(Value::Int(0)));
    assert_eq!(things.fields["e"].default, Some(Value::Json(serde_json::json!({"a": [1, 2]}))));
}

#[test]
fn a_default_that_is_not_a_member_of_the_enum_is_refused() {
    refused_field(r#""state":{"type":"enum","values":["draft","done"],"required":false,"default":"gone"}"#, "state", "gone");
}

#[test]
fn an_empty_enum_or_a_duplicate_enum_value_is_refused() {
    refused_field(r#""state":{"type":"enum","values":[],"required":false}"#, "state", "value");
    refused_field(r#""state":{"type":"enum","values":["a","b","a"],"required":false}"#, "state", "\"a\"");
}

#[test]
fn set_null_on_a_field_that_cannot_hold_null_is_refused() {
    refused_field(r#""owner":{"type":"relation","target":"users","onDelete":"setNull","required":true}"#, "owner", "setNull");
    refused_field(
        r#""owner":{"type":"relation","target":"users","onDelete":"setNull","required":false,"default":"u1"}"#,
        "owner",
        // A relation cannot have a default at all, so this field is refused before the setNull check.
        "a relation field cannot have a default",
    );
}

#[test]
fn an_index_on_a_field_that_does_not_exist_or_on_a_json_field_is_refused() {
    let fields = r#""title":{"type":"text","required":false},"data":{"type":"json","required":false}"#;
    let error = refused(&one(fields, r#"{"fields":["nope"],"unique":false}"#, "null"));
    assert!(error.contains("notes/things") && error.contains("\"nope\""), "{error}");
    let error = refused(&one(fields, r#"{"fields":["title","data"],"unique":true}"#, "null"));
    assert!(error.contains("notes/things") && error.contains("\"data\"") && error.contains("json"), "{error}");
}

#[test]
fn two_indexes_on_the_same_ordered_fields_are_refused() {
    let fields = r#""a":{"type":"text","required":false},"b":{"type":"int","required":false}"#;
    for second in [r#"{"fields":["a","b"],"unique":false}"#, r#"{"fields":["a","b"],"unique":true}"#] {
        let error = refused(&one(fields, &format!(r#"{{"fields":["a","b"],"unique":false}},{second}"#), "null"));
        assert!(error.contains("the collection notes/things has two indexes on (a, b)"), "{error}");
    }
    // The other order is another index.
    let indexes = r#"{"fields":["a","b"],"unique":false},{"fields":["b","a"],"unique":false}"#;
    Schema::from_compiled(&package("notes"), &one(fields, indexes, "null")).unwrap();
}

#[test]
fn a_rule_that_fails_the_expression_check_is_refused() {
    let error = refused(&one(r#""title":{"type":"text","required":false}"#, "", r#"{"eq":[{"field":"nope"},{"value":1}]}"#));
    assert!(error.contains("notes/things") && error.contains("read") && error.contains("nope"), "{error}");
}

#[test]
fn merge_refuses_a_collection_that_exists_already() {
    let mut schema = Schema::from_compiled(&package("notes"), &one("", "", "null")).unwrap();
    let again = Schema::from_compiled(&package("notes"), &one("", "", "null")).unwrap();
    assert!(matches!(schema.merge(again), Err(SchemaError::Duplicate(name)) if name == address("notes/things")));
    let other = Schema::from_compiled(&package("billing"), &one("", "", "null")).unwrap();
    schema.merge(other).unwrap();
    assert_eq!(schema.collections.len(), 2);
}

#[test]
fn a_table_name_is_package_underscore_collection_and_a_core_table_has_no_prefix() {
    assert_eq!(address("notes/notes").table(), "notes_notes");
    assert_eq!(address("users").table(), "users");
    assert_eq!(address("notes/notes").package(), Some(&package("notes")));
    assert_eq!(address("users").package(), None);
    assert_eq!(address("notes/tags").short(), "tags");
}

#[test]
fn an_address_prints_and_reads_as_package_slash_collection() {
    assert_eq!(address("notes/notes").to_string(), "notes/notes");
    assert_eq!(address("users").to_string(), "users");
    assert_eq!(serde_json::to_string(&address("notes/notes")).unwrap(), r#""notes/notes""#);
    assert_eq!(serde_json::from_str::<CollectionName>(r#""notes/tags""#).unwrap(), address("notes/tags"));
    assert_eq!("notes/tags".parse::<CollectionName>().unwrap(), address("notes/tags"));
    assert_eq!(CollectionName::try_from("users").unwrap(), address("users"));
}

#[test]
fn an_address_that_does_not_parse_is_refused_with_its_text() {
    for bad in ["", "/", "notes/", "/notes", "a/b/c", "Notes/notes", "my_pkg/notes", "notes/Notes", "notes/_x", "core/users", "9a/b"] {
        let error = CollectionName::parse(bad).unwrap_err().to_string();
        assert!(error.contains(&format!("\"{bad}\"")) || bad.is_empty(), "{bad}: {error}");
        assert!(serde_json::from_str::<CollectionName>(&format!("\"{bad}\"")).is_err(), "{bad}");
    }
}

#[test]
fn a_package_name_has_no_underscore_and_core_is_reserved() {
    assert_eq!(package("notes2").as_str(), "notes2");
    for bad in ["", "my_pkg", "Notes", "2notes", "core", "a-b"] {
        assert!(PackageName::parse(bad).is_err(), "{bad}");
    }
    assert!(PackageName::core().is_core());
    assert!(!package("notes").is_core());
}

#[test]
fn a_table_name_that_sqlite_reserves_is_refused() {
    // The package `sqlite` with the collection `things` makes the table `sqlite_things`, a name that SQLite reserves.
    let error = Schema::from_compiled(&package("sqlite"), &one("", "", "null")).unwrap_err().to_string();
    assert!(error.contains("sqlite_things"), "{error}");
}

/// The keywords that SQLite also takes as a column name in `CREATE TABLE`, through its fallback
/// rule for identifiers (the `%fallback ID` list of SQLite's grammar, and the join keywords). The
/// schema refuses them as names all the same: one simple rule, no surprises.
const FALLBACK: &[&str] = &[
    "ABORT",
    "ACTION",
    "AFTER",
    "ALWAYS",
    "ANALYZE",
    "ASC",
    "ATTACH",
    "BEFORE",
    "BEGIN",
    "BY",
    "CASCADE",
    "CAST",
    "COLUMN",
    "CONFLICT",
    "CROSS",
    "CURRENT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFERRED",
    "DESC",
    "DETACH",
    "DO",
    "EACH",
    "END",
    "EXCLUDE",
    "EXCLUSIVE",
    "EXPLAIN",
    "FAIL",
    "FILTER",
    "FIRST",
    "FOLLOWING",
    "FOR",
    "FULL",
    "GENERATED",
    "GLOB",
    "GROUPS",
    "IF",
    "IGNORE",
    "IMMEDIATE",
    "INDEXED",
    "INITIALLY",
    "INNER",
    "INSTEAD",
    "KEY",
    "LAST",
    "LEFT",
    "LIKE",
    "MATCH",
    "MATERIALIZED",
    "NATURAL",
    "NO",
    "NULLS",
    "OF",
    "OFFSET",
    "OTHERS",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLAN",
    "PRAGMA",
    "PRECEDING",
    "QUERY",
    "RAISE",
    "RANGE",
    "RECURSIVE",
    "REGEXP",
    "REINDEX",
    "RELEASE",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWS",
    "SAVEPOINT",
    "TEMP",
    "TEMPORARY",
    "TIES",
    "TRIGGER",
    "UNBOUNDED",
    "VACUUM",
    "VIEW",
    "VIRTUAL",
    "WINDOW",
    "WITH",
    "WITHOUT",
];

#[test]
fn the_keyword_list_matches_what_sqlite_parses() {
    let keywords = ferrobase_data::schema::SQLITE_KEYWORDS;
    assert_eq!(keywords.len(), 147, "SQLite 3.50 has 147 keywords");
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let mut accepted = Vec::new();
    for word in keywords {
        let result = conn.execute_batch(&format!("CREATE TABLE t ({word} TEXT); DROP TABLE t;"));
        if result.is_ok() {
            accepted.push(*word);
        }
    }
    assert_eq!(accepted, FALLBACK, "the keywords that SQLite takes as a column name");
    for name in ["notes", "title", "owner", "users", "private", "state", "due", "data", "count", "amount", "things"] {
        assert!(!keywords.contains(&name.to_uppercase().as_str()), "{name}");
        conn.execute_batch(&format!("CREATE TABLE t ({name} TEXT); DROP TABLE t;")).unwrap();
    }
}

/// A compiled schema with one collection `things` with a json field `data`, and `rule` as the rule `kind`.
fn json_rule(kind: &str, rule: &str) -> String {
    let rules: Vec<String> = ["read", "create", "update", "delete"]
        .iter()
        .map(|name| format!(r#""{name}":{}"#, if *name == kind { rule } else { "null" }))
        .collect();
    format!(
        r#"{{"formatVersion":1,"collections":{{"things":{{"fields":{{"data":{{"type":"json","required":false}},"title":{{"type":"text","required":false}}}},"indexes":[],"rules":{{{}}}}}}}}}"#,
        rules.join(",")
    )
}

#[test]
fn a_rule_of_any_kind_that_names_a_json_field_is_refused() {
    let names_data = r#"{"not":{"eq":[{"field":"data"},{"value":1}]}}"#;
    for kind in ["read", "create", "update", "delete"] {
        let error = refused(&json_rule(kind, names_data));
        assert!(error.contains("notes/things") && error.contains(&format!("\"{kind}\"")) && error.contains("\"data\""), "{error}");
    }
    let names_title = r#"{"eq":[{"field":"title"},{"value":"x"}]}"#;
    assert!(Schema::from_compiled(&package("notes"), &json_rule("read", names_title)).is_ok());
}

#[test]
fn a_rule_with_a_user_value_other_than_id_is_refused() {
    let error = refused(&json_rule("update", r#"{"eq":[{"field":"title"},{"user":"role"}]}"#));
    assert!(error.contains("notes/things") && error.contains("\"update\"") && error.contains("role"), "{error}");
}

#[test]
fn validate_refuses_two_collections_with_one_table_name() {
    let core = r#"{"formatVersion":1,"collections":{"x_y":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    let mut merged = Schema::from_compiled(&PackageName::core(), core).unwrap();
    let package_y = r#"{"formatVersion":1,"collections":{"y":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    merged.merge(Schema::from_compiled(&package("x"), package_y).unwrap()).unwrap();
    let error = chain(&merged.validate().unwrap_err());
    assert!(error.contains("\"x/y\"") && error.contains("\"x_y\"") && error.contains("table"), "{error}");
}

#[test]
fn merge_refuses_a_schema_that_fails_its_own_check_and_keeps_the_first() {
    let mut first = Schema::from_compiled(&package("notes"), &one(r#""title":{"type":"text","required":false}"#, "", "null")).unwrap();
    let before = first.clone();
    let mut bad = Schema::from_compiled(&package("billing"), &one(r#""title":{"type":"text","required":false}"#, "", "null")).unwrap();
    let things = bad.collections.get_mut(&address("billing/things")).unwrap();
    let title = things.fields.remove("title").unwrap();
    things.fields.insert("select".into(), title);
    let error = chain(&first.merge(bad).unwrap_err());
    assert!(error.contains("billing/things") && error.contains("\"select\""), "{error}");
    assert_eq!(first, before);
}

#[test]
fn a_null_default_is_refused_on_every_type() {
    for field_type in ["text", "int", "real", "bool", "date", "json"] {
        refused_field(&format!(r#""f":{{"type":"{field_type}","required":false,"default":null}}"#), "f", "a default cannot be null");
    }
    refused_field(r#""f":{"type":"enum","values":["a"],"required":false,"default":null}"#, "f", "a default cannot be null");
}

#[test]
fn a_default_on_a_relation_is_refused() {
    refused_field(
        r#""owner":{"type":"relation","target":"users","onDelete":"restrict","required":false,"default":"u1"}"#,
        "owner",
        "relation",
    );
}

#[test]
fn an_index_on_id_or_on_version_is_refused() {
    let fields = r#""title":{"type":"text","required":false}"#;
    let error = refused(&one(fields, r#"{"fields":["id"],"unique":true}"#, "null"));
    assert!(error.contains("notes/things") && error.contains("\"id\"") && error.contains("primary key"), "{error}");
    let error = refused(&one(fields, r#"{"fields":["title","_version"],"unique":false}"#, "null"));
    assert!(error.contains("notes/things") && error.contains("\"_version\""), "{error}");
}

#[test]
fn an_empty_enum_value_is_refused() {
    refused_field(r#""state":{"type":"enum","values":["a",""],"required":false}"#, "state", "empty");
}

#[test]
fn keys_of_another_type_and_bad_relations_are_refused() {
    refused_field(r#""f":{"type":"text","values":["a"],"required":false}"#, "f", "values");
    refused_field(r#""f":{"type":"text","target":"users","required":false}"#, "f", "target");
    refused_field(r#""f":{"type":"int","onDelete":"cascade","required":false}"#, "f", "onDelete");
    refused_field(r#""f":{"type":"relation","onDelete":"cascade","required":false}"#, "f", "target");
    refused_field(r#""f":{"type":"relation","target":"users","onDelete":"nullify","required":false}"#, "f", "nullify");
}

#[test]
fn unknown_keys_at_the_collection_rules_and_index_level_are_refused() {
    let rules = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;
    let collection = |body: &str| format!(r#"{{"formatVersion":1,"collections":{{"things":{{{body}}}}}}}"#);
    let error = refused(&collection(&format!(r#""fields":{{}},"indexes":[],{rules},"hooks":{{}}"#)));
    assert!(error.contains("hooks"), "{error}");
    let error =
        refused(&collection(r#""fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null,"list":null}"#));
    assert!(error.contains("list"), "{error}");
    let error = refused(&collection(&format!(
        r#""fields":{{"a":{{"type":"text","required":false}}}},"indexes":[{{"fields":["a"],"unique":false,"name":"i"}}],{rules}"#
    )));
    assert!(error.contains("name"), "{error}");
}
