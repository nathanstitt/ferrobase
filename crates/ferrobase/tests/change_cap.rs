//! The cap on the change bytes of one transaction (`writes.maxChangeBytes`) for a client: a write over it is HTTP 413
//! with the code `write_too_large`, and the sync socket gives the same code.

use serde_json::{Value, json};

use crate::{
    common::{self, start_app_with},
    remote_support::{RemoteApp, remote_app_copy, write_request_with_id},
};

/// The title of `bytes` bytes of the board `id`.
async fn title_bytes(url: &str, token: &str, id: &str) -> usize {
    let (url, token, path) = (url.to_string(), token.to_string(), format!("/api/ferrobase/v1/records/rmt/boards/{id}"));
    let (status, body) =
        ferrobase_log::spawn_blocking(move || crate::remote_support::request(&url, "GET", &path, Some(&token), None)).await.unwrap();
    assert_eq!(status, 200, "{body}");
    body["record"]["title"].as_str().expect("a title").len()
}

/// The old and new title of an update count together, so an update of a 600 KiB title to 600 KiB is over 1 MiB though
/// the request is below it.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_write_over_the_cap_is_413_and_write_too_large() {
    let app = remote_app_copy();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(app.path(), data.path(), &["--writes-max-change-bytes", "1048576"]);
    let app = RemoteApp { app, data, server };
    let token = app.sign_in("ann").access;
    let id = ferrobase_data::test_id("board");
    let (mut client, _) = common::connect_as(app.server.port(), app.data.path(), "ann", None).await;
    let row = json!({"id": id, "title": "x".repeat(600 * 1024), "owner": ferrobase_data::test_id("ann")});
    let made = client.write("make", json!([{"op": "insert", "collection": "rmt/boards", "row": row}])).await;
    assert_eq!(made["ok"], true, "just under the cap: {}", made["error"]);

    let update = json!([{"op": "update", "collection": "rmt/boards", "id": id, "set": {"title": "y".repeat(600 * 1024)}}]);
    let answer = client.write("big", update.clone()).await;
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "write_too_large", "{answer}");

    let url = app.url().to_string();
    let body: Value = json!({ "ops": update });
    let http_token = token.clone();
    let (status, _, body) =
        ferrobase_log::spawn_blocking(move || write_request_with_id(&url, &http_token, Some("cap-key-0123456789"), &body)).await.unwrap();
    assert_eq!((status, body["error"]["code"].as_str()), (413, Some("write_too_large")), "{body}");
    assert_eq!(title_bytes(app.url(), &token, &id).await, 600 * 1024, "nothing of the write is stored");
}
