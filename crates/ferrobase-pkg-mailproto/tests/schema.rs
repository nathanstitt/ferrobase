//! The checked-in schema of `mailproto` (plan mail-2, Task 3; fact A7): its compiled JSON is what `schema.ts` gives. Set
//! `FERROBASE_BLESS=1` to write the JSON again; review the diff by eye.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use std::path::Path;

use ferrobase_pkg_mailproto::DECL;

const PACKAGE: &str = env!("CARGO_MANIFEST_DIR");
const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

/// SC1: `schema.compiled.json` is what `schema.ts` gives.
#[tokio::test]
async fn schema_ts_gives_the_checked_in_json() {
    // The package is not in an app: the builder resolves through the example's node_modules.
    let bundle = ferrobase_build::build_schema_bundle_at(&Path::new(PACKAGE).join("schema.ts"), Path::new(EXAMPLE)).await.expect("bundle");
    let compiled = ferrobase_js::evaluate_pure(&bundle, ferrobase_js::LOAD_LIMIT).expect("evaluate");
    let now: serde_json::Value = serde_json::from_str(&compiled).expect("json");
    let path = Path::new(PACKAGE).join("schema.compiled.json");
    if std::env::var_os("FERROBASE_BLESS").is_some() {
        std::fs::write(&path, format!("{}\n", serde_json::to_string_pretty(&now).expect("pretty"))).expect("write");
        return;
    }
    let collections = now["collections"].as_object().expect("collections");
    assert!(!collections.is_empty(), "schema.ts gives collections");
    let checked_in: serde_json::Value = serde_json::from_str(DECL.schema.expect("the decl has a schema")).expect("checked-in json");
    assert!(
        checked_in == now,
        "crates/ferrobase-pkg-mailproto/schema.compiled.json is not what schema.ts gives; refresh it with FERROBASE_BLESS=1\n--- now:\n{compiled}"
    );
}
