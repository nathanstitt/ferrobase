//! Spec test 18 (plan remote-cli-1, Task 14, W4 and W5; ruling 7): the record of a write answer is read as the user,
//! so a field that no user reads is not in it, and a row that the user cannot read is `null`; a delete needs `--yes`.

use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, document, run, signed_in_home};

/// The document and the stdout text of a successful `remote <args> --json`.
fn written(app: &RemoteApp, home: &std::path::Path, args: &[&str]) -> (Value, String) {
    let mut all = args.to_vec();
    all.push("--json");
    let output = run(&mut app.remote(home, &all));
    assert_eq!(output.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    (document(&output), String::from_utf8_lossy(&output.stdout).into_owned())
}

/// W4: the record of a create and of an update of an item has no `secret` (the hook writes it; no user reads it), and
/// stdout has no `hidden-` text; a create of a drop (which no user reads) gives `record: null`. The dry run and a
/// repeat of the key give the same two results.
#[test]
fn the_answer_is_read_as_the_user() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let owner = RemoteApp::user_id("ann");
    let item = json!({"title": "w4", "owner": owner}).to_string();
    let drop = json!({"title": "w4-drop", "owner": owner}).to_string();
    let keyed_item = json!({"id": ferrobase_sync::test_support::test_id("w4item"), "title": "w4", "owner": owner}).to_string();
    let keyed_drop = json!({"id": ferrobase_sync::test_support::test_id("w4drop"), "title": "w4-drop", "owner": owner}).to_string();

    for extra in [&[][..], &["--dry-run"][..]] {
        let mut args = vec!["record", "create", "rmt/items", "--data", &item];
        args.extend_from_slice(extra);
        let (doc, stdout) = written(&app, home.path(), &args);
        assert_eq!(doc["record"]["stamp"], "before", "{extra:?}: {doc}");
        assert!(doc["record"].get("secret").is_none(), "{extra:?}: the record has secret");
        assert!(!stdout.contains("hidden-"), "{extra:?}: stdout holds the hidden value");

        let mut args = vec!["record", "create", "rmt/drops", "--data", &drop];
        args.extend_from_slice(extra);
        let (doc, _) = written(&app, home.path(), &args);
        assert_eq!(doc["record"], Value::Null, "{extra:?}: a drop is not readable: {doc}");
    }

    for _ in 0..2 {
        let (doc, stdout) =
            written(&app, home.path(), &["record", "create", "rmt/items", "--data", &keyed_item, "--idempotency-key", "w4-item-key-01234"]);
        assert_eq!(doc["record"]["stamp"], "before", "{doc}");
        assert!(doc["record"].get("secret").is_none() && !stdout.contains("hidden-"), "the keyed record has secret: {doc}");
        let (doc, _) =
            written(&app, home.path(), &["record", "create", "rmt/drops", "--data", &keyed_drop, "--idempotency-key", "w4-drop-key-01234"]);
        assert_eq!(doc["record"], Value::Null, "{doc}");
    }

    let id = document(&run(&mut app.remote(home.path(), &["record", "create", "rmt/items", "--data", &item, "--json"])))["id"]
        .as_str()
        .expect("the id")
        .to_owned();
    let (doc, stdout) = written(&app, home.path(), &["record", "update", "rmt/items", &id, "--data", r#"{"title": "w4-later"}"#]);
    assert_eq!(doc["record"]["title"], "w4-later", "{doc}");
    assert!(doc["record"].get("secret").is_none() && !stdout.contains("hidden-"), "the updated record has secret: {doc}");
}

/// W5: `record delete` with no `--yes` is exit 3 `decision_needed`, and the row stays. Twin: with `--yes` the row goes.
#[test]
fn a_delete_needs_yes() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let item = json!({"title": "w5", "owner": RemoteApp::user_id("ann")}).to_string();
    let (doc, _) = written(&app, home.path(), &["record", "create", "rmt/items", "--data", &item]);
    let id = doc["id"].as_str().expect("the id").to_owned();

    let refused = run(&mut app.remote(home.path(), &["record", "delete", "rmt/items", &id, "--json"]));
    assert_eq!(refused.status.code(), Some(3), "{}", String::from_utf8_lossy(&refused.stderr));
    assert_eq!(document(&refused)["error"]["code"], "decision_needed", "{}", document(&refused));
    let kept = run(&mut app.remote(home.path(), &["record", "get", "rmt/items", &id, "--json"]));
    assert_eq!(kept.status.code(), Some(0), "the row stays: {}", String::from_utf8_lossy(&kept.stderr));

    let (doc, _) = written(&app, home.path(), &["record", "delete", "rmt/items", &id, "--yes"]);
    assert_eq!(doc["id"], id.as_str(), "{doc}");
    assert!(doc.get("record").is_none(), "a delete has no record: {doc}");
    let gone = run(&mut app.remote(home.path(), &["record", "get", "rmt/items", &id, "--json"]));
    assert_eq!(gone.status.code(), Some(6), "the row is gone: {}", String::from_utf8_lossy(&gone.stderr));
}
