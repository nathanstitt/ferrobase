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

#[derive(Clone, Default)]
struct Buffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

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

/// Review 4 of 3a, item 3: a frame id (and the collection of `sub` and `agg`) is a client's text: a span records it as
/// a quoted value, so in the text log a space and `=` in it cannot forge a field. Mutation: `id = %id` in the `write`
/// span (the code before the fix) → the line holds `id=w1 request_id=FORGED`.
#[tokio::test]
async fn a_client_text_in_a_span_is_quoted_in_the_text_log() {
    let buffer = Buffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let server = ferrobase_sync::test_support::start(SCHEMA).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let result =
        alice.write("w1 request_id=FORGED", json!([{"op": "insert", "collection": "notes/notes", "row": note("n1", "t", "alice")}])).await;
    assert_eq!(result["ok"], true, "{result}");
    alice.send(json!({"t": "sub", "id": "s1 code=FORGED", "collection": "notes/x seq=FORGED", "where": null})).await;
    // The answer of each frame (a `commit` of the write can come first).
    while alice.next().await["id"] != "s1 code=FORGED" {}
    alice.send(json!({"t": "agg", "id": "a1 code=FORGED", "collection": "notes/y seq=FORGED", "where": null, "measures": [{"fn": "count", "as": "n"}]})).await;
    while alice.next().await["id"] != "a1 code=FORGED" {}
    drop(alice);
    drop(server);
    drop(guard);
    let text = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    for quoted in [r#"id="w1 request_id=FORGED""#, r#"id="s1 code=FORGED""#, r#"collection="notes/x seq=FORGED""#, r#"id="a1 code=FORGED""#]
    {
        assert!(text.contains(quoted), "{quoted} is not in:\n{text}");
    }
    for bare in ["id=w1 ", "id=s1 ", "collection=notes/x", "id=a1 "] {
        assert!(!text.contains(bare), "{bare} is in:\n{text}");
    }
}

/// Review 4 of 3a, item 3: a frame id with a control character is refused with `invalid_message`, as an id that is
/// too long, and is not echoed; the twin with no control character is answered.
#[tokio::test]
async fn a_frame_id_with_a_control_character_is_invalid_message() {
    let server = ferrobase_sync::test_support::start(SCHEMA).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    for id in ["w1\n2026 ERROR forged", "w\u{1b}[31m", "w\u{7f}", "w\u{2028}"] {
        let frames = [
            json!({"t": "write", "id": id, "key": "0123456789abcdef", "ops": []}),
            json!({"t": "sub", "id": id, "collection": "notes/notes", "where": null}),
            json!({"t": "unsub", "id": id}),
        ];
        for frame in frames {
            alice.send(frame.clone()).await;
            let answer = alice.next().await;
            assert_eq!(
                (answer["t"].as_str(), answer["code"].as_str(), answer.get("id")),
                (Some("error"), Some("invalid_message"), None),
                "{frame}: {answer}"
            );
        }
    }
    let result = alice.write("w1 plain", json!([])).await;
    assert_eq!(result["id"], "w1 plain", "{result}");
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
