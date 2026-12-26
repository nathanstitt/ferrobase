//! Test support: a proptest strategy for valid schemas.
//!
//! A schema has the core collection `users` and one to four collections of the package `notes`, each
//! with zero to six fields of every type, random `required` and defaults, relations to a collection of
//! the package or to `users`, and up to three indexes. Every schema it gives passes `Schema::validate`.
use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{Collection, CollectionName, Field, FieldType, Index, OnDelete, PackageName, Rules, Schema, Value};
use proptest::prelude::*;

/// The package of the generated collections.
pub const PACKAGE: &str = "notes";

const COLLECTIONS: [&str; 4] = ["notes", "tags", "items", "lists"];
const FIELDS: [&str; 8] = ["title", "count", "score", "flag", "due", "state", "data", "owner"];
const ENUM_VALUES: [&str; 4] = ["draft", "done", "it's", "a b"];
const JSON_TEXTS: [&str; 6] = ["null", "0", "\"x\"", "[1,2.5,\"a\"]", "{\"a\":{\"b\":[true,false]}}", "1e300"];

/// The `users` core collection: no fields but `id`.
pub fn users() -> (CollectionName, Collection) {
    let name = CollectionName::new(&PackageName::builtin(), "users").expect("name");
    (name, collection(BTreeMap::new(), Vec::new()))
}

fn id_field() -> Field {
    Field { field_type: FieldType::Text, required: true, default: None, read: None, write: None, derived: false, max_bytes: None }
}

/// A collection with these fields and the implicit `id`, and no rules.
pub fn collection(mut fields: BTreeMap<String, Field>, indexes: Vec<Index>) -> Collection {
    fields.insert("id".into(), id_field());
    Collection { fields, indexes, rules: Rules::default(), search: None }
}

/// The raw choices for one field; `build_field` turns them into a `Field`.
#[derive(Debug, Clone)]
struct FieldSpec {
    kind: u8,
    required: bool,
    with_default: bool,
    target: usize,
    on_delete: u8,
    enum_values: Vec<&'static str>,
    int: i64,
    real: f64,
    flag: bool,
    text: String,
    json: &'static str,
}

fn field_spec(targets: usize) -> impl Strategy<Value = FieldSpec> {
    let reals = prop_oneof![
        proptest::num::f64::NORMAL | proptest::num::f64::SUBNORMAL | proptest::num::f64::ZERO | proptest::num::f64::NEGATIVE,
        Just(0.1),
        Just(-0.0),
    ];
    (
        (0u8..8, any::<bool>(), any::<bool>(), 0..targets, 0u8..3),
        proptest::sample::subsequence(ENUM_VALUES.to_vec(), 1..=3),
        (any::<i64>(), reals, any::<bool>(), "[^\u{0}]{0,6}", proptest::sample::select(JSON_TEXTS.to_vec())),
    )
        .prop_map(|((kind, required, with_default, target, on_delete), enum_values, (int, real, flag, text, json))| FieldSpec {
            kind,
            required,
            with_default,
            target,
            on_delete,
            enum_values,
            int,
            real,
            flag,
            text,
            json,
        })
}

/// The largest date: the range of a JavaScript `Date`.
const MAX_DATE: i64 = 8_640_000_000_000_000;

/// The largest int: JavaScript's `Number.MAX_SAFE_INTEGER`.
const MAX_INT: i64 = 9_007_199_254_740_991;

fn build_field(spec: &FieldSpec, targets: &[CollectionName]) -> Field {
    let field_type = match spec.kind {
        0 => FieldType::Text,
        1 => FieldType::Int,
        2 => FieldType::Real,
        3 => FieldType::Bool,
        4 => FieldType::Date,
        5 => FieldType::Enum(spec.enum_values.iter().map(|v| (*v).to_string()).collect()),
        6 => FieldType::Json,
        _ => FieldType::Relation { target: targets[spec.target].clone(), on_delete: OnDelete::Restrict },
    };
    let default = match (&field_type, spec.with_default) {
        (FieldType::Relation { .. } | FieldType::File(_) | FieldType::Yjs(_), _) | (_, false) => None,
        (FieldType::Text, true) => Some(Value::Text(spec.text.clone())),
        (FieldType::Int, true) => Some(Value::Int(spec.int.rem_euclid(2 * MAX_INT + 1) - MAX_INT)),
        (FieldType::Real, true) => Some(Value::Real(spec.real)),
        (FieldType::Bool, true) => Some(Value::Bool(spec.flag)),
        (FieldType::Date, true) => Some(Value::Int(spec.int.rem_euclid(2 * MAX_DATE + 1) - MAX_DATE)),
        (FieldType::Enum(values), true) => Some(Value::Text(values[0].clone())),
        (FieldType::Json, true) => {
            let json: serde_json::Value = serde_json::from_str(spec.json).expect("json");
            // A default cannot be null.
            (!json.is_null()).then_some(Value::Json(json))
        }
    };
    let mut field = Field { field_type, required: spec.required, default, read: None, write: None, derived: false, max_bytes: None };
    if let FieldType::Relation { target, .. } = &field.field_type {
        let on_delete = match spec.on_delete {
            0 => OnDelete::Restrict,
            1 => OnDelete::Cascade,
            _ if field.nullable() => OnDelete::SetNull,
            _ => OnDelete::Cascade,
        };
        field.field_type = FieldType::Relation { target: target.clone(), on_delete };
    }
    field
}

type IndexSpec = (Vec<proptest::sample::Index>, bool);

fn collection_spec(targets: usize) -> impl Strategy<Value = (Vec<&'static str>, Vec<FieldSpec>, Vec<IndexSpec>)> {
    (
        proptest::sample::subsequence(FIELDS.to_vec(), 0..=6),
        proptest::collection::vec(field_spec(targets), 6),
        proptest::collection::vec((proptest::collection::vec(any::<proptest::sample::Index>(), 1..=2), any::<bool>()), 0..=3),
    )
}

/// A valid schema: `users` and one to four collections of the package `notes`.
pub fn schema() -> impl Strategy<Value = Schema> {
    proptest::sample::subsequence(COLLECTIONS.to_vec(), 1..=4)
        .prop_flat_map(|names| {
            let specs = proptest::collection::vec(collection_spec(names.len() + 1), names.len());
            (Just(names), specs)
        })
        .prop_map(|(names, specs)| {
            let package = PackageName::parse(PACKAGE).expect("package");
            let mut targets: Vec<CollectionName> = names.iter().map(|name| CollectionName::new(&package, name).expect("name")).collect();
            let (users_name, users_collection) = users();
            targets.push(users_name.clone());
            let mut schema = Schema::default();
            schema.collections.insert(users_name, users_collection);
            for (name, (field_names, field_specs, index_specs)) in targets.iter().zip(specs) {
                let fields: BTreeMap<String, Field> = field_names
                    .iter()
                    .zip(&field_specs)
                    .map(|(field_name, spec)| ((*field_name).to_string(), build_field(spec, &targets)))
                    .collect();
                let indexable: Vec<&String> =
                    fields.iter().filter(|(_, field)| field.field_type != FieldType::Json).map(|(name, _)| name).collect();
                let mut seen = BTreeSet::new();
                let mut indexes = Vec::new();
                if !indexable.is_empty() {
                    for (picks, unique) in index_specs {
                        let mut index_fields: Vec<String> = Vec::new();
                        for pick in picks {
                            let field = (*pick.get(&indexable)).clone();
                            if !index_fields.contains(&field) {
                                index_fields.push(field);
                            }
                        }
                        if seen.insert(index_fields.clone()) {
                            indexes.push(Index { fields: index_fields, unique });
                        }
                    }
                }
                schema.collections.insert(name.clone(), collection(fields, indexes));
            }
            schema.validate().expect("the strategy makes valid schemas");
            schema
        })
}

/// A compiled schema with no rules, from the JSON text of its collections.
pub fn compiled(package: &PackageName, collections: &str) -> Schema {
    Schema::from_compiled(package, &format!(r#"{{"formatVersion":7,"collections":{{{collections}}}}}"#)).expect("schema")
}

const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;

/// The core collection `users` and the collection `demo/things`, whose table `demo_things` has a field
/// of each kind that has a constraint: json, bool, a text and an int default, a relation, an enum, a
/// required text, a unique index and a two-field index.
pub fn things() -> Schema {
    let mut schema = compiled(&PackageName::builtin(), &format!(r#""users":{{"fields":{{}},"indexes":[],{NO_RULES}}}"#));
    let fields = r#"
        "data": {"type": "json", "required": false},
        "flag": {"type": "bool", "required": false, "default": false},
        "label": {"type": "text", "required": false, "default": "x"},
        "n": {"type": "int", "required": false, "default": 0},
        "owner": {"type": "relation", "target": "users", "onDelete": "restrict", "required": false},
        "state": {"type": "enum", "values": ["a", "b"], "required": false},
        "title": {"type": "text", "required": true}"#;
    let indexes = r#"{"fields": ["title"], "unique": true}, {"fields": ["owner", "state"], "unique": false}"#;
    let app = compiled(
        &PackageName::parse("demo").expect("package"),
        &format!(r#""things":{{"fields":{{{fields}}},"indexes":[{indexes}],{NO_RULES}}}"#),
    );
    schema.merge(app).expect("merge");
    schema.validate().expect("valid");
    schema
}
