//! The text log of the binary (`ferrobase::log_format::LogFields`) with hostile text of server code and of clients
//! (review 5 of 3a, items 1 and 2): every field value that is not a number or a bool is quoted and escaped, whatever way
//! its call site recorded it, so a line feed or a `key=value` in a value cannot forge a line or a field.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. A test waits on a frame or on
//! `Jobs::idle()`; `HANG_GUARD` is a failure path only.
#[path = "common/server_code.rs"]
#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod server_code;

use std::sync::{Arc, Mutex};

use ferrobase_data::{NewJob, Origin};
use ferrobase_js::{JobSettings, PoolSettings};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use serde_json::json;
use server_code::start_built;

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Buffer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buffer {
    type Writer = Buffer;

    fn make_writer(&'a self) -> Buffer {
        self.clone()
    }
}

/// Runs `work` on a tokio runtime whose threads, and the test thread, log in the text format of the binary; the text.
fn text_log_of<F: std::future::Future<Output = ()>>(work: impl FnOnce() -> F) -> String {
    let buffer = Buffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .fmt_fields(ferrobase::log_format::LogFields)
        .with_max_level(tracing::Level::DEBUG)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
        .finish();
    let dispatch = tracing::Dispatch::new(subscriber);
    let guard = tracing::dispatcher::set_default(&dispatch);
    let on_start = dispatch.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread.
            std::mem::forget(tracing::dispatcher::set_default(&on_start));
        })
        .build()
        .unwrap();
    runtime.block_on(work());
    drop(runtime);
    drop(guard);
    String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap()
}

fn settings() -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() }
}

/// Item 1: a hook throw, a job error and a job name with a line feed and a forged line stay in one field of one line.
/// Mutation: `LogFields` writes a field recorded with `%` bare (the code before the fix) → a line starts with the forged
/// time stamp.
#[test]
fn text_of_server_code_cannot_forge_a_line_or_a_field() {
    let text = text_log_of(|| async {
        let built = start_built("forge", settings(), JobSettings { attempts: 1, ..JobSettings::for_pool(&settings()) }).await;
        let mut client = Client::connect(built.server.port, &test_id("alice")).await;
        let row = json!({ "id": test_id("n1"), "title": "t" });
        let answer =
            tokio::time::timeout(HANG_GUARD, client.write("w1", json!([{ "op": "insert", "collection": "notes/notes", "row": row }])))
                .await
                .expect("no write result");
        assert_eq!(answer["error"]["code"], "server_error", "{answer}");
        let origin = Origin { request_id: "forge-test".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        for name in ["fails", "nojob\n2026-12-11T00:00:00Z ERROR FORGED name=evil"] {
            let job = NewJob { package: "notes".to_string(), name: name.to_string(), payload: "null".to_string(), key: None, delay_ms: 0 };
            built.server.database.enqueue_job(&origin, job, None).unwrap();
        }
        tokio::time::timeout(HANG_GUARD, built.jobs.idle()).await.expect("the jobs did not become idle");
    });
    let forged: Vec<&str> = text.lines().filter(|line| line.starts_with("2026-12-11T00:00:00Z")).collect();
    assert!(forged.is_empty(), "forged lines: {forged:#?}");
    // The twin: each kind of value is in the log, inside its event's line.
    for (event, forged) in [
        ("hook_failed", r#"boom\n2026-12-11T00:00:00Z ERROR FORGED request_id=\"evil\""#),
        ("job_attempt_failed", r#"jobfail\n2026-12-11T00:00:00Z ERROR FORGED request_id=\"evil\""#),
        ("job_unknown", r#"nojob\n2026-12-11T00:00:00Z ERROR FORGED name=evil"#),
    ] {
        assert!(text.lines().any(|line| line.contains(event) && line.contains(forged)), "no {event} line with {forged}:\n{text}");
    }
}

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// Review 4 of 3a, item 3 (moved here from `ferrobase-sync/tests/logging.rs`, as the quotes now come from the text
/// format of the binary): a frame id, and the collection of `sub` and `agg`, is a client's text, so in the text log a
/// space and `=` in it cannot forge a field. Mutation: `LogFields` writes a field recorded with `%` bare → the line holds
/// `id=w1 request_id=FORGED`.
#[test]
fn a_client_text_in_a_span_is_quoted_in_the_text_log() {
    let text = text_log_of(|| async {
        let server = ferrobase_sync::test_support::start(SCHEMA).await;
        let mut alice = Client::connect(server.port, &test_id("alice")).await;
        let row = json!({ "id": test_id("n1"), "title": "t", "owner": test_id("alice") });
        let result = alice.write("w1 request_id=FORGED", json!([{"op": "insert", "collection": "notes/notes", "row": row}])).await;
        assert_eq!(result["ok"], true, "{result}");
        alice.send(json!({"t": "sub", "id": "s1 code=FORGED", "collection": "notes/x seq=FORGED", "where": null})).await;
        // The answer of each frame (a `commit` of the write can come first).
        while alice.next().await["id"] != "s1 code=FORGED" {}
        alice.send(json!({"t": "agg", "id": "a1 code=FORGED", "collection": "notes/y seq=FORGED", "where": null, "measures": [{"fn": "count", "as": "n"}]})).await;
        while alice.next().await["id"] != "a1 code=FORGED" {}
    });
    for quoted in [r#"id="w1 request_id=FORGED""#, r#"id="s1 code=FORGED""#, r#"collection="notes/x seq=FORGED""#, r#"id="a1 code=FORGED""#]
    {
        assert!(text.contains(quoted), "{quoted} is not in:\n{text}");
    }
    for bare in ["id=w1 ", "id=s1 ", "collection=notes/x", "id=a1 ", r#"id="\""#] {
        assert!(!text.contains(bare), "{bare} is in:\n{text}");
    }
}

/// Item 2: the id of an aggregate in the span of its re-run (`aggregates.rs`, recorded with `%`) is quoted. The test
/// waits for the `aggChange` of the re-run after a write. Mutation: as above → the line of the `aggregate` span holds
/// `id=a1 code=FORGED`.
#[test]
fn the_id_of_an_aggregate_is_quoted() {
    let text = text_log_of(|| async {
        let server = ferrobase_sync::test_support::start(SCHEMA).await;
        let mut alice = Client::connect(server.port, &test_id("alice")).await;
        alice.send(json!({"t": "agg", "id": "a1 code=FORGED", "collection": "notes/notes", "where": null, "measures": [{"fn": "count", "as": "n"}]})).await;
        let snapshot = tokio::time::timeout(HANG_GUARD, alice.next()).await.expect("no snapshot");
        assert_eq!(snapshot["agg"], "a1 code=FORGED", "{snapshot}");
        let row = json!({ "id": test_id("n1"), "title": "t", "owner": test_id("alice") });
        let written = alice.write("w1", json!([{ "op": "insert", "collection": "notes/notes", "row": row }])).await;
        assert_eq!(written["ok"], true, "{written}");
        loop {
            let frame = tokio::time::timeout(HANG_GUARD, alice.next()).await.expect("no aggChange");
            if frame["t"] == "aggChange" {
                break;
            }
        }
    });
    let spans: Vec<&str> = text.lines().filter(|line| line.contains("aggregate{")).collect();
    assert!(!spans.is_empty(), "no aggregate span:\n{text}");
    for line in spans {
        assert!(line.contains(r#"id="a1 code=FORGED""#), "{line}");
    }
}
