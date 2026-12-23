//! Spec test 5 (plan remote-cli-1, Task 14, W2 and W3): a create with `--idempotency-key` applies one time; a repeat
//! gets the number of the first commit and the record of now; two runs at the same time give one row.

use std::collections::BTreeSet;
use std::process::Output;
use std::sync::{Arc, Barrier};

use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

use crate::common::guarded_output;
use crate::remote_support::{RemoteApp, document, run, signed_in_home};

/// The ids of the records of a `record list --json` document.
fn ids_of(doc: &Value) -> BTreeSet<String> {
    let records = doc["records"].as_array().unwrap_or_else(|| panic!("the document has no records: {doc}"));
    records.iter().map(|record| record["id"].as_str().expect("each record has an id").to_owned()).collect()
}

/// W2: the same create with one key two times gives one row, and the same `seq` and `id`. After an update of the row
/// (with no key), the repeat gives the same `seq` and the record of now.
#[test]
fn a_keyed_create_applies_one_time() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let id = test_id("w2item");
    let data = json!({"id": id, "title": "w2", "owner": RemoteApp::user_id("ann")}).to_string();
    let args = ["record", "create", "rmt/items", "--data", &data, "--idempotency-key", "w2-key-0123456789", "--json"];
    let first = run(&mut app.remote(home.path(), &args));
    assert_eq!(first.status.code(), Some(0), "first: {}", String::from_utf8_lossy(&first.stderr));
    let second = run(&mut app.remote(home.path(), &args));
    assert_eq!(second.status.code(), Some(0), "repeat: {}", String::from_utf8_lossy(&second.stderr));
    let (first, second) = (document(&first), document(&second));
    assert_eq!((&first["seq"], &first["id"]), (&second["seq"], &second["id"]), "{first} {second}");
    assert!(first["seq"].is_u64(), "{first}");
    assert_eq!(first["id"], id.as_str());
    let list = run(&mut app.remote(home.path(), &["record", "list", "rmt/items", "--json"]));
    assert_eq!(ids_of(&document(&list)), BTreeSet::from([id.clone()]), "one row");

    let update = run(&mut app.remote(home.path(), &["record", "update", "rmt/items", &id, "--data", r#"{"title": "w2-later"}"#, "--json"]));
    assert_eq!(update.status.code(), Some(0), "update: {}", String::from_utf8_lossy(&update.stderr));
    let later = run(&mut app.remote(home.path(), &args));
    assert_eq!(later.status.code(), Some(0), "repeat after the update: {}", String::from_utf8_lossy(&later.stderr));
    let later = document(&later);
    assert_eq!(later["seq"], first["seq"], "the stored number: {later}");
    assert_eq!(later["record"]["title"], "w2-later", "the record of now: {later}");
}

/// W3: two runs of one keyed command, both started before either is read (a barrier), give one row and equal `seq`.
#[test]
fn two_runs_at_once_give_one_row() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let id = test_id("w3item");
    let data = json!({"id": id, "title": "w3", "owner": RemoteApp::user_id("ann")}).to_string();
    let args = ["record", "create", "rmt/items", "--data", &data, "--idempotency-key", "w3-key-0123456789", "--json"];
    let barrier = Arc::new(Barrier::new(2));
    let runs: Vec<_> = (0..2)
        .map(|_| {
            let mut command = app.remote(home.path(), &args);
            command.stdin(std::process::Stdio::null());
            let barrier = barrier.clone();
            ferrobase_log::spawn_thread(move || {
                barrier.wait();
                guarded_output(&mut command)
            })
        })
        .collect();
    let outputs: Vec<Output> = runs.into_iter().map(|handle| handle.join().expect("a run thread")).collect();
    for output in &outputs {
        assert_eq!(output.status.code(), Some(0), "a run: {}", String::from_utf8_lossy(&output.stderr));
    }
    let seqs: Vec<u64> = outputs.iter().map(|output| document(output)["seq"].as_u64().expect("a seq")).collect();
    assert_eq!(seqs[0], seqs[1], "equal seq");
    let list = run(&mut app.remote(home.path(), &["record", "list", "rmt/items", "--json"]));
    assert_eq!(ids_of(&document(&list)), BTreeSet::from([id]), "one row");
}
