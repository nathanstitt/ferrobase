//! Ruling 12: the client crate depends on no server crate. Of the workspace crates, only `ferrobase-client-tls`,
//! `ferrobase-spawn` and `ferrobase-json` (the JSON parse boundary, which depends only on serde and serde_json) may come
//! in its `[dependencies]`.

use std::collections::BTreeSet;

/// The names of the `[dependencies]` of this crate's manifest, also those of each `[target.<cfg>.dependencies]`.
fn dependencies() -> BTreeSet<String> {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    let manifest: toml::Table = toml::from_str(&text).unwrap();
    let mut tables = vec![manifest.get("dependencies").and_then(toml::Value::as_table).expect("the manifest has [dependencies]")];
    let targets = manifest.get("target").and_then(toml::Value::as_table).into_iter().flat_map(toml::Table::values);
    tables.extend(targets.filter_map(|target| target.get("dependencies").and_then(toml::Value::as_table)));
    tables.iter().flat_map(|table| table.keys().cloned()).collect()
}

/// R1.
#[test]
fn no_server_crate() {
    let dependencies = dependencies();
    assert!(dependencies.contains("clap"), "the read found the dependencies: {dependencies:?}");
    let ours: BTreeSet<_> = dependencies.iter().filter(|name| name.starts_with("ferrobase")).map(String::as_str).collect();
    let allowed = BTreeSet::from(["ferrobase-client-tls", "ferrobase-spawn", "ferrobase-json"]);
    assert!(ours.is_subset(&allowed), "workspace crates other than {allowed:?}: {ours:?}");
}
