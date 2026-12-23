//! Spec test 2 (plan remote-cli-1, Task 13, Q2): pages of an order with equal values give each row one time, and a
//! cursor of another query is `invalid_cursor`.

use std::collections::BTreeSet;

use ferrobase_data::test_id;
use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, document, run};

/// Q2: 25 boards of one user, 10 of them with one `rank`; pages of 4 by `rank` give each id one time. A `--cursor` with
/// another `--where` is `invalid_cursor` (exit 7); the same `--where` passes.
#[tokio::test(flavor = "multi_thread")]
async fn pages_give_each_row_one_time() {
    let app = RemoteApp::start();
    let rows: Vec<Value> =
        (0..25).map(|index| json!({"id": test_id(&format!("b{index}")), "title": format!("board {index}"), "rank": if index < 10 { 5 } else { index }})).collect();
    let all: BTreeSet<String> = rows.iter().map(|row| row["id"].as_str().expect("an id").to_owned()).collect();
    app.boards("ann", &rows).await;
    let home = ferrobase_testlog::private_tempdir();
    let login = app.login(home.path(), "main", "ann", &[]);
    assert_eq!(login.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&login.stderr));

    let owner = json!({"owner": {"_eq": test_id("ann")}}).to_string();
    let base = ["record", "list", "rmt/boards", "--order", "rank", "--limit", "4", "--where", owner.as_str(), "--json"];
    let (mut seen, mut cursor, mut pages) = (Vec::new(), None::<String>, 0);
    let last_cursor = loop {
        let mut args = base.to_vec();
        if let Some(cursor) = &cursor {
            args.extend(["--cursor", cursor.as_str()]);
        }
        let output = run(&mut app.remote(home.path(), &args));
        assert_eq!(output.status.code(), Some(0), "page {pages}: {}", String::from_utf8_lossy(&output.stderr));
        let doc = document(&output);
        let records = doc["records"].as_array().unwrap_or_else(|| panic!("no records: {doc}"));
        assert!(records.len() <= 4, "a page has at most 4 records: {doc}");
        seen.extend(records.iter().map(|record| record["id"].as_str().expect("an id").to_owned()));
        pages += 1;
        match doc["nextCursor"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break cursor,
        }
        assert!(pages <= 25, "the pages do not end");
    };
    let distinct: BTreeSet<String> = seen.iter().cloned().collect();
    assert_eq!(distinct, all, "each board comes");
    assert_eq!(seen.len(), all.len(), "no board comes two times");

    let cursor = last_cursor.expect("more than one page");
    let other = json!({"title": {"_neq": "none"}}).to_string();
    let args =
        ["record", "list", "rmt/boards", "--order", "rank", "--limit", "4", "--where", other.as_str(), "--cursor", &cursor, "--json"];
    let refused = run(&mut app.remote(home.path(), &args));
    assert_eq!(refused.status.code(), Some(7), "another query: {}", String::from_utf8_lossy(&refused.stderr));
    assert_eq!(document(&refused)["error"]["code"], "invalid_cursor", "{}", document(&refused));
    let mut same = base.to_vec();
    same.extend(["--cursor", cursor.as_str()]);
    let passed = run(&mut app.remote(home.path(), &same));
    assert_eq!(passed.status.code(), Some(0), "the same query: {}", String::from_utf8_lossy(&passed.stderr));
}
