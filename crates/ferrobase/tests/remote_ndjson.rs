//! Spec test 13 (plan remote-cli-1, Task 13, Q5): `record list --all --ndjson` writes one line for each record and ends
//! with `end`; the log line of each v1 request (ruling 23) holds no filter text and no token.

use std::collections::BTreeSet;

use ferrobase_auth::api_tokens::SECRET_LENGTH;
use ferrobase_data::test_id;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, request_raw, run, secret_parts_in};

/// A text of the filter that must not reach the log.
const FILTER_TEXT: &str = "zq-filter-text-of-q5";

/// Q5: 9 boards in pages of 4 give 9 record lines and `{"end": {"format": 1, "count": 9}}`; the server writes one
/// `data_api` line for each of the 3 pages, with no filter text and no part of the token.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_ends_with_end_and_the_log_holds_no_secret() {
    let (app, lines) = RemoteApp::start_logged();
    let rows: Vec<Value> =
        (0..9).map(|index| json!({"id": test_id(&format!("n{index}")), "title": format!("board {index}"), "rank": index})).collect();
    app.boards("ann", &rows).await;
    let home = ferrobase_testlog::private_tempdir();
    let login = app.login(home.path(), "main", "ann", &[]);
    assert_eq!(login.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&login.stderr));
    let token = RemoteApp::stored_token(home.path(), "main");
    // The text is `<prefix>_<id>_<secret>`: the id is public and the log line names it (ruling 23); the secret is not.
    // The secret is base64url, which can hold `_`, so it is the fixed-length end of the text and not the part after the
    // last `_` (that part can be one character, which each log line holds).
    let secret = token.get(token.len().saturating_sub(SECRET_LENGTH)..).expect("a token ends with its secret").to_owned();
    assert_eq!(secret.len(), SECRET_LENGTH, "a token has a secret part");

    let filter = json!({"title": {"_neq": FILTER_TEXT}}).to_string();
    let output =
        run(&mut app.remote(home.path(), &["record", "list", "rmt/boards", "--all", "--ndjson", "--limit", "4", "--where", &filter]));
    assert_eq!(output.status.code(), Some(0), "list --all: {}", String::from_utf8_lossy(&output.stderr));
    let stream: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("a line is not JSON: {line}")))
        .collect();
    let (last, records) = stream.split_last().expect("the stream has lines");
    assert_eq!(*last, json!({"end": {"format": 1, "count": 9}}), "the last line");
    let ids: BTreeSet<&str> = records.iter().map(|line| line["record"]["id"].as_str().expect("a record line")).collect();
    let all: BTreeSet<&str> = rows.iter().map(|row| row["id"].as_str().expect("an id")).collect();
    assert_eq!(ids, all);
    assert_eq!(records.len(), 9, "each record comes one time");

    let mut logged = Vec::new();
    while logged.len() < 3 {
        let line = lines.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("{} data_api lines of 3 came", logged.len()));
        if line.contains("data_api") {
            logged.push(line);
        }
    }
    for line in &logged {
        assert!(line.contains("records.query") && line.contains("rmt/boards"), "the route and the collection: {line}");
        assert!(!line.contains(FILTER_TEXT), "a data_api line holds the filter text");
        assert_eq!(secret_parts_in(&secret, line), 0, "a data_api line holds a part of the secret of the token");
        assert!(line.contains("credential=\"token:"), "the line names the credential by its id: {line}");
    }

    // A long name of a valid form that the schema does not have is `unknown_collection`, as on the socket; the log line
    // names no collection, so the client cannot put its own text there.
    let long = format!("zq{}", "a".repeat(64 * 1024));
    let body = json!({"collection": long}).to_string();
    let (status, _, answer) = request_raw(app.url(), "POST", "/api/ferrobase/v1/records/query", Some(&token), body.as_bytes());
    assert_eq!((status, answer["error"]["code"].as_str()), (404, Some("unknown_collection")));
    let line = loop {
        let line = lines.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("no data_api line for the long name"));
        if line.contains("data_api") {
            break line;
        }
    };
    assert!(!line.contains("zqaaaa"), "the data_api line holds the long name");
    assert!(line.contains("collection=\"\"") && line.contains("code=\"unknown_collection\""), "the line has no collection");
}
