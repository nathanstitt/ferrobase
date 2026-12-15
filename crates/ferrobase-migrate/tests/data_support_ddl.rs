//! The tests of `ferrobase-data` make their tables with a DDL helper of their own, because that crate
//! cannot depend on this one. This test checks that the helper makes the same shape as the canonical
//! DDL, for a schema with every field type and no index (the helper writes no index).
#[path = "../../ferrobase-data/tests/support/mod.rs"]
mod data_support;

use ferrobase_data::{PackageName, Schema};
use ferrobase_migrate::{compare, read_shape, wanted_shape};

const TYPES: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "people": {
            "fields": { "name": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": null, "create": null, "update": null, "delete": null }
        },
        "items": {
            "fields": {
                "title": { "type": "text", "required": true },
                "note": { "type": "text", "required": false },
                "count": { "type": "int", "required": false, "default": 3 },
                "ratio": { "type": "real", "required": false, "default": 0.5 },
                "done": { "type": "bool", "required": false, "default": false },
                "due": { "type": "date", "required": false },
                "state": { "type": "enum", "values": ["draft", "it's"], "required": false, "default": "draft" },
                "data": { "type": "json", "required": false },
                "meta": { "type": "json", "required": true },
                "attachment": { "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] },
                "person": { "type": "relation", "target": "people", "onDelete": "restrict", "required": false },
                "owner": { "type": "relation", "target": "people", "onDelete": "cascade", "required": true },
                "helper": { "type": "relation", "target": "people", "onDelete": "setNull", "required": false }
            },
            "indexes": [],
            "rules": { "read": null, "create": null, "update": null, "delete": null }
        }
    }
}"#;

#[test]
fn the_ddl_helper_makes_the_canonical_shape_of_a_collection_with_search() {
    let mut schema = Schema::from_compiled(&PackageName::parse("demo").expect("package"), TYPES).expect("schema");
    let items = schema.collections.iter_mut().find(|(name, _)| name.table() == "demo_items").expect("items").1;
    items.search = Some(ferrobase_data::SearchIndex {
        fields: vec!["title".into(), "note".into()],
        analyzer: ferrobase_data::Analyzer::Words,
        prefix_index: true,
    });
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch(&data_support::ddl(&schema)).expect("helper DDL");
    let differences = compare(&read_shape(&conn).expect("read"), &wanted_shape(&schema).expect("wanted"));
    assert!(differences.is_empty(), "{}", differences.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"));
}

#[test]
fn the_ddl_helper_of_the_data_tests_makes_the_canonical_shape() {
    let schema = Schema::from_compiled(&PackageName::parse("demo").expect("package"), TYPES).expect("schema");
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch(&data_support::ddl(&schema)).expect("helper DDL");
    let differences = compare(&read_shape(&conn).expect("read"), &wanted_shape(&schema).expect("wanted"));
    assert!(differences.is_empty(), "{}", differences.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"));
}
