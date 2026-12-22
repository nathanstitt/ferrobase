//! The JSON documents of `ferrobase remote` through the binary (spec 2c): the variant gives its arguments to the client
//! crate, which writes its own usage errors.

use serde_json::Value;

use crate::common::ferrobase;

/// J1.
#[test]
fn the_binary_gives_the_usage_document() {
    let output = ferrobase(&["remote", "record", "list", "--bogus", "--json"]).stdin(std::process::Stdio::null()).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    let documents: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout).into_iter().collect::<Result<_, _>>().unwrap();
    assert_eq!(documents.len(), 1, "one document: {:?}", String::from_utf8_lossy(&output.stdout));
    assert_eq!(documents[0]["error"]["code"], "usage", "{}", documents[0]);
    assert!(stderr.contains("--bogus"), "the clap text: {stderr}");
}

/// J1, the twin: `--help` after `remote` is the help of the client (the variant has no help flag of its own).
#[test]
fn the_binary_gives_the_help_of_the_client() {
    let output = ferrobase(&["remote", "--help"]).stdin(std::process::Stdio::null()).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: ferrobase remote"), "{}", String::from_utf8_lossy(&output.stdout));
}
