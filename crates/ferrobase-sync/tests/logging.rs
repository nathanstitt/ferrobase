//! The log of server code (docs/specs/2026-12-06-js-runtime-3-design.md, sections 12.2 and 16.5; plan 2, Task 4): an
//! event of a hook is inside the span of its hook, of its write and of its connection.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The test waits on the
//! `writeResult` frame.
use ferrobase_js::PoolSettings;
use ferrobase_sync::test_support::{Client, start_with_pool, test_id};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 4,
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

/// The row of a note with the test id of `id`, owned by the user with the test id of `owner`.
fn note(id: &str, title: &str, owner: &str) -> Value {
    json!({"id": test_id(id), "title": title, "owner": test_id(owner)})
}

#[tokio::test]
async fn a_log_call_in_a_before_hook_is_inside_its_hook_its_write_and_its_connection() {
    let (logs, ()) = ferrobase_testlog::capture_async(async {
        let (server, _pool) = start_with_pool(
            SCHEMA,
            r"
            import { hooks, log } from 'ferrobase:server'
            hooks.before('notes/notes', 'create', ({ record }) => { log.info('notes.create', 'a note', { id: record.id }) })
        ",
            PoolSettings::default(),
        )
        .await;
        let mut alice = Client::connect(server.port, &test_id("alice")).await;
        let result = alice.write("w1", json!([{"op": "insert", "collection": "notes/notes", "row": note("n1", "t", "alice")}])).await;
        assert_eq!(result["ok"], true, "{result}");
    })
    .await;
    let events = logs.events_named("a note");
    assert_eq!(events.len(), 1, "{:?}", logs.events);
    let event = events[0];
    assert_eq!(event.target, "ferrobase::server_code");
    assert_eq!(event.level, tracing::Level::INFO);
    assert_eq!(event.fields["context"], "notes.create");
    assert_eq!(event.fields["extra"], format!(r#"{{"id":"{}"}}"#, test_id("n1")));
    let names: Vec<&str> = event.spans.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["connection", "write", "ferrobase.before"]);
    let hook = logs.span(event, "ferrobase.before").unwrap();
    for (field, value) in
        [("package", "app"), ("kind", "before"), ("collection", "notes/notes"), ("operation", "create"), ("depth", "0"), ("outcome", "ok")]
    {
        assert_eq!(hook[field], value, "{field}");
    }
    assert_eq!(hook["user.id"], test_id("alice"));
    assert_eq!(hook["request_id"], logs.span(event, "write").unwrap()["request_id"]);
    assert!(hook["duration_us"].parse::<u64>().is_ok());
    assert!(!hook["build_id"].is_empty());
}
