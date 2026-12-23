//! The core collection `audit` of the real compiled core schema (`crates/ferrobase/core/schema.compiled.json`), with a
//! read rule that no user passes in place of its `_auditTarget` rule: a data test has no core `users`, and the read rule
//! is not what these tests check. A change of the core schema reaches each test that includes this file.

/// The compiled core schema, as the server embeds it.
const COMPILED: &str = include_str!("../../../ferrobase/core/schema.compiled.json");

/// A compiled schema (built-in package) with only the core collection `audit`, its read rule `{"_or": []}`.
pub fn core_audit() -> String {
    let mut compiled: serde_json::Value = serde_json::from_str(COMPILED).unwrap();
    let mut audit = compiled["collections"]["audit"].take();
    assert!(audit.is_object(), "the compiled core schema has the collection `audit`");
    audit["rules"]["read"] = serde_json::json!({"_or": []});
    serde_json::json!({"formatVersion": compiled["formatVersion"], "collections": {"audit": audit}}).to_string()
}
