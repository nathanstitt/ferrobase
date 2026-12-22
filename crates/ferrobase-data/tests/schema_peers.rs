//! A relation and an `_exists` can name a collection of a required peer (spec 7.2, ruling 13 of plan 4a-1); a collection of an
//! optional peer or of a package that is not a peer is refused.
use std::collections::BTreeSet;

use ferrobase_data::{PackageName, Peers, Schema, SchemaError};

const NOTES: &str = r#"{"formatVersion":6,"collections":{"notes":{"fields":{"private":{"type":"bool","required":true,"default":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#;
const CORE: &str = r#"{"formatVersion":6,"collections":{"users":{"fields":{},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;

fn package(name: &str) -> PackageName {
    PackageName::parse(name).unwrap()
}

/// The schema of `crm` with `deals`: its field `note` is a relation to `target`, and its read rule has an `_exists` on `exists` over
/// the field `exists_field` of that collection.
fn crm(target: &str, exists: &str, exists_field: &str) -> String {
    format!(
        r#"{{"formatVersion":6,"collections":{{"deals":{{"fields":{{"note":{{"type":"relation","target":"{target}","onDelete":"restrict","required":false}}}},"indexes":[],"rules":{{"read":{{"_exists":{{"_collection":"{exists}","_on":{{"id":{{"_field":"note"}},"{exists_field}":false}}}}}},"create":null,"update":null,"delete":null}}}}}}}}"#
    )
}

fn crm_text() -> String {
    crm("notes/notes", "notes/notes", "private")
}

fn peers(required: &[&str], optional: &[&str]) -> Peers {
    Peers {
        required: required.iter().map(|name| package(name)).collect::<BTreeSet<_>>(),
        optional: optional.iter().map(|name| package(name)).collect::<BTreeSet<_>>(),
    }
}

fn merged(crm_part: Schema) -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&package("notes"), NOTES).unwrap()).unwrap();
    schema.merge(crm_part).unwrap();
    schema
}

#[test]
fn a_required_peer_can_be_named() {
    let part = Schema::from_compiled_with_peers(&package("crm"), &crm_text(), &peers(&["notes"], &[])).unwrap();
    let mut schema = merged(part);
    schema.validate().unwrap();
    let deals = ferrobase_data::CollectionName::parse("crm/deals").unwrap();
    let notes = ferrobase_data::CollectionName::parse("notes/notes").unwrap();
    assert_eq!(schema.dependents_of(&notes), vec![deals], "the rule of a deal depends on the notes");
}

#[test]
fn a_relation_alone_and_an_exists_alone_can_name_a_required_peer() {
    for text in [crm("notes/notes", "crm/deals", "note"), crm("crm/deals", "notes/notes", "private")] {
        // The twin of the refusals below: each text passes when the peer is required.
        let part = Schema::from_compiled_with_peers(&package("crm"), &text, &peers(&["notes"], &[])).unwrap();
        merged(part).validate().unwrap();
    }
}

#[test]
fn an_optional_peer_cannot() {
    let error = Schema::from_compiled_with_peers(&package("crm"), &crm_text(), &peers(&[], &["notes"])).unwrap_err();
    assert!(matches!(error, SchemaError::OptionalPeerReference { .. }), "{error}");
    assert_eq!(error.code(), "optional_peer_reference");
    let message = error.to_string();
    assert!(message.contains("notes/notes") && message.contains("optional peer of crm"), "{message}");
    // The exists alone, with a relation to the own package.
    let error = Schema::from_compiled_with_peers(&package("crm"), &crm("crm/deals", "notes/notes", "private"), &peers(&[], &["notes"]))
        .unwrap_err();
    assert_eq!(error.code(), "optional_peer_reference", "{error}");
    let error =
        Schema::from_compiled_with_peers(&package("crm"), &crm("notes/notes", "crm/deals", "note"), &peers(&[], &["notes"])).unwrap_err();
    assert_eq!(error.code(), "optional_peer_reference", "{error}");
}

#[test]
fn another_package_cannot() {
    let error = Schema::from_compiled_with_peers(&package("crm"), &crm_text(), &Peers::default()).unwrap_err();
    assert!(matches!(error, SchemaError::ForeignCollection { .. }), "{error}");
    assert_eq!(error.code(), "schema_foreign_collection");
    let message = error.to_string();
    assert!(message.contains("notes/notes") && message.contains("not a required peer of crm"), "{message}");
    let error = Schema::from_compiled(&package("crm"), &crm_text()).unwrap_err();
    assert_eq!(error.code(), "schema_foreign_collection", "{error}");
    // Only the exists, and only the relation.
    let error = Schema::from_compiled(&package("crm"), &crm("crm/deals", "notes/notes", "private")).unwrap_err();
    assert_eq!(error.code(), "schema_foreign_collection", "{error}");
    let error = Schema::from_compiled(&package("crm"), &crm("notes/notes", "crm/deals", "note")).unwrap_err();
    assert_eq!(error.code(), "schema_foreign_collection", "{error}");
    // An unrelated peer does not help.
    let error = Schema::from_compiled_with_peers(&package("crm"), &crm_text(), &peers(&["mail"], &[])).unwrap_err();
    assert_eq!(error.code(), "schema_foreign_collection", "{error}");
}

/// `core` is a package name like any other: `core/things` from another package is a peer address, never a built-in table.
#[test]
fn core_slash_from_another_package_is_a_peer_address() {
    // The collection `deals` of `notes`: a relation to itself, and an `_exists` on `core/things`.
    let text = crm("notes/deals", "core/things", "private");
    let error = Schema::from_compiled_with_peers(&package("notes"), &text, &Peers::default()).unwrap_err();
    assert!(matches!(error, SchemaError::ForeignCollection { .. }), "{error}");
    let message = error.to_string();
    assert!(message.contains("core/things") && message.contains("not a required peer of notes"), "{message}");
    let part = Schema::from_compiled_with_peers(&package("notes"), &text, &peers(&["core"], &[])).unwrap();
    let rule = part.collections[&ferrobase_data::CollectionName::parse("notes/deals").unwrap()].rules.read.as_ref().unwrap();
    assert_eq!(rule.dependencies(), BTreeSet::from([ferrobase_data::CollectionName::parse("core/things").unwrap()]));
}

#[test]
fn validate_refuses_a_collection_whose_peers_are_not_recorded() {
    let part = Schema::from_compiled_with_peers(&package("crm"), &crm_text(), &peers(&["notes"], &[])).unwrap();
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&package("notes"), NOTES).unwrap()).unwrap();
    // The collections are public: a caller can put them in with no record of the peers.
    schema.collections.extend(part.collections);
    let error = schema.validate().unwrap_err();
    assert_eq!(error.code(), "schema_foreign_collection", "{error}");
}

/// A second part of one package would replace the peers of the first, and so its checks: it is refused, and nothing is added.
#[test]
fn a_second_part_of_one_package_is_refused() {
    let required = peers(&["notes"], &[]);
    let first = Schema::from_compiled_with_peers(&package("crm"), &crm_text(), &required).unwrap();
    let mut schema = merged(first);
    let second_text = crm_text().replace("\"deals\"", "\"tasks\"");
    // The twin: a part of the same collections under another package merges.
    let other = Schema::from_compiled_with_peers(&package("sales"), &second_text, &peers(&["notes"], &[])).unwrap();
    let mut twin = schema.clone();
    twin.merge(other).unwrap();

    let second = Schema::from_compiled_with_peers(&package("crm"), &second_text, &required).unwrap();
    let error = schema.merge(second).unwrap_err();
    assert!(matches!(&error, SchemaError::DuplicatePackage(name) if name == "crm"), "{error}");
    assert!(!schema.collections.contains_key(&ferrobase_data::CollectionName::parse("crm/tasks").unwrap()));
}

#[test]
fn the_peers_of_a_merged_package_are_kept() {
    let part = Schema::from_compiled_with_peers(&package("crm"), &crm_text(), &peers(&["notes"], &[])).unwrap();
    let mut schema = merged(part);
    schema.validate().unwrap();
    // A second validate, after a clone, still passes: the clone keeps the peers.
    schema.clone().validate().unwrap();
}

#[test]
fn the_peer_must_have_the_collection_and_fields() {
    let required = peers(&["notes"], &[]);
    let part = Schema::from_compiled_with_peers(&package("crm"), &crm("notes/nothing", "crm/deals", "note"), &required).unwrap();
    let error = merged(part).validate().unwrap_err();
    assert_eq!(error.code(), "schema_invalid", "{error}");
    assert!(error.to_string().contains(r#"the relation target "notes/nothing" does not exist"#), "{error}");

    let part = Schema::from_compiled_with_peers(&package("crm"), &crm("crm/deals", "notes/nothing", "private"), &required).unwrap();
    let error = merged(part).validate().unwrap_err();
    assert!(error.to_string().contains("which does not exist"), "{error}");

    let part = Schema::from_compiled_with_peers(&package("crm"), &crm("crm/deals", "notes/notes", "missing"), &required).unwrap();
    let error = merged(part).validate().unwrap_err();
    let message = error.to_string();
    assert!(message.contains(r#"the field "missing" of collection "notes/notes", which does not exist"#), "{message}");
}
