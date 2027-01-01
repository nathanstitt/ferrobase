//! The compiled schema: what `from_compiled` accepts and refuses, the names, and the checks of the merged schema.
use std::collections::BTreeSet;

use ferrobase_data::{
    Analyzer, CollectionName, Expr, FieldType, OnDelete, Operand, PackageName, RowRule, Scalar, Schema, SchemaError, SearchIndex,
    UserValue, Value,
};

/// The compiled JSON of the spec's example, as `client/tests/schema.test.ts` gives it.
const EXAMPLE: &str = r#"{
    "formatVersion": 7,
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
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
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
        r#"{{"formatVersion":7,"collections":{{"things":{{"fields":{{{fields}}},"indexes":[{indexes}],"rules":{{"read":{read},"create":null,"update":null,"delete":null}}}}}}}}"#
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
    let json = r#"{"formatVersion":7,"collections":{"users":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    Schema::from_compiled(&PackageName::builtin(), json).unwrap()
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
    let mut schema = Schema::from_compiled(&package("notes"), EXAMPLE).unwrap();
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
    let error = merged.validate().unwrap_err();
    assert_eq!(error.code(), "schema_foreign_collection", "{error}");
    let error = error.to_string();
    assert!(
        error.contains("notes/things") && error.contains("billing/things") && error.contains("not a required peer of notes"),
        "{error}"
    );
}

#[test]
fn a_relation_target_resolves_to_the_same_package_first_then_to_core() {
    let json = r#"{"formatVersion":7,"collections":{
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
    let error = refused(r#"{"formatVersion":1,"collections":{}}"#);
    assert!(error.contains("formatVersion 1") && error.contains("formatVersion 7"), "{error}");
    assert!(error.contains("package \"notes\""), "the message names the package whose schema has another version: {error}");
    let error = refused(r#"{"formatVersion":8,"collections":{}}"#);
    assert!(error.contains("formatVersion 8") && error.contains("formatVersion 7"), "{error}");
    let error = refused(r#"{"collections":{}}"#);
    assert!(error.contains("formatVersion 7"), "{error}");
}

#[test]
fn an_unknown_type_is_refused() {
    refused_field(r#""size":{"type":"float","required":false}"#, "size", "float");
}

#[test]
fn an_unknown_key_is_refused() {
    let error = refused(&one(r#""size":{"type":"int","required":false,"min":0}"#, "", "null"));
    assert!(error.contains("min"), "{error}");
    let error = refused(r#"{"formatVersion":7,"collections":{},"extra":1}"#);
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
            r#"{{"formatVersion":7,"collections":{{"{bad}":{{"fields":{{}},"indexes":[],"rules":{{"read":null,"create":null,"update":null,"delete":null}}}}}}}}"#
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

/// A user who cannot read a field could write a guessed value and learn from `conflict` that some row
/// holds it: a unique index cannot hold a field with a read rule. A plain index can.
#[test]
fn a_unique_index_on_a_field_with_a_read_rule_is_refused_and_a_plain_one_is_allowed() {
    let fields =
        r#""code":{"type":"text","required":false,"read":{"_user":{"role":{"_eq":"admin"}}}},"title":{"type":"text","required":false}"#;
    let error = refused(&one(fields, r#"{"fields":["title","code"],"unique":true}"#, "null"));
    assert!(
        error.contains("notes/things")
            && error.contains("the unique index on (title, code)")
            && error.contains("\"code\"")
            && error.contains("read rule"),
        "{error}"
    );
    Schema::from_compiled(&package("notes"), &one(fields, r#"{"fields":["title","code"],"unique":false}"#, "null")).unwrap();
    Schema::from_compiled(&package("notes"), &one(fields, r#"{"fields":["title"],"unique":true}"#, "null")).unwrap();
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
    let error = refused(&one(r#""title":{"type":"text","required":false}"#, "", r#"{"nope":{"_eq":1}}"#));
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
    for bad in ["", "/", "notes/", "/notes", "a/b/c", "Notes/notes", "my_pkg/notes", "notes/Notes", "notes/_x", "ferrobase/users", "9a/b"] {
        let error = CollectionName::parse(bad).unwrap_err().to_string();
        assert!(error.contains(&format!("\"{bad}\"")) || bad.is_empty(), "{bad}: {error}");
        assert!(serde_json::from_str::<CollectionName>(&format!("\"{bad}\"")).is_err(), "{bad}");
    }
}

#[test]
fn a_package_name_has_no_underscore_and_ferrobase_is_reserved() {
    assert_eq!(package("notes2").as_str(), "notes2");
    for bad in ["", "my_pkg", "Notes", "2notes", "ferrobase", "a-b"] {
        assert!(PackageName::parse(bad).is_err(), "{bad}");
    }
    assert!(PackageName::builtin().is_builtin());
    assert!(!package("notes").is_builtin());
}

#[test]
fn a_table_name_that_sqlite_reserves_is_refused() {
    // The package `sqlite` with the collection `things` would make the table `sqlite_things`, a name that SQLite reserves.
    // The package name is refused first, so that table cannot be formed.
    let error = PackageName::parse("sqlite").unwrap_err().to_string();
    assert!(error.contains("sqlite"), "{error}");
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

/// Pairs of a word and the static statement that uses it as a column name (`concat!` at compile time, so no SQL text is
/// built when the test runs).
macro_rules! column_probes {
    ($($word:literal),* $(,)?) => {
        &[$(($word, concat!("CREATE TABLE t (", $word, " TEXT); DROP TABLE t;"))),*]
    };
}

const KEYWORD_PROBES: &[(&str, &str)] = column_probes![
    "ABORT",
    "ACTION",
    "ADD",
    "AFTER",
    "ALL",
    "ALTER",
    "ALWAYS",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "ATTACH",
    "AUTOINCREMENT",
    "BEFORE",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DEFERRABLE",
    "DEFERRED",
    "DELETE",
    "DESC",
    "DETACH",
    "DISTINCT",
    "DO",
    "DROP",
    "EACH",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXCLUDE",
    "EXCLUSIVE",
    "EXISTS",
    "EXPLAIN",
    "FAIL",
    "FILTER",
    "FIRST",
    "FOLLOWING",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GENERATED",
    "GLOB",
    "GROUP",
    "GROUPS",
    "HAVING",
    "IF",
    "IGNORE",
    "IMMEDIATE",
    "IN",
    "INDEX",
    "INDEXED",
    "INITIALLY",
    "INNER",
    "INSERT",
    "INSTEAD",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LAST",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATCH",
    "MATERIALIZED",
    "NATURAL",
    "NO",
    "NOT",
    "NOTHING",
    "NOTNULL",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OTHERS",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLAN",
    "PRAGMA",
    "PRECEDING",
    "PRIMARY",
    "QUERY",
    "RAISE",
    "RANGE",
    "RECURSIVE",
    "REFERENCES",
    "REGEXP",
    "REINDEX",
    "RELEASE",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWS",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "THEN",
    "TIES",
    "TO",
    "TRANSACTION",
    "TRIGGER",
    "UNBOUNDED",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "VIRTUAL",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "WITHOUT",
];

const PLAIN_PROBES: &[(&str, &str)] =
    column_probes!["notes", "title", "owner", "users", "private", "state", "due", "data", "count", "amount", "things"];

#[test]
fn the_keyword_list_matches_what_sqlite_parses() {
    let keywords = ferrobase_data::schema::SQLITE_KEYWORDS;
    assert_eq!(keywords.len(), 147, "SQLite 3.50 has 147 keywords");
    let listed: Vec<&str> = KEYWORD_PROBES.iter().map(|(word, _)| *word).collect();
    assert_eq!(listed, keywords, "a probe for each keyword of the list");
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    let mut accepted = Vec::new();
    for (word, statement) in KEYWORD_PROBES {
        if conn.execute_batch(statement).is_ok() {
            accepted.push(*word);
        }
    }
    assert_eq!(accepted, FALLBACK, "the keywords that SQLite takes as a column name");
    for (name, statement) in PLAIN_PROBES {
        assert!(!keywords.contains(&name.to_uppercase().as_str()), "{name}");
        conn.execute_batch(statement).unwrap();
    }
}

/// A compiled schema with one collection `things` with a json field `data`, and `rule` as the rule `kind`.
fn json_rule(kind: &str, rule: &str) -> String {
    let rules: Vec<String> = ["read", "create", "update", "delete"]
        .iter()
        .map(|name| format!(r#""{name}":{}"#, if *name == kind { rule } else { "null" }))
        .collect();
    format!(
        r#"{{"formatVersion":7,"collections":{{"things":{{"fields":{{"data":{{"type":"json","required":false}},"title":{{"type":"text","required":false}}}},"indexes":[],"rules":{{{}}}}}}}}}"#,
        rules.join(",")
    )
}

#[test]
fn a_rule_of_any_kind_that_names_a_json_field_is_refused() {
    let names_data = r#"{"_not":{"data":{"_eq":1}}}"#;
    for kind in ["read", "create", "update", "delete"] {
        let error = refused(&json_rule(kind, names_data));
        assert!(error.contains("notes/things") && error.contains(&format!("\"{kind}\"")) && error.contains("\"data\""), "{error}");
    }
    let names_title = r#"{"title":{"_eq":"x"}}"#;
    assert!(Schema::from_compiled(&package("notes"), &json_rule("read", names_title)).is_ok());
}

#[test]
fn a_rule_with_a_user_value_other_than_id_or_role_is_refused() {
    let error = refused(&json_rule("update", r#"{"title":{"_eq":{"_user":"name"}}}"#));
    assert!(error.contains("notes/things") && error.contains("\"update\"") && error.contains(r#""_user" takes "id" or "role""#), "{error}");
    assert!(Schema::from_compiled(&package("notes"), &json_rule("update", r#"{"title":{"_eq":{"_user":"role"}}}"#)).is_ok());
}

#[test]
fn validate_refuses_two_collections_with_one_table_name() {
    let core = r#"{"formatVersion":7,"collections":{"x_y":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    let mut merged = Schema::from_compiled(&PackageName::builtin(), core).unwrap();
    let package_y = r#"{"formatVersion":7,"collections":{"y":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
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
    let fields = r#""title":{"type":"text","required":false},"x":{"type":"text","required":false}"#;
    let error = refused(&one(fields, r#"{"fields":["id"],"unique":true}"#, "null"));
    assert!(error.contains("notes/things") && error.contains("\"id\"") && error.contains("primary key"), "{error}");
    let error = refused(&one(fields, r#"{"fields":["title","_version"],"unique":false}"#, "null"));
    assert!(error.contains("notes/things") && error.contains("\"_version\""), "{error}");
    // `id` only as the last field of a plain index of two or more fields
    for index in [
        r#"{"fields":["id"],"unique":false}"#,
        r#"{"fields":["id","title"],"unique":false}"#,
        r#"{"fields":["title","id","x"],"unique":false}"#,
        r#"{"fields":["title","id"],"unique":true}"#,
    ] {
        let error = refused(&one(fields, index, "null"));
        assert!(error.contains("notes/things") && error.contains("\"id\"") && error.contains("primary key"), "{index}: {error}");
    }
}

#[test]
fn a_plain_index_can_end_with_id() {
    let fields = r#""title":{"type":"text","required":false}"#;
    let schema = Schema::from_compiled(&package("notes"), &one(fields, r#"{"fields":["title","id"],"unique":false}"#, "null")).unwrap();
    let things = &schema.collections[&address("notes/things")];
    assert_eq!(things.indexes.len(), 1);
    assert_eq!(things.indexes[0].fields, ["title", "id"]);
}

/// `_seq` (the sequence number of the commit, not a field) is allowed by the rule of `id`: only as the last field of a
/// plain index of two or more fields. Rows of one ms then read in commit order from the index.
#[test]
fn a_plain_index_can_end_with_seq() {
    let fields = r#""title":{"type":"text","required":false},"x":{"type":"text","required":false}"#;
    let accepted = Schema::from_compiled(&package("notes"), &one(fields, r#"{"fields":["title","x","_seq"],"unique":false}"#, "null"));
    assert!(accepted.is_ok(), "{accepted:?}");
    let schema = accepted.unwrap();
    let things = &schema.collections[&address("notes/things")];
    assert_eq!(things.indexes[0].fields, ["title", "x", "_seq"]);
    for index in [
        r#"{"fields":["_seq"],"unique":false}"#,
        r#"{"fields":["_seq","title"],"unique":false}"#,
        r#"{"fields":["title","_seq"],"unique":true}"#,
        r#"{"fields":["title","_seq","x"],"unique":true}"#,
        r#"{"fields":["title","id","_seq"],"unique":false}"#,
        r#"{"fields":["title","_seq","x","id"],"unique":false}"#,
        r#"{"fields":["title","_seq","id","id"],"unique":false}"#,
        r#"{"fields":["title","_seq","id"],"unique":true}"#,
        r#"{"fields":["title","_seq","_seq"],"unique":false}"#,
    ] {
        let error = refused(&one(fields, index, "null"));
        assert!(error.contains("notes/things") && error.contains("a plain index"), "{index}: {error}");
    }
}

/// A plain index can hold fields after `_seq`: they cover a term of a read (the read takes their values from the index,
/// with no read of the row), and they are not a key of the order. Each is a field of the collection, by the rules of
/// each field of an index. `id` can come right after `_seq` ((`_seq`, `id`) ends the full order), and fields can cover
/// after it.
#[test]
fn a_plain_index_can_cover_fields_after_seq() {
    let fields = r#""title":{"type":"text","required":false},"x":{"type":"text","required":false},"y":{"type":"text","required":false},"j":{"type":"json","required":false}"#;
    for index in [
        r#"{"fields":["title","_seq","x"],"unique":false}"#,
        r#"{"fields":["title","x","_seq","y"],"unique":false}"#,
        r#"{"fields":["title","_seq","id"],"unique":false}"#,
        r#"{"fields":["title","_seq","id","x"],"unique":false}"#,
    ] {
        let accepted = Schema::from_compiled(&package("notes"), &one(fields, index, "null"));
        assert!(accepted.is_ok(), "{index}: {accepted:?}");
    }
    let schema =
        Schema::from_compiled(&package("notes"), &one(fields, r#"{"fields":["title","_seq","x"],"unique":false}"#, "null")).unwrap();
    assert_eq!(schema.collections[&address("notes/things")].indexes[0].fields, ["title", "_seq", "x"]);
    for (index, reason) in [
        (r#"{"fields":["title","_seq","nope"],"unique":false}"#, "does not exist"),
        (r#"{"fields":["title","_seq","j"],"unique":false}"#, "json"),
        (r#"{"fields":["title","_seq","title"],"unique":false}"#, "more than once"),
    ] {
        let error = refused(&one(fields, index, "null"));
        assert!(error.contains(reason), "{index}: {error}");
    }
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
    let collection = |body: &str| format!(r#"{{"formatVersion":7,"collections":{{"things":{{{body}}}}}}}"#);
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

// ---- Part 1b: in, user.role, exists, field rules ----

/// A compiled collection with these fields, no indexes, and these four row rules (`null` for none).
fn with_rules(fields: &str, [read, create, update, delete]: [&str; 4]) -> String {
    format!(r#"{{"fields":{{{fields}}},"indexes":[],"rules":{{"read":{read},"create":{create},"update":{update},"delete":{delete}}}}}"#)
}

/// A compiled schema of format 7 with these collections (`"name": {...}` pairs).
fn compiled(collections: &[(&str, String)]) -> String {
    let body: Vec<String> = collections.iter().map(|(name, collection)| format!(r#""{name}":{collection}"#)).collect();
    format!(r#"{{"formatVersion":7,"collections":{{{}}}}}"#, body.join(","))
}

/// The fields of `members` in `client/tests/schema.test.ts`, with text in place of the relations.
const MEMBER_FIELDS: &str = r#""project":{"type":"text","required":true},"user":{"type":"text","required":true},"role":{"type":"text","required":false},"meta":{"type":"json","required":false}"#;

/// The fields of `notes` in `client/tests/schema.test.ts`, with text in place of the relation.
const NOTE_FIELDS: &str =
    r#""project":{"type":"text","required":true},"title":{"type":"text","required":false},"data":{"type":"json","required":false}"#;

/// The package `notes` with `members` (read: own rows) and `notes` with `read` as its read rule.
fn members_and_notes(read: &str) -> String {
    compiled(&[
        ("members", with_rules(MEMBER_FIELDS, [r#"{"user":{"_eq":{"_user":"id"}}}"#, "null", "null", "null"])),
        ("notes", with_rules(NOTE_FIELDS, [read, "null", "null", "null"])),
    ])
}

/// The error of `from_compiled` for the package `notes`; it must name the collection `notes/notes` and the read rule.
fn refused_read(read: &str) -> String {
    let error = refused(&members_and_notes(read));
    assert!(error.contains("notes/notes") && error.contains("rule \"read\""), "{error}");
    error
}

/// One `_exists` on `collection` with these pairs (the entries of `_on`).
fn exists_on(collection: &str, pairs: &str) -> String {
    format!(r#"{{"_exists":{{"_collection":"{collection}","_on":{{{pairs}}}}}}}"#)
}

fn notes_read(schema: &Schema) -> &RowRule {
    schema.collections[&address("notes/notes")].rules.read.as_ref().unwrap()
}

#[test]
fn the_in_forms_of_the_builder_are_read_as_pure_rules() {
    let fields = r#""title":{"type":"text","required":false},"state":{"type":"enum","values":["draft","done"],"required":false},"n":{"type":"int","required":false},"owner":{"type":"text","required":false}"#;
    let rules = [
        r#"{"state":{"_in":["draft","done"]}}"#,
        r#"{"n":{"_in":[1,2,3]}}"#,
        r#"{"title":{"_in":[]}}"#,
        r#"{"_and":[{"_user":{"role":{"_eq":"admin"}}},{"owner":{"_eq":{"_user":"id"}}}]}"#,
    ];
    let schema = Schema::from_compiled(&package("notes"), &compiled(&[("things", with_rules(fields, rules))])).unwrap();
    let things = &schema.collections[&address("notes/things")];
    let field = |name: &str| Box::new(Expr::Field(name.into()));
    let text = |value: &str| Scalar::Text(value.into());
    assert_eq!(things.rules.read, Some(RowRule::Pure(Expr::In(field("state"), vec![text("draft"), text("done")]))));
    assert_eq!(things.rules.create, Some(RowRule::Pure(Expr::In(field("n"), vec![Scalar::Int(1), Scalar::Int(2), Scalar::Int(3)]))));
    assert_eq!(things.rules.update, Some(RowRule::Pure(Expr::In(field("title"), vec![]))));
    let delete = things.rules.delete.as_ref().unwrap();
    assert!(delete.pure().is_some() && delete.dependencies().is_empty(), "{delete:?}");
}

#[test]
fn exists_of_the_builder_is_read_with_each_operand_form_and_names_resolved() {
    // A key of `_on` appears once, so the two pairs on `role` are in two `_exists`.
    let first = exists_on("members", r#""project":{"_field":"project"},"user":{"_user":"id"},"role":{"_user":"role"},"id":"x""#);
    let second = exists_on("members", r#""role":"owner""#);
    let schema = Schema::from_compiled(&package("notes"), &members_and_notes(&format!(r#"{{"_and":[{first},{second}]}}"#))).unwrap();
    let rule = notes_read(&schema);
    assert!(rule.pure().is_none(), "a rule with exists has no pure form");
    assert_eq!(rule.dependencies(), BTreeSet::from([address("notes/members")]));
    let RowRule::WithExists(ferrobase_data::RuleTree::And(parts)) = rule else { panic!("{rule:?}") };
    let [ferrobase_data::RuleTree::Exists(first), ferrobase_data::RuleTree::Exists(second)] = parts.as_slice() else { panic!("{parts:?}") };
    assert_eq!((&first.collection, &second.collection), (&address("notes/members"), &address("notes/members")));
    assert_eq!(
        first.pairs,
        vec![
            ("id".to_string(), Operand::Value(Scalar::Text("x".into()))),
            ("project".to_string(), Operand::Field("project".into())),
            ("role".to_string(), Operand::User(UserValue::Role)),
            ("user".to_string(), Operand::User(UserValue::Id)),
        ]
    );
    assert_eq!(second.pairs, vec![("role".to_string(), Operand::Value(Scalar::Text("owner".into())))]);
}

#[test]
fn exists_under_or_and_not_makes_the_whole_rule_one_with_exists() {
    let read = r#"{"_or":[{"title":{"_eq":"x"}},{"_not":{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"}}}}}]}"#;
    let schema = Schema::from_compiled(&package("notes"), &members_and_notes(read)).unwrap();
    let rule = notes_read(&schema);
    assert!(rule.pure().is_none());
    assert_eq!(rule.dependencies(), BTreeSet::from([address("notes/members")]));
    // and, or and not with no exists anywhere are a pure rule
    let pure = r#"{"_or":[{"title":{"_eq":"x"}},{"_not":{"_and":[{"project":{"_eq":{"_user":"id"}}}]}}]}"#;
    let schema = Schema::from_compiled(&package("notes"), &members_and_notes(pure)).unwrap();
    assert_eq!(notes_read(&schema).pure(), Some(&serde_json::from_str::<Expr>(pure).unwrap()));
}

#[test]
fn a_core_name_in_exists_resolves_to_the_core_collection_and_a_short_name_in_core_to_core() {
    let app = compiled(&[("n", with_rules("", [&exists_on("ferrobase/users", r#""id":{"_user":"id"}"#), "null", "null", "null"]))]);
    let app = Schema::from_compiled(&package("notes"), &app).unwrap();
    let read = app.collections[&address("notes/n")].rules.read.as_ref().unwrap();
    assert_eq!(read.dependencies(), BTreeSet::from([address("users")]));
    let core = compiled(&[
        ("users", with_rules("", ["null", "null", "null", "null"])),
        ("n", with_rules("", [&exists_on("users", r#""id":{"_user":"id"}"#), "null", "null", "null"])),
    ]);
    let core = Schema::from_compiled(&PackageName::builtin(), &core).unwrap();
    assert_eq!(core.collections[&address("n")].rules.read.as_ref().unwrap().dependencies(), BTreeSet::from([address("users")]));
    let mut merged = core_users();
    merged.merge(app).unwrap();
    merged.validate().unwrap();
}

#[test]
fn a_package_core_reads_its_own_and_the_builtin() {
    let core = package("core");
    let json = compiled(&[
        ("things", with_rules("", ["null", "null", "null", "null"])),
        (
            "notes",
            with_rules(
                "",
                [
                    &exists_on("core/things", r#""id":{"_user":"id"}"#),
                    &exists_on("ferrobase/users", r#""id":{"_user":"id"}"#),
                    "null",
                    "null",
                ],
            ),
        ),
    ]);
    let schema = Schema::from_compiled(&core, &json).unwrap();
    let things = address("core/things");
    assert_eq!(things.table(), "core_things");
    assert!(schema.collections.contains_key(&things));
    let rules = &schema.collections[&address("core/notes")].rules;
    assert_eq!(rules.read.as_ref().unwrap().dependencies(), BTreeSet::from([things]));
    assert_eq!(rules.create.as_ref().unwrap().dependencies(), BTreeSet::from([address("users")]));
    let mut merged = core_users();
    merged.merge(schema).unwrap();
    merged.validate().unwrap();
}

#[test]
fn a_null_literal_in_a_list_or_in_a_pair_is_refused_with_the_collection_and_rule() {
    let fields = r#""state":{"type":"text","required":false}"#;
    let list = refused(&compiled(&[("things", with_rules(fields, [r#"{"state":{"_in":["a",null]}}"#, "null", "null", "null"]))]));
    assert!(list.contains("notes/things") && list.contains("rule \"read\"") && list.contains("a list cannot hold null"), "{list}");
    let pair = refused_read(&exists_on("members", r#""role":null"#));
    assert!(pair.contains(r#"a pair of "_on" cannot hold a null literal"#), "{pair}");
}

#[test]
fn exists_on_a_collection_that_does_not_exist_is_refused_with_the_collection_and_rule() {
    let error = refused_read(&exists_on("nope", r#""id":{"_user":"id"}"#));
    assert!(error.contains("\"notes/nope\""), "{error}");
    // a core collection is checked on the merged schema
    let app = Schema::from_compiled(&package("notes"), &members_and_notes(&exists_on("ferrobase/nope", r#""id":{"_user":"id"}"#))).unwrap();
    let mut merged = core_users();
    merged.merge(app).unwrap();
    let error = chain(&merged.validate().unwrap_err());
    assert!(error.contains("notes/notes") && error.contains("rule \"read\"") && error.contains("\"nope\""), "{error}");
}

#[test]
fn exists_on_a_core_collection_checks_its_fields_on_the_merged_schema() {
    let app =
        Schema::from_compiled(&package("notes"), &members_and_notes(&exists_on("ferrobase/users", r#""email":{"_user":"id"}"#))).unwrap();
    let mut merged = core_users();
    merged.merge(app).unwrap();
    let error = chain(&merged.validate().unwrap_err());
    assert!(error.contains("notes/notes") && error.contains("rule \"read\"") && error.contains("\"email\""), "{error}");
}

#[test]
fn an_unknown_field_on_either_side_of_a_pair_is_refused() {
    let error = refused_read(&exists_on("members", r#""nope":{"_field":"project"}"#));
    assert!(error.contains("\"nope\"") && error.contains("notes/members"), "{error}");
    let error = refused_read(&exists_on("members", r#""project":{"_field":"nope"}"#));
    assert!(error.contains("\"nope\""), "{error}");
}

#[test]
fn a_json_field_on_either_side_of_a_pair_or_in_in_is_refused() {
    let error = refused_read(&exists_on("members", r#""meta":1"#));
    assert!(error.contains("\"meta\"") && error.contains("json"), "{error}");
    let error = refused_read(&exists_on("members", r#""role":{"_field":"data"}"#));
    assert!(error.contains("\"data\"") && error.contains("json"), "{error}");
    let error = refused_read(r#"{"data":{"_in":[1]}}"#);
    assert!(error.contains("\"data\"") && error.contains("json"), "{error}");
}

#[test]
fn a_pair_whose_sides_can_never_be_equal_is_allowed() {
    let schema = Schema::from_compiled(&package("notes"), &members_and_notes(&exists_on("members", r#""role":5"#)));
    assert!(schema.is_ok(), "{schema:?}");
}

#[test]
fn exists_nested_in_exists_or_in_a_comparison_is_refused() {
    // An `_exists` where an operand must be: the value of a pair, or the operand of a comparison.
    let operand = r#"an operand is a literal, {"_field": name} or {"_user": "id" or "role"}"#;
    let nested = format!(r#""user":{}"#, exists_on("members", r#""user":{"_user":"id"}"#));
    let error = refused_read(&exists_on("members", &nested));
    assert!(error.contains(operand), "{error}");
    let in_eq = format!(r#"{{"title":{{"_eq":{}}}}}"#, exists_on("members", r#""user":{"_user":"id"}"#));
    let error = refused_read(&in_eq);
    assert!(error.contains(operand), "{error}");
}

#[test]
fn a_rule_has_at_most_8_exists_and_an_exists_has_1_to_8_pairs() {
    let one = exists_on("members", r#""user":{"_user":"id"}"#);
    let eight = format!(r#"{{"_and":[{one},{one},{{"_or":[{one},{one}]}},{one},{one},{one},{one}]}}"#);
    assert!(Schema::from_compiled(&package("notes"), &members_and_notes(&eight)).is_ok());
    let nine = format!(r#"{{"_and":[{one},{one},{{"_or":[{one},{one}]}},{one},{one},{one},{one},{{"_not":{one}}}]}}"#);
    let error = refused_read(&nine);
    assert!(error.contains(r#"the rule has 9 "_exists""#) && error.contains("at most 8"), "{error}");
    let error = refused_read(&exists_on("members", ""));
    assert!(error.contains(r#""_on" takes 1 to 8 pairs"#), "{error}");
    // A key of `_on` appears once: eight pairs need eight fields of the other collection.
    let wide_fields = (0..9).map(|n| format!(r#""k{n}":{{"type":"text","required":false}}"#)).collect::<Vec<_>>().join(",");
    let pairs = |count: usize| (0..count).map(|n| format!(r#""k{n}":{{"_user":"id"}}"#)).collect::<Vec<_>>().join(",");
    let wide = |count: usize| {
        compiled(&[
            ("wide", with_rules(&wide_fields, ["null", "null", "null", "null"])),
            ("notes", with_rules(NOTE_FIELDS, [&exists_on("wide", &pairs(count)), "null", "null", "null"])),
        ])
    };
    assert!(Schema::from_compiled(&package("notes"), &wide(8)).is_ok());
    let error = refused(&wide(9));
    assert!(error.contains("notes/notes") && error.contains("rule \"read\"") && error.contains(r#""_on" takes 1 to 8 pairs"#), "{error}");
}

#[test]
fn a_rule_with_exists_keeps_the_256_node_limit() {
    // an exists is 1 node and 3 for each pair (an eq of two operands): 1 (and) + 4 * 4 + 79 * 3 (eq) = 254; one more eq is 257
    let one = exists_on("members", r#""user":{"_user":"id"}"#);
    let comparison = r#"{"title":{"_eq":"x"}}"#;
    let rule = |comparisons: usize| {
        let mut items = vec![one.clone(); 4];
        items.extend(std::iter::repeat_n(comparison.to_string(), comparisons));
        format!(r#"{{"_and":[{}]}}"#, items.join(","))
    };
    assert!(Schema::from_compiled(&package("notes"), &members_and_notes(&rule(79))).is_ok());
    let error = refused_read(&rule(80));
    assert!(error.contains("256"), "{error}");
}

#[test]
fn in_with_more_than_100_literals_or_a_null_is_refused_and_a_user_value_first_is_accepted() {
    let literals = |count: usize| (0..count).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    assert!(Schema::from_compiled(&package("notes"), &members_and_notes(&format!(r#"{{"title":{{"_in":[{}]}}}}"#, literals(100)))).is_ok());
    let error = refused_read(&format!(r#"{{"title":{{"_in":[{}]}}}}"#, literals(101)));
    assert!(error.contains(r#""_in" takes at most 100 literals"#), "{error}");
    // A rule takes a user value first: the core's manager roles (part 1c, spec 5.1).
    assert!(Schema::from_compiled(&package("notes"), &members_and_notes(r#"{"_user":{"role":{"_in":["owner","admin"]}}}"#)).is_ok());
    let error = refused_read(r#"{"_user":{"role":{"_in":["a",null]}}}"#);
    assert!(error.contains("a list cannot hold null"), "{error}");
}

#[test]
fn a_user_value_other_than_id_or_role_in_a_pair_is_refused() {
    let error = refused_read(&exists_on("members", r#""user":{"_user":"name"}"#));
    assert!(error.contains(r#""_user" takes "id" or "role""#), "{error}");
}

/// A compiled `people` collection whose field `salary` has the given extra keys.
fn people(salary: &str) -> String {
    let fields = format!(
        r#""name":{{"type":"text","required":true}},"data":{{"type":"json","required":false}},"salary":{{"type":"int","required":false,"default":0{salary}}}"#
    );
    compiled(&[("people", with_rules(&fields, ["null", "null", "null", "null"]))])
}

#[test]
fn field_rules_are_read_onto_their_field() {
    let read = r#"{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_eq":"admin"}}}]}"#;
    let write = r#"{"_user":{"role":{"_eq":"admin"}}}"#;
    let schema = Schema::from_compiled(&package("notes"), &people(&format!(r#","read":{read},"write":{write}"#))).unwrap();
    let people = &schema.collections[&address("notes/people")];
    assert_eq!(people.fields["salary"].read, Some(serde_json::from_str::<Expr>(read).unwrap()));
    assert_eq!(people.fields["salary"].write, Some(serde_json::from_str::<Expr>(write).unwrap()));
    assert_eq!((&people.fields["name"].read, &people.fields["name"].write), (&None, &None));
}

/// The error for `people` with the extra keys on `salary`; it names the collection, the field and the rule.
fn refused_field_rule(salary: &str, rule: &str) -> String {
    let error = refused(&people(salary));
    assert!(error.contains("notes/people") && error.contains("\"salary\"") && error.contains(&format!("rule \"{rule}\"")), "{error}");
    error
}

#[test]
fn a_field_rule_with_exists_an_unknown_field_or_a_json_field_is_refused() {
    let exists = exists_on("people", r#""name":{"_user":"id"}"#);
    let error = refused_field_rule(&format!(r#","write":{exists}"#), "salary.write");
    assert!(error.contains("exists"), "{error}");
    let error = refused_field_rule(r#","read":{"nope":{"_eq":1}}"#, "salary.read");
    assert!(error.contains("\"nope\""), "{error}");
    let error = refused_field_rule(r#","read":{"data":{"_eq":1}}"#, "salary.read");
    assert!(error.contains("\"data\"") && error.contains("json"), "{error}");
    let error = refused_field_rule(r#","write":{"data":{"_in":[]}}"#, "salary.write");
    assert!(error.contains("\"data\""), "{error}");
    let error = refused_field_rule(r#","read":{"name":{"_lt":null}}"#, "salary.read");
    assert!(error.contains(r#""_lt" cannot take null"#), "{error}");
}

/// A field rule that names a field with a read rule would show or hide its field, or allow or deny a
/// write, by a hidden value: the answer leaks a predicate on that value. So it is refused, for a read and
/// for a write rule, also when the rule names its own field.
#[test]
fn a_field_rule_that_names_a_field_with_a_read_rule_is_refused() {
    let admin = r#"{"_user":{"role":{"_eq":"admin"}}}"#;
    let error = refused_field_rule(r#","read":{"salary":{"_gt":5}}"#, "salary.read");
    assert!(error.contains("names the field \"salary\"") && error.contains("read rule"), "{error}");
    let error = refused_field_rule(&format!(r#","read":{admin},"write":{{"salary":{{"_eq":0}}}}"#), "salary.write");
    assert!(error.contains("names the field \"salary\""), "{error}");
    // a rule on another field that names salary
    let fields = format!(
        r#""name":{{"type":"text","required":true,"read":{{"salary":{{"_eq":1}}}}}},"salary":{{"type":"int","required":false,"read":{admin}}}"#
    );
    let error = refused(&compiled(&[("people", with_rules(&fields, ["null", "null", "null", "null"]))]));
    assert!(
        error.contains("notes/people") && error.contains("rule \"name.read\"") && error.contains("names the field \"salary\""),
        "{error}"
    );
    // a write rule on another field that names salary
    let fields = format!(
        r#""name":{{"type":"text","required":true,"write":{{"salary":{{"_eq":1}}}}}},"salary":{{"type":"int","required":false,"read":{admin}}}"#
    );
    let error = refused(&compiled(&[("people", with_rules(&fields, ["null", "null", "null", "null"]))]));
    assert!(
        error.contains("notes/people") && error.contains("rule \"name.write\"") && error.contains("names the field \"salary\""),
        "{error}"
    );
}

#[test]
fn a_field_rule_may_name_id_fields_without_a_read_rule_and_the_user_and_a_row_rule_may_name_any_field() {
    let admin = r#"{"_user":{"role":{"_eq":"admin"}}}"#;
    let by_name = r#"{"_or":[{"id":{"_eq":{"_user":"id"}}},{"name":{"_eq":{"_user":"role"}}}]}"#;
    let fields = format!(
        r#""name":{{"type":"text","required":true}},"salary":{{"type":"int","required":false,"read":{by_name},"write":{by_name}}},"grade":{{"type":"int","required":false,"read":{admin}}}"#
    );
    let row_rule = r#"{"salary":{"_gt":5}}"#;
    let json = compiled(&[("people", with_rules(&fields, [row_rule, row_rule, row_rule, row_rule]))]);
    Schema::from_compiled(&package("notes"), &json).unwrap();
}

#[test]
fn dependents_of_lists_the_collections_whose_read_rule_names_a_collection() {
    let on = |collection: &str| exists_on(collection, r#""user":{"_user":"id"}"#);
    let fields = r#""user":{"type":"text","required":false}"#;
    let json = compiled(&[
        ("members", with_rules(fields, ["null", "null", "null", "null"])),
        ("teams", with_rules(fields, ["null", "null", "null", "null"])),
        ("notes", with_rules(fields, [&on("members"), "null", "null", "null"])),
        ("files", with_rules(fields, [&format!(r#"{{"_or":[{},{}]}}"#, on("members"), on("teams")), "null", "null", "null"])),
        // an exists in a write rule does not make a dependent collection
        ("tasks", with_rules(fields, [r#"{"user":{"_eq":{"_user":"id"}}}"#, &on("teams"), "null", "null"])),
    ]);
    let mut schema = Schema::from_compiled(&package("notes"), &json).unwrap();
    schema.validate().unwrap();
    assert_eq!(schema.dependents_of(&address("notes/members")), [address("notes/files"), address("notes/notes")]);
    assert_eq!(schema.dependents_of(&address("notes/teams")), [address("notes/files")]);
    assert!(schema.dependents_of(&address("notes/notes")).is_empty());
    assert!(schema.dependents_of(&address("notes/nope")).is_empty());
    assert!(schema.is_dependent(&address("notes/notes")) && schema.is_dependent(&address("notes/files")));
    assert!(!schema.is_dependent(&address("notes/tasks")) && !schema.is_dependent(&address("notes/members")));
}

/// Plan 2d-3 Task 12: a Yjs room asks `update_dependents_of` which commits can change the edit right of its
/// connections. Only an `exists` in the update rule counts; an `exists` in another rule does not.
#[test]
fn update_dependents_of_lists_the_collections_whose_update_rule_names_a_collection() {
    let on = |collection: &str| exists_on(collection, r#""user":{"_user":"id"}"#);
    let fields = r#""user":{"type":"text","required":false}"#;
    let either = format!(r#"{{"_or":[{},{}]}}"#, on("members"), on("editors"));
    let json = compiled(&[
        ("members", with_rules(fields, ["null", "null", "null", "null"])),
        ("editors", with_rules(fields, ["null", "null", "null", "null"])),
        ("docs", with_rules(fields, [&on("members"), "null", &on("editors"), "null"])),
        ("pads", with_rules(fields, ["null", "null", &either, "null"])),
        // an exists in a read, create or delete rule does not count
        ("tasks", with_rules(fields, [&on("editors"), &on("editors"), r#"{"user":{"_eq":{"_user":"id"}}}"#, &on("editors")])),
    ]);
    let mut schema = Schema::from_compiled(&package("notes"), &json).unwrap();
    schema.validate().unwrap();
    assert_eq!(schema.update_dependents_of(&address("notes/editors")), [address("notes/docs"), address("notes/pads")]);
    assert_eq!(schema.update_dependents_of(&address("notes/members")), [address("notes/pads")]);
    assert!(schema.update_dependents_of(&address("notes/docs")).is_empty());
    assert!(schema.update_dependents_of(&address("notes/nope")).is_empty());
}

/// The change feed asks `dependents_of` which subscriptions a commit can change: an empty answer for a
/// schema that was never validated, or that changed after `validate`, would silently stop that feed.
#[test]
fn dependents_of_is_right_for_a_merged_schema_that_was_not_validated_and_after_a_change() {
    let fields = r#""user":{"type":"text","required":false}"#;
    let on_members = exists_on("members", r#""user":{"_user":"id"}"#);
    let members = ("members", with_rules(fields, ["null", "null", "null", "null"]));
    let package_schema = Schema::from_compiled(
        &package("notes"),
        &compiled(&[members.clone(), ("notes", with_rules(fields, [&on_members, "null", "null", "null"]))]),
    )
    .unwrap();
    assert_eq!(package_schema.dependents_of(&address("notes/members")), [address("notes/notes")], "not validated");
    let mut schema = Schema::default();
    schema.merge(package_schema).unwrap();
    assert_eq!(schema.dependents_of(&address("notes/members")), [address("notes/notes")], "merged, not validated");

    schema.validate().unwrap();
    let files = Schema::from_compiled(
        &package("notes"),
        &compiled(&[members, ("files", with_rules(fields, [&on_members, "null", "null", "null"]))]),
    )
    .unwrap();
    schema.collections.extend(files.collections);
    assert_eq!(schema.dependents_of(&address("notes/members")), [address("notes/files"), address("notes/notes")]);
}

// ---- The filter spelling (Part A): format 3 reads rules in the Hasura spelling ----

#[test]
fn a_compiled_schema_of_format_2_is_refused_with_the_version_message() {
    let error = refused(r#"{"formatVersion":2,"collections":{}}"#);
    assert!(error.contains("formatVersion 2") && error.contains("formatVersion 7"), "{error}");
    assert!(error.contains("package \"notes\""), "{error}");
}

/// Format 3 read a comparison with null in a rule as false. Format 4 refuses a null literal and reads a
/// null field as unknown. This crate has no reader of format 3.
#[test]
fn a_compiled_schema_of_format_3_is_refused_with_the_version_message() {
    let error = refused(r#"{"formatVersion":3,"collections":{}}"#);
    assert!(error.contains("formatVersion 3") && error.contains("formatVersion 7"), "{error}");
    assert!(error.contains("package \"notes\""), "{error}");
}

#[test]
fn a_rule_with_a_duplicate_key_is_refused_with_the_collection_and_the_rule() {
    let error = refused(&json_rule("update", r#"{"title":{"_eq":"x"},"title":{"_eq":"y"}}"#));
    assert!(
        error.contains("notes/things") && error.contains("rule \"update\"") && error.contains(r#"the key "title" appears twice"#),
        "{error}"
    );
    let error = refused_field_rule(r#","read":{"_user":{"role":{"_eq":"admin","_eq":"owner"}}}"#, "salary.read");
    assert!(error.contains(r#"the key "_eq" appears twice"#), "{error}");
    let on = r#"{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"},"user":{"_field":"project"}}}}"#;
    let error = refused_read(on);
    assert!(error.contains(r#"the key "user" appears twice"#), "{error}");
}

#[test]
fn a_row_rule_with_exists_in_the_new_form_is_read() {
    let read = r#"{"_or":[{"title":{"_eq":"x"}},{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"},"project":{"_field":"project"}}}}]}"#;
    let schema = Schema::from_compiled(&package("notes"), &members_and_notes(read)).unwrap();
    let rule = notes_read(&schema);
    assert_eq!(rule.dependencies(), BTreeSet::from([address("notes/members")]));
    let RowRule::WithExists(ferrobase_data::RuleTree::Or(parts)) = rule else { panic!("{rule:?}") };
    let [_, ferrobase_data::RuleTree::Exists(exists)] = parts.as_slice() else { panic!("{parts:?}") };
    assert_eq!(
        exists.pairs,
        vec![("project".to_string(), Operand::Field("project".into())), ("user".to_string(), Operand::User(UserValue::Id))]
    );
}

#[test]
fn a_field_rule_with_exists_in_the_new_form_is_refused() {
    let exists = r#"{"_exists":{"_collection":"people","_on":{"name":{"_user":"id"}}}}"#;
    let error = refused_field_rule(&format!(r#","write":{exists}"#), "salary.write");
    assert!(error.contains(r#"a field rule cannot use "_exists""#), "{error}");
}

/// A name given twice in a map of the compiled schema is refused: a `BTreeMap` would keep the last
/// entry, and the first one's rules would be lost without a word.
#[test]
fn a_field_given_twice_is_refused_and_its_read_rule_is_not_lost() {
    let fields = r#""s":{"type":"text","required":false,"read":{"_user":{"role":{"_eq":"admin"}}}},"s":{"type":"int","required":false}"#;
    let error = refused(&compiled(&[("t", with_rules(fields, ["null", "null", "null", "null"]))]));
    assert!(error.contains(r#"collection "notes/t": the field "s" appears twice"#), "{error}");
}

#[test]
fn a_collection_given_twice_is_refused() {
    let open = with_rules(r#""a":{"type":"text","required":false}"#, ["{}", "null", "null", "null"]);
    let closed = with_rules(r#""a":{"type":"text","required":false}"#, ["null", "null", "null", "null"]);
    let error = refused(&compiled(&[("t", closed), ("t", open)]));
    assert!(error.contains(r#"the collection "t" appears twice"#), "{error}");
}

#[test]
fn a_name_given_twice_is_cut_and_escaped_in_the_message() {
    let long = format!("a\\\"{}", "x".repeat(100));
    let fields = format!(r#""{long}":{{"type":"text","required":false}},"{long}":{{"type":"text","required":false}}"#);
    let error = refused(&compiled(&[("t", with_rules(&fields, ["null", "null", "null", "null"]))]));
    // 64 characters are shown: `a`, `"` and 62 `x`.
    let shown = format!("the field \"a\\\"{}…\" appears twice", "x".repeat(62));
    assert!(error.contains(&shown), "{error}");
}

/// The derived structs of the compiled schema refuse a key given twice (`duplicate field`): the top
/// level, a collection, its rules, a field, and an index.
#[test]
fn a_key_of_a_struct_given_twice_is_refused() {
    let field = r#""a":{"type":"text","required":false}"#;
    let cases = [
        r#"{"formatVersion":7,"collections":{},"collections":{}}"#.to_string(),
        compiled(&[(
            "t",
            format!(
                r#"{{"fields":{{}},"fields":{{{field}}},"indexes":[],"rules":{{"read":null,"create":null,"update":null,"delete":null}}}}"#
            ),
        )]),
        compiled(&[(
            "t",
            format!(
                r#"{{"fields":{{{field}}},"indexes":[],"rules":{{"read":null,"read":{{}},"create":null,"update":null,"delete":null}}}}"#
            ),
        )]),
        compiled(&[("t", with_rules(r#""a":{"type":"text","type":"int","required":false}"#, ["null", "null", "null", "null"]))]),
        compiled(&[("t", with_rules(r#""a":{"type":"text","required":false,"read":null,"read":{}}"#, ["null", "null", "null", "null"]))]),
        compiled(&[(
            "t",
            format!(
                r#"{{"fields":{{{field}}},"indexes":[{{"fields":["a"],"unique":false,"unique":true}}],"rules":{{"read":null,"create":null,"update":null,"delete":null}}}}"#
            ),
        )]),
    ];
    for json in cases {
        let error = refused(&json);
        assert!(error.contains("duplicate field"), "{json}: {error}");
    }
}

/// A number that is not finite in a rule fails the parse of the whole schema, with no collection, rule or key named
/// (README, "Filters and rules as JSON").
#[test]
fn a_number_that_is_not_finite_in_a_rule_fails_the_whole_schema_parse() {
    for number in ["1e400", "-1E+400"] {
        let error = refused(&one(r#""title":{"type":"text","required":true}"#, "", &format!(r#"{{"title":{{"_eq":{number}}}}}"#)));
        assert!(!error.contains("things") && !error.contains("title") && !error.contains("read"), "{number}: {error}");
    }
}

// ---- Part 1d: the search index of a collection (format 5) ----

/// The fields of `things` for the search tests: two text fields, an int, an enum, a json field, and a text
/// field with a read rule.
const SEARCH_FIELDS: &str = r#""title":{"type":"text","required":true},"body":{"type":"text","required":false},"count":{"type":"int","required":false},"state":{"type":"enum","values":["a","b"],"required":false},"data":{"type":"json","required":false},"secret":{"type":"text","required":false,"read":{"_user":{"role":{"_eq":"admin"}}}}"#;

/// A compiled schema of format 7 with one collection `things` that has `SEARCH_FIELDS`, and this `search`
/// (the JSON text after `"search":`), or no key `search` for `None`.
fn searched(search: Option<&str>) -> String {
    let search = search.map_or_default(|search| format!(r#","search":{search}"#));
    format!(
        r#"{{"formatVersion":7,"collections":{{"things":{{"fields":{{{SEARCH_FIELDS}}},"indexes":[],"rules":{{"read":null,"create":null,"update":null,"delete":null}}{search}}}}}}}"#
    )
}

/// Asserts that this search is refused as `SchemaError::Invalid` of `notes/things`, for `field` (or for no
/// field), with this message.
fn refused_search(search: &str, field: Option<&str>, message: &str) {
    match Schema::from_compiled(&package("notes"), &searched(Some(search))) {
        Err(SchemaError::Invalid { collection, field: found, message: found_message }) => {
            assert_eq!(collection, "notes/things", "{search}");
            assert_eq!(found.as_deref(), field, "{search}: {found_message}");
            assert_eq!(found_message, message, "{search}");
        }
        other => panic!("{search}: not an Invalid refusal: {other:?}"),
    }
}

fn things(schema: &Schema) -> &ferrobase_data::Collection {
    &schema.collections[&address("notes/things")]
}

#[test]
fn from_compiled_reads_search() {
    let cases = [
        (r#"{"fields":["title","body"],"analyzer":"words","prefixIndex":true}"#, vec!["title", "body"], Analyzer::Words, true),
        (r#"{"fields":["body"],"analyzer":"english","prefixIndex":false}"#, vec!["body"], Analyzer::English, false),
        (r#"{"fields":["body","title"],"analyzer":"trigram","prefixIndex":false}"#, vec!["body", "title"], Analyzer::Trigram, false),
        // With trigram, prefixIndex is read as given; the engine does not use it.
        (r#"{"fields":["title"],"analyzer":"trigram","prefixIndex":true}"#, vec!["title"], Analyzer::Trigram, true),
    ];
    for (search, fields, analyzer, prefix_index) in cases {
        let schema = Schema::from_compiled(&package("notes"), &searched(Some(search))).unwrap();
        let expected = SearchIndex { fields: fields.into_iter().map(str::to_owned).collect(), analyzer, prefix_index };
        assert_eq!(things(&schema).search, Some(expected), "{search}");
    }
    // A collection with no key `search` has no index.
    assert_eq!(things(&Schema::from_compiled(&package("notes"), &searched(None)).unwrap()).search, None);
}

#[test]
fn format_4_is_refused_and_the_message_names_6() {
    let error = refused(r#"{"formatVersion":4,"collections":{}}"#);
    assert!(error.contains("formatVersion 4") && error.contains("this server reads formatVersion 7"), "{error}");
    assert!(error.contains("package \"notes\""), "{error}");
}

#[test]
fn a_search_index_with_no_field_is_refused() {
    refused_search(r#"{"fields":[],"analyzer":"words","prefixIndex":true}"#, None, "a search index needs at least one field");
}

#[test]
fn a_search_index_with_more_than_8_fields_is_refused() {
    let nine = r#"["title","body","title","body","title","body","title","body","title"]"#;
    refused_search(&format!(r#"{{"fields":{nine},"analyzer":"words","prefixIndex":true}}"#), None, "a search index has at most 8 fields");
}

#[test]
fn a_search_index_on_a_field_that_does_not_exist_is_refused() {
    refused_search(
        r#"{"fields":["title","nope"],"analyzer":"words","prefixIndex":true}"#,
        Some("nope"),
        "a search index names a field that does not exist",
    );
}

#[test]
fn a_search_index_on_id_is_refused() {
    refused_search(r#"{"fields":["id"],"analyzer":"words","prefixIndex":true}"#, Some("id"), "a search index cannot hold id");
}

#[test]
fn a_search_index_on_a_field_that_is_not_text_is_refused() {
    for (field, type_name) in [("count", "int"), ("state", "enum"), ("data", "json")] {
        refused_search(
            &format!(r#"{{"fields":["title","{field}"],"analyzer":"words","prefixIndex":true}}"#),
            Some(field),
            &format!("a search index holds only text fields; this field is of type {type_name}"),
        );
    }
}

#[test]
fn a_search_index_that_names_a_field_two_times_is_refused() {
    refused_search(
        r#"{"fields":["title","body","title"],"analyzer":"words","prefixIndex":true}"#,
        Some("title"),
        "a search index names the field more than once",
    );
}

#[test]
fn a_search_index_on_a_field_with_a_read_rule_is_refused() {
    refused_search(
        r#"{"fields":["title","secret"],"analyzer":"words","prefixIndex":true}"#,
        Some("secret"),
        r#"the search index holds the field "secret", which has a read rule; a search index cannot hold one"#,
    );
}

#[test]
fn a_search_index_with_an_unknown_analyzer_is_refused() {
    refused_search(
        r#"{"fields":["title"],"analyzer":"porter","prefixIndex":true}"#,
        None,
        r#"unknown analyzer "porter"; use words, english or trigram"#,
    );
}

#[test]
fn search_null_and_an_unknown_key_of_search_are_refused() {
    for search in [
        "null",
        r#"{"fields":["title"],"analyzer":"words","prefixIndex":true,"tokenize":"porter"}"#,
        // The compiled form always has the three keys.
        r#"{"fields":["title"],"analyzer":"words"}"#,
        r#"{"fields":["title"],"analyzer":"words","prefixIndex":"yes"}"#,
    ] {
        match Schema::from_compiled(&package("notes"), &searched(Some(search))) {
            Err(SchemaError::Parse(_)) => {}
            other => panic!("{search}: not a Parse error: {other:?}"),
        }
    }
}

/// The check is in `check_collection`, so a schema that code changed is refused by `validate` and `merge` too.
#[test]
fn validate_refuses_a_search_index_that_code_set() {
    let mut schema = Schema::from_compiled(&package("notes"), &searched(None)).unwrap();
    let index = SearchIndex { fields: vec!["title".into(), "secret".into()], analyzer: Analyzer::Words, prefix_index: true };
    schema.collections.get_mut(&address("notes/things")).unwrap().search = Some(index);
    let expected = r#"the search index holds the field "secret", which has a read rule; a search index cannot hold one"#;
    match schema.clone().validate() {
        Err(SchemaError::Invalid { collection, field, message }) => {
            assert_eq!((collection.as_str(), field.as_deref(), message.as_str()), ("notes/things", Some("secret"), expected));
        }
        other => panic!("validate did not refuse: {other:?}"),
    }
    let mut core = core_users();
    match core.merge(schema) {
        Err(SchemaError::Invalid { collection, field, message }) => {
            assert_eq!((collection.as_str(), field.as_deref(), message.as_str()), ("notes/things", Some("secret"), expected));
        }
        other => panic!("merge did not refuse: {other:?}"),
    }
}

/// A compiled schema of collections, each `(name, fields)` with the fields as the JSON text inside their braces.
fn collections(list: &[(&str, &str)]) -> String {
    let body: Vec<String> = list
        .iter()
        .map(|(name, fields)| {
            format!(r#""{name}":{{"fields":{{{fields}}},"indexes":[],"rules":{{"read":null,"create":null,"update":null,"delete":null}}}}"#)
        })
        .collect();
    format!(r#"{{"formatVersion":7,"collections":{{{}}}}}"#, body.join(","))
}

const REASSIGN: &str = r#"{"type":"relation","target":"users","onDelete":"restrict","required":false,"offboard":"reassign"}"#;
const PLAIN_USER: &str = r#"{"type":"relation","target":"users","onDelete":"restrict","required":false}"#;

#[test]
fn offboard_fields_are_listed_in_package_table_field_order() {
    let mut schema = core_users();
    // The packages, tables and fields are given out of order, so the order of the list comes from the schema.
    let tasks = collections(&[
        ("tasks", &format!(r#""owner":{REASSIGN},"assignee":{REASSIGN},"author":{PLAIN_USER}"#)),
        ("boards", &format!(r#""lead":{REASSIGN}"#)),
    ]);
    let billing = collections(&[("invoices", &format!(r#""clerk":{REASSIGN}"#))]);
    schema.merge(Schema::from_compiled(&package("tasks"), &tasks).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&package("billing"), &billing).unwrap()).unwrap();
    schema.validate().unwrap();
    let listed: Vec<(String, String)> = schema.offboard_fields().map(|(c, f)| (c.to_string(), f.to_string())).collect();
    let expected: Vec<(String, String)> =
        [("billing/invoices", "clerk"), ("tasks/boards", "lead"), ("tasks/tasks", "assignee"), ("tasks/tasks", "owner")]
            .iter()
            .map(|(c, f)| (c.to_string(), f.to_string()))
            .collect();
    assert_eq!(listed, expected);
}

/// A relation field with `onDelete` and, for `drain`, the key.
fn relation_to(target: &str, on_delete: &str, drain: bool) -> String {
    let drain = if drain { r#","drain":true"# } else { "" };
    format!(r#"{{"type":"relation","target":"{target}","onDelete":"{on_delete}","required":false{drain}}}"#)
}

/// The drain paths of `target` as text: `child.field` and the cascade chain from the target down, `collection.field`.
fn drains_of(schema: &Schema, target: &str) -> Vec<(String, Vec<String>)> {
    let target = CollectionName::parse(target).unwrap();
    schema
        .drains(&target)
        .into_iter()
        .map(|path| (format!("{}.{}", path.child, path.field), path.via.iter().map(|(c, f)| format!("{c}.{f}")).collect()))
        .collect()
}

/// `domains` <- `addresses.domain` (cascade) <- `messages.delivered_to` (set-null, drain): a delete of a domain drains
/// the messages of its addresses, and a delete of an address its own messages.
#[test]
fn the_drain_paths_follow_the_cascade_relations_down_from_the_target() {
    let json = collections(&[
        ("domains", ""),
        ("addresses", &format!(r#""domain":{}"#, relation_to("domains", "cascade", false))),
        (
            "messages",
            &format!(
                r#""delivered_to":{},"first_domain":{},"plain":{}"#,
                relation_to("addresses", "setNull", true),
                relation_to("domains", "setNull", true),
                relation_to("addresses", "setNull", false)
            ),
        ),
    ]);
    let schema = Schema::from_compiled(&package("mail"), &json).unwrap();
    assert_eq!(drains_of(&schema, "mail/addresses"), vec![("mail/messages.delivered_to".to_string(), vec![])]);
    assert_eq!(
        drains_of(&schema, "mail/domains"),
        vec![
            ("mail/messages.first_domain".to_string(), vec![]),
            ("mail/messages.delivered_to".to_string(), vec!["mail/addresses.domain".to_string()]),
        ],
        "a level before the levels below it; a field with no drain key is left out"
    );
    assert_eq!(drains_of(&schema, "mail/messages"), vec![]);
}

/// A cascade chain that comes back to a collection of the chain ends there.
#[test]
fn a_cascade_cycle_ends_a_drain_path() {
    let json = collections(&[
        ("xs", &format!(r#""y":{}"#, relation_to("ys", "cascade", false))),
        ("ys", &format!(r#""x":{}"#, relation_to("xs", "cascade", false))),
        ("nodes", &format!(r#""parent":{}"#, relation_to("nodes", "cascade", false))),
        (
            "notes",
            &format!(
                r#""x":{},"y":{},"node":{}"#,
                relation_to("xs", "setNull", true),
                relation_to("ys", "setNull", true),
                relation_to("nodes", "setNull", true)
            ),
        ),
    ]);
    let schema = Schema::from_compiled(&package("demo"), &json).unwrap();
    assert_eq!(
        drains_of(&schema, "demo/xs"),
        vec![("demo/notes.x".to_string(), vec![]), ("demo/notes.y".to_string(), vec!["demo/ys.x".to_string()])]
    );
    assert_eq!(drains_of(&schema, "demo/nodes"), vec![("demo/notes.node".to_string(), vec![])]);
}

/// The drain fields of a merged schema stay with their collections, also across packages.
#[test]
fn the_drain_paths_cross_a_package() {
    let mut schema = Schema::from_compiled(&package("mail"), &collections(&[("addresses", "")])).unwrap();
    let crm = collections(&[("leads", &format!(r#""address":{}"#, relation_to("mail/addresses", "setNull", true)))]);
    let peers = ferrobase_data::Peers { required: [package("mail")].into(), ..Default::default() };
    schema.merge(Schema::from_compiled_with_peers(&package("crm"), &crm, &peers).unwrap()).unwrap();
    assert_eq!(drains_of(&schema, "mail/addresses"), vec![("crm/leads.address".to_string(), vec![])]);
}

#[test]
fn drain_needs_a_relation_with_on_delete_set_null() {
    let cases = [
        ("a cascade relation", relation_to("notes", "cascade", true)),
        ("a restrict relation", relation_to("notes", "restrict", true)),
        ("a text field", r#"{"type":"text","required":false,"drain":true}"#.to_string()),
    ];
    for (case, field) in cases {
        let json = collections(&[("notes", ""), ("things", &format!(r#""note":{field}"#))]);
        let error = match Schema::from_compiled(&package("notes"), &json) {
            Ok(schema) => panic!("{case}: accepted: {schema:?}"),
            Err(error) => error,
        };
        assert_eq!(error.code(), "schema_invalid", "{case}: {error}");
        assert!(error.to_string().contains("drain is only for a relation with onDelete setNull"), "{case}: {error}");
    }
    // `drain: false` is the same as no key.
    let off = r#"{"type":"relation","target":"notes","onDelete":"cascade","required":false,"drain":false}"#;
    let schema = Schema::from_compiled(&package("notes"), &collections(&[("notes", ""), ("things", &format!(r#""note":{off}"#))])).unwrap();
    assert_eq!(drains_of(&schema, "notes/notes"), vec![]);
}

#[test]
fn offboard_needs_a_relation_to_core_users() {
    let cases = [
        // A local collection named users shadows the core one: the relation names the package's own table.
        ("a relation to a local users", collections(&[("users", ""), ("things", &format!(r#""who":{REASSIGN}"#))])),
        (
            "a relation to notes",
            collections(&[
                ("notes", ""),
                ("things", r#""who":{"type":"relation","target":"notes","onDelete":"restrict","required":false,"offboard":"reassign"}"#),
            ]),
        ),
        // A target of the built-in package that is not users: only the name clause refuses it.
        (
            "a relation to another core collection",
            collections(&[(
                "things",
                r#""who":{"type":"relation","target":"ferrobase/other","onDelete":"restrict","required":false,"offboard":"reassign"}"#,
            )]),
        ),
        ("a text field", collections(&[("things", r#""who":{"type":"text","required":false,"offboard":"reassign"}"#)])),
        (
            "the value keep",
            collections(&[(
                "things",
                r#""who":{"type":"relation","target":"users","onDelete":"restrict","required":false,"offboard":"keep"}"#,
            )]),
        ),
    ];
    for (case, json) in cases {
        let error = match Schema::from_compiled(&package("notes"), &json) {
            Ok(schema) => panic!("{case}: accepted: {schema:?}"),
            Err(error) => error,
        };
        assert_eq!(error.code(), "offboard_field_invalid", "{case}: {error}");
        let text = error.to_string();
        assert!(text.starts_with("offboard_field_invalid"), "{case}: {text}");
        match error {
            SchemaError::OffboardField { collection, field, .. } => {
                assert_eq!((collection.as_str(), field.as_str()), ("notes/things", "who"), "{case}");
            }
            other => panic!("{case}: not refused with OffboardField: {other:?}"),
        }
    }
}

#[test]
fn offboard_does_not_change_the_field() {
    let json = collections(&[("things", &format!(r#""marked":{REASSIGN},"plain":{PLAIN_USER}"#))]);
    let schema = Schema::from_compiled(&package("notes"), &json).unwrap();
    let things = &schema.collections[&address("notes/things")];
    assert_eq!(things.fields["marked"], things.fields["plain"]);
    let listed: BTreeSet<(String, String)> = schema.offboard_fields().map(|(c, f)| (c.to_string(), f.to_string())).collect();
    assert_eq!(listed, BTreeSet::from([("notes/things".to_string(), "marked".to_string())]));
}

#[test]
fn a_text_or_json_field_takes_max_bytes_up_to_the_row_limit_and_another_type_does_not() {
    for kind in ["text", "json"] {
        let limited = |max: &str| format!(r#""body":{{"type":"{kind}","required":false,"maxBytes":{max}}}"#);
        for max in ["1", "null", "16777216"] {
            let result = Schema::from_compiled(&package("notes"), &one(&limited(max), "", "null"));
            assert!(result.is_ok(), "{kind}, maxBytes {max}: {result:?}");
        }
        // 16 MiB and one byte: a value of that size is in no row of the store.
        for max in ["0", "-1", "1.5", "\"10\"", "16777217", "9007199254740991"] {
            refused_field(
                &limited(max),
                "body",
                "\"maxBytes\" must be null or an integer from 1 to 16777216, the most bytes that a row of the store holds",
            );
        }
    }
    let only = "\"maxBytes\" is only for a field of type text, json or file";
    refused_field(r#""size":{"type":"int","required":false,"maxBytes":10}"#, "size", only);
    refused_field(r#""flag":{"type":"bool","required":false,"maxBytes":null}"#, "flag", only);
}

#[test]
fn a_json_default_longer_than_max_bytes_is_refused() {
    // The JSON text of the default is `["éé"]`: 8 bytes.
    let data = |max: u32| format!(r#""data":{{"type":"json","required":false,"maxBytes":{max},"default":["éé"]}}"#);
    let at_the_limit = Schema::from_compiled(&package("notes"), &one(&data(8), "", "null"));
    assert!(at_the_limit.is_ok(), "{at_the_limit:?}");
    refused_field(&data(7), "data", "the default is 8 bytes of JSON text; the most is 7");
}

#[test]
fn a_field_built_in_code_with_a_bad_max_bytes_is_refused_by_validate() {
    let fields = concat!(
        r#""body":{"type":"text","required":false},"size":{"type":"int","required":false},"#,
        r#""cover":{"type":"file","required":false,"public":false,"maxBytes":null,"types":[],"thumbs":[]}"#,
    );
    let json = one(fields, "", "null");
    let loaded = Schema::from_compiled(&package("notes"), &json).unwrap();
    let validated = |field: &str, max_bytes: u64| {
        let mut schema = loaded.clone();
        let collection = schema.collections.get_mut(&address("notes/things")).unwrap();
        collection.fields.get_mut(field).unwrap().max_bytes = Some(max_bytes);
        schema.validate().map_err(|error| chain(&error))
    };
    assert_eq!(validated("body", 1), Ok(()));
    for (field, max_bytes, what) in [
        ("size", 10, "\"maxBytes\" is only for a field of type text or json"),
        // The limit of a file is in its options, so a limit here would bind nothing.
        ("cover", 10, "\"maxBytes\" is only for a field of type text or json"),
        ("body", 0, "\"maxBytes\" must be null or an integer from 1 to 16777216"),
        ("body", 16_777_217, "\"maxBytes\" must be null or an integer from 1 to 16777216"),
    ] {
        let error = validated(field, max_bytes).expect_err(field);
        assert!(error.contains("notes/things") && error.contains(&format!("\"{field}\"")) && error.contains(what), "{error}");
    }
}

#[test]
fn a_default_longer_than_max_bytes_is_refused() {
    refused_field(
        r#""body":{"type":"text","required":false,"maxBytes":4,"default":"ééé"}"#,
        "body",
        "the default is 6 bytes of text; the most is 4",
    );
    let at_the_limit = one(r#""body":{"type":"text","required":false,"maxBytes":4,"default":"éé"}"#, "", "null");
    let result = Schema::from_compiled(&package("notes"), &at_the_limit);
    assert!(result.is_ok(), "{result:?}");
}
