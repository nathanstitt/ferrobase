//! The checked-in schema of `mailproto` (plan mail-2, Task 3; fact A7): its compiled JSON is what `schema.ts` gives. Set
//! `FERROBASE_BLESS=1` to write the JSON again; review the diff by eye.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use std::path::Path;

use ferrobase_pkg_mailproto::DECL;
use ferrobase_pkg_mailproto::test_support::MailHarness;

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

/// SC5 (rulings 5 and 40): the text keys of `_mailproto_cursors` and `_mailproto_after_commit` are `NOT NULL` (a plain
/// SQLite table lets a `TEXT PRIMARY KEY` hold NULL). `0001_mail.sql` says `NOT NULL`, and the tables are `STRICT`, which
/// also makes a key column `NOT NULL`: this test fails only if both go. A row with a NULL key is refused; the twin with a
/// key is stored.
#[tokio::test]
async fn the_private_text_keys_are_not_null() {
    let h = MailHarness::start(&[]).await;
    let refused = h
        .database()
        .with_writer(|conn| {
            [
                conn.execute("INSERT INTO _mailproto_cursors (name, seq) VALUES (NULL, 1)", ()).is_err(),
                conn.execute(
                    "INSERT INTO _mailproto_after_commit (id, kind, message, mailbox, created_at, next_at) VALUES (NULL, 'k', 'm', 'b', 1, 1)",
                    (),
                )
                .is_err(),
            ]
        })
        .expect("the writer");
    assert_eq!(refused, [true, true], "a NULL key is refused in [cursors, after_commit]");
    let stored = h
        .database()
        .with_writer(|conn| {
            [
                conn.execute("INSERT INTO _mailproto_cursors (name, seq) VALUES ('threads', 1)", ()).is_ok(),
                conn.execute(
                    "INSERT INTO _mailproto_after_commit (id, kind, message, mailbox, created_at, next_at) VALUES ('a', 'k', 'm', 'b', 1, 1)",
                    (),
                )
                .is_ok(),
            ]
        })
        .expect("the writer");
    assert_eq!(stored, [true, true], "a row with a key is stored in [cursors, after_commit]");
}
