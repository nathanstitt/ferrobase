//! Spec test 3 (plan remote-cli-1, Task 13, Q3; fact B10): an order by a field that the caller cannot read sorts by
//! its masked value (null), so the positions of the rows and the cursor show no hidden value.

use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::test_id;
use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, document, run};

/// Q3: bob lists the boards of ann by `rank`, which only the owner reads, in pages of 1. No record has `rank`, each
/// cursor has null for it, and the rows come in the order of their ids: the order of rows whose `rank` is null.
#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_order_field_shows_nothing() {
    let app = RemoteApp::start();
    // The ranks are not in the order of the ids, and two boards have no rank.
    let ranks = [Some(9), Some(1), None, Some(7), Some(3), None, Some(5)];
    let rows: Vec<Value> = ranks
        .iter()
        .enumerate()
        .map(|(index, rank)| json!({"id": test_id(&format!("m{index}")), "title": format!("board {index}"), "rank": rank}))
        .collect();
    app.boards("ann", &rows).await;
    let home = ferrobase_testlog::private_tempdir();
    let login = app.login(home.path(), "main", "bob", &[]);
    assert_eq!(login.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&login.stderr));

    let owner = json!({"owner": {"_eq": test_id("ann")}}).to_string();
    let base = ["record", "list", "rmt/boards", "--order", "rank", "--limit", "1", "--where", owner.as_str(), "--json"];
    let (mut order, mut cursor) = (Vec::new(), None::<String>);
    loop {
        let mut args = base.to_vec();
        if let Some(cursor) = &cursor {
            args.extend(["--cursor", cursor.as_str()]);
        }
        let output = run(&mut app.remote(home.path(), &args));
        assert_eq!(output.status.code(), Some(0), "page: {}", String::from_utf8_lossy(&output.stderr));
        let doc = document(&output);
        for record in doc["records"].as_array().unwrap_or_else(|| panic!("no records: {doc}")) {
            assert!(record.get("rank").is_none(), "bob reads no rank of ann: {record}");
            order.push(record["id"].as_str().expect("an id").to_owned());
        }
        let Some(next) = doc["nextCursor"].as_str() else { break };
        let decoded: Value = serde_json::from_slice(&BASE64URL_NOPAD.decode(next.as_bytes()).expect("a base64url cursor")).expect("JSON");
        assert_eq!(decoded["o"], json!([null]), "the cursor holds the masked value: {decoded}");
        cursor = Some(next.to_owned());
        assert!(order.len() <= rows.len(), "the pages do not end");
    }
    let mut by_id: Vec<String> = rows.iter().map(|row| row["id"].as_str().expect("an id").to_owned()).collect();
    by_id.sort();
    assert_eq!(order, by_id, "the rows sort as rows whose rank is null");
}
