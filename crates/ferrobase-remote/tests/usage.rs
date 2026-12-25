//! Usage errors of `ferrobase remote` (spec 2c, "Rules for agents"): with `--json` a usage error is one JSON document
//! on stdout and exit 2; without it stdout is empty; `--help` and `--version` are text with exit 0.

use serde_json::Value;

use crate::support::{broken_stderr, run};

/// Each JSON value of `text`; the test fails on a text that is not a list of JSON values.
fn documents(text: &str) -> Vec<Value> {
    serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .collect::<Result<_, _>>()
        .unwrap_or_else(|error| panic!("not JSON ({error}): {text:?}"))
}

/// The one JSON document of `text`.
fn one_document(text: &str) -> Value {
    let mut documents = documents(text);
    assert_eq!(documents.len(), 1, "one document: {text:?}");
    documents.remove(0)
}

/// U1.
#[tokio::test]
async fn a_usage_error_with_json_is_one_document() {
    let ran = run(&["record", "list", "--bogus", "--json"]).await;
    assert_eq!(ran.code, 2, "stderr: {}", ran.stderr);
    let doc = one_document(&ran.stdout);
    assert_eq!(doc["error"]["code"], "usage", "{doc}");
    assert!(doc["error"]["message"].as_str().is_some_and(|message| message.contains("--bogus")), "{doc}");
    for key in ["hint", "status", "requestId", "seq"] {
        assert_eq!(doc["error"].get(key), Some(&Value::Null), "{key}: {doc}");
    }
    assert!(ran.stderr.contains("--bogus"), "the clap text is on stderr too: {}", ran.stderr);
}

/// U1, the twin: a parse that passes with `--json` is not a usage error, and still one document (here the error of no
/// context).
#[tokio::test]
async fn a_good_parse_with_json_is_not_usage() {
    let ran = run(&["record", "list", "notes/notes", "--json"]).await;
    assert_eq!(ran.code, 4, "stderr: {}", ran.stderr);
    let doc = one_document(&ran.stdout);
    assert_eq!(doc["error"]["code"], "not_signed_in", "{doc}");
}

/// U1: a `--json` after `--` is a value, not the option.
#[tokio::test]
async fn json_after_the_end_of_options_is_a_value() {
    let ran = run(&["record", "list", "--bogus", "--", "--json"]).await;
    assert_eq!(ran.code, 2);
    assert_eq!(ran.stdout, "");
}

/// U2.
#[tokio::test]
async fn a_usage_error_without_json_is_text_on_stderr() {
    let ran = run(&["record", "list", "--bogus"]).await;
    assert_eq!(ran.code, 2);
    assert_eq!(ran.stdout, "", "stdout holds the result only");
    assert!(ran.stderr.contains("--bogus") && ran.stderr.contains("Usage:"), "the clap text: {}", ran.stderr);
}

/// U3.
#[tokio::test]
async fn all_with_json_names_ndjson() {
    let ran = run(&["record", "list", "notes/notes", "--all", "--json"]).await;
    assert_eq!(ran.code, 2, "stderr: {}", ran.stderr);
    let doc = one_document(&ran.stdout);
    assert_eq!(doc["error"]["code"], "usage", "{doc}");
    assert!(doc["error"]["message"].as_str().is_some_and(|message| message.contains("--ndjson")), "{doc}");
    assert!(ran.stderr.contains("--ndjson"), "{}", ran.stderr);
}

/// U3: `--json` with `--ndjson` is refused and names `--ndjson`.
#[tokio::test]
async fn json_with_ndjson_names_ndjson() {
    for args in [
        &["record", "list", "notes/notes", "--all", "--ndjson", "--json"][..],
        &["record", "get", "notes/notes", "a", "--ndjson", "--json"][..],
    ] {
        let ran = run(args).await;
        assert_eq!(ran.code, 2, "{args:?}: {}", ran.stderr);
        let doc = one_document(&ran.stdout);
        assert_eq!(doc["error"]["code"], "usage", "{doc}");
        let message = doc["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("--ndjson") && message.contains("cannot be used together"), "{args:?}: {doc}");
    }
}

/// U3, the twin: `--all` with `--ndjson` passes the parse; the stream ends with an error line (here the error of no
/// context).
#[tokio::test]
async fn all_with_ndjson_passes_the_parse() {
    let ran = run(&["record", "list", "notes/notes", "--all", "--ndjson"]).await;
    assert_eq!(ran.code, 4, "stderr: {}", ran.stderr);
    let doc = one_document(&ran.stdout);
    assert_eq!(doc["error"]["code"], "not_signed_in", "{doc}");
}

/// `--ndjson` with a command that gives no stream is a usage error.
#[tokio::test]
async fn ndjson_is_only_for_a_stream() {
    let ran = run(&["record", "get", "notes/notes", "abc", "--ndjson"]).await;
    assert_eq!(ran.code, 2, "stderr: {}", ran.stderr);
    let doc = one_document(&ran.stdout);
    assert_eq!(doc["error"]["code"], "usage");
    assert!(doc["error"]["message"].as_str().is_some_and(|message| message.contains("only for `record list --all`")), "{doc}");
}

/// A dry run has no key, the twin: `--dry-run` alone, and a key alone, pass the parse (and then need a context).
#[tokio::test]
async fn a_dry_run_alone_passes_the_parse() {
    for flag in [&["--dry-run"][..], &["--idempotency-key", "abcdefghijklmnop"][..]] {
        let mut args = vec!["record", "create", "notes/notes", "--data", "{}", "--json"];
        args.extend_from_slice(flag);
        let ran = run(&args).await;
        assert_eq!(ran.code, 4, "{flag:?}: {}", ran.stderr);
        assert_eq!(one_document(&ran.stdout)["error"]["code"], "not_signed_in", "{flag:?}");
    }
}

/// W5: `record delete` with no `--yes` is exit 3 `decision_needed` before a context is read, so nothing is sent. Twin:
/// with `--yes` the command goes on and needs a context.
#[tokio::test]
async fn a_delete_needs_yes_before_a_context() {
    let ran = run(&["record", "delete", "notes/notes", "abc", "--json"]).await;
    assert_eq!(ran.code, 3, "stderr: {}", ran.stderr);
    let doc = one_document(&ran.stdout);
    assert_eq!(doc["error"]["code"], "decision_needed", "{doc}");
    assert!(doc["error"]["hint"].as_str().is_some_and(|hint| hint.contains("--yes")), "{doc}");
    let ran = run(&["record", "delete", "notes/notes", "abc", "--yes", "--json"]).await;
    assert_eq!(ran.code, 4, "stderr: {}", ran.stderr);
    assert_eq!(one_document(&ran.stdout)["error"]["code"], "not_signed_in");
}

/// A usage error with `--json` and a stderr that refuses the clap text still gives its one document.
#[tokio::test]
async fn a_broken_stderr_keeps_the_usage_document() {
    let (io, stdout) = broken_stderr();
    let args = ["record", "list", "--bogus", "--json"].iter().map(Into::into).collect();
    let code = ferrobase_remote::run(args, ferrobase_remote::Env::from_pairs(&[]), io).await;
    assert_eq!(code, 2);
    assert_eq!(one_document(&stdout.text())["error"]["code"], "usage");
}

/// A dry run has no key (spec 2c): `--dry-run` with `--idempotency-key` is a usage error.
#[tokio::test]
async fn a_dry_run_has_no_key() {
    let ran =
        run(&["record", "create", "notes/notes", "--data", "{}", "--dry-run", "--idempotency-key", "abcdefghijklmnop", "--json"]).await;
    assert_eq!(ran.code, 2, "stderr: {}", ran.stderr);
    assert_eq!(one_document(&ran.stdout)["error"]["code"], "usage");
}

/// `--output -` writes the body on stdout, so with `--json` it is a usage error (Task 15). Twin: with no `--json`, and
/// with a file, the parse passes and the command needs a context.
#[tokio::test]
async fn output_to_stdout_with_json_is_usage() {
    for args in
        [&["file", "download", "abc", "--output", "-", "--json"][..], &["route", "GET", "/api/notes/x", "--output", "-", "--json"][..]]
    {
        let ran = run(args).await;
        assert_eq!(ran.code, 2, "{args:?}: {}", ran.stderr);
        let doc = one_document(&ran.stdout);
        assert_eq!(doc["error"]["code"], "usage", "{args:?}: {doc}");
        assert!(doc["error"]["message"].as_str().is_some_and(|message| message.contains("--output -")), "{doc}");
    }
    let ran = run(&["file", "download", "abc", "--output", "-"]).await;
    assert_eq!((ran.code, ran.stdout.as_str()), (4, ""), "{}", ran.stderr);
    let ran = run(&["file", "download", "abc", "--output", "file.bin", "--json"]).await;
    assert_eq!(ran.code, 4, "{}", ran.stderr);
    assert_eq!(one_document(&ran.stdout)["error"]["code"], "not_signed_in");
}

/// `file download --force` with no `--output` is a usage error: the name that the server gives (chosen by the user who
/// uploaded the file) never replaces a local file. Twin: `--force` with `--output` passes the parse and needs a
/// context.
#[tokio::test]
async fn download_force_needs_output() {
    let ran = run(&["file", "download", "abc", "--force", "--json"]).await;
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    let doc = one_document(&ran.stdout);
    assert_eq!(doc["error"]["code"], "usage", "{doc}");
    assert!(doc["error"]["message"].as_str().is_some_and(|message| message.contains("--output")), "{doc}");
    let ran = run(&["file", "download", "abc", "--force", "--output", "file.bin", "--json"]).await;
    assert_eq!(ran.code, 4, "{}", ran.stderr);
    assert_eq!(one_document(&ran.stdout)["error"]["code"], "not_signed_in");
}

/// U4.
#[tokio::test]
async fn help_is_text() {
    for args in [&["--help"][..], &["record", "list", "--help", "--json"][..], &["--version"][..]] {
        let ran = run(args).await;
        assert_eq!(ran.code, 0, "{args:?}: {}", ran.stderr);
        assert!(serde_json::from_str::<Value>(&ran.stdout).is_err(), "{args:?}: text, not JSON: {}", ran.stdout);
        assert!(!ran.stdout.trim().is_empty(), "{args:?}: the text is on stdout");
        assert_eq!(ran.stderr, "", "{args:?}");
    }
    assert!(run(&["--help"]).await.stdout.contains("Usage: ferrobase remote"));
}
