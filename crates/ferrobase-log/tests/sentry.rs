//! The Sentry conversion, the allow list and the client (Task 4 of part 1e-4). No database; the transport is a
//! `RecordingTransport` and no test waits on real time.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_log::layer::{Delivery, DeliveryParts};
use ferrobase_log::sentry::{REMOVED, SentryClient, SentryConfig, SentryError, release, scrub_breadcrumb, scrub_event};
use ferrobase_log::test_support::{RecordingTransport, lines_of};
use sentry::protocol::{Breadcrumb, Context, Event, Level, Map, Request, User, Value};
use tracing_subscriber::layer::SubscriberExt;
use zeroize::Zeroizing;

/// The longest wait for a thread of a test; it ends a test that hangs, and a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);
const START_MS: i64 = 1_800_000_000_000;
const DSN: &str = "https://pubkey@o.example/1";

fn config(dsn: &str, rate: f32, transport: &Arc<RecordingTransport>) -> SentryConfig {
    SentryConfig {
        dsn: Zeroizing::new(dsn.to_owned()),
        environment: "test-env".to_owned(),
        sample_rate: rate,
        transport: Arc::new(Arc::clone(transport)),
    }
}

fn client(transport: &Arc<RecordingTransport>) -> SentryClient {
    SentryClient::new(config(DSN, 1.0, transport)).expect("a client")
}

/// A delivery with no database whose Sentry client sends to `transport`.
fn delivery_with(transport: &Arc<RecordingTransport>) -> (Delivery, DeliveryParts) {
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, parts) = Delivery::new(Arc::new(TestClock::at(START_MS)));
    delivery.set_sentry(Some(client(transport)));
    (delivery, parts)
}

fn run<T>(parts: DeliveryParts, work: impl FnOnce() -> T) -> T {
    tracing::subscriber::with_default(tracing_subscriber::registry().with(parts), work)
}

/// Waits for `n` envelopes on a thread; a hang fails the test.
fn reach(transport: &Arc<RecordingTransport>, n: usize) {
    let (done, wait) = mpsc::channel();
    let transport = Arc::clone(transport);
    let thread = std::thread::spawn(move || {
        transport.reach(n);
        let _ = done.send(());
    });
    wait.recv_timeout(HANG_GUARD).expect("the envelopes came within the hang guard");
    thread.join().expect("the thread ended");
}

fn events(transport: &RecordingTransport) -> Vec<Event<'static>> {
    transport.envelopes().iter().map(|envelope| envelope.event().expect("an event envelope").clone()).collect()
}

fn holds(transport: &RecordingTransport, text: &str) -> bool {
    transport.bytes().iter().any(|bytes| String::from_utf8_lossy(bytes).contains(text))
}

fn context<'a>(event: &'a Event<'static>, name: &str) -> &'a Map<String, Value> {
    match event.contexts.get(name) {
        Some(Context::Other(map)) => map,
        other => panic!("context {name} is a map, got {other:?}"),
    }
}

fn text<'a>(map: &'a Map<String, Value>, name: &str) -> &'a str {
    map.get(name).and_then(Value::as_str).unwrap_or_else(|| panic!("field {name} is a text"))
}

#[test]
fn s1_warn_is_an_event_and_info_a_breadcrumb() {
    let transport = RecordingTransport::new();
    let (_delivery, parts) = delivery_with(&transport);
    run(parts, || {
        tracing::info!(n = 1, "first-s1");
        tracing::debug!("debug-s1");
        tracing::warn!(request_id = "01S1", "second-s1");
    });
    reach(&transport, 1);
    let got = events(&transport);
    assert_eq!(got.len(), 1, "only the warn is an event");
    let event = &got[0];
    assert_eq!(event.level, Level::Warning);
    assert_eq!(event.logger.as_deref(), Some(module_path!()));
    assert_eq!(event.message.as_deref(), Some("second-s1"));
    assert_eq!(event.tags.get("request_id").map(String::as_str), Some("01S1"));
    assert_eq!(event.release.as_deref(), Some(release().as_str()));
    assert_eq!(event.environment.as_deref(), Some("test-env"));
    assert_eq!(event.breadcrumbs.values.len(), 1);
    let crumb = &event.breadcrumbs.values[0];
    assert_eq!(crumb.message.as_deref(), Some("first-s1"));
    assert_eq!(serde_json::to_value(&crumb.data).expect("json"), serde_json::json!({"n": 1}));
    assert!(!holds(&transport, "debug-s1"), "a debug line never goes");
}

/// The three events of S2: server code, a route that threw, a hook that failed.
fn emit_s2() {
    tracing::warn!(target: "ferrobase::server_code", context = "notes.check", message = "msg-rec-7f2", extra = "{\"title\":\"rec-7f2\"}");
    tracing::error!(error = "rec-7f2 was bad", stack = "at server/x.ts:3:9", event = "route_failed", "route_failed: the route threw");
    tracing::error!(detail = %"rec-7f2", collection = "notes/notes", kind = "before", "a hook failed; its batch fails");
}

#[test]
fn s2_no_value_of_a_record_field() {
    let transport = RecordingTransport::new();
    let (_delivery, parts) = delivery_with(&transport);
    run(parts, emit_s2);
    reach(&transport, 3);
    assert!(!holds(&transport, "rec-7f2"), "no envelope holds the value of a record field");
    let got = events(&transport);
    assert_eq!(got.len(), 3);

    assert_eq!(got[0].message.as_deref(), Some("server code: notes.check"));
    let fields = context(&got[0], "fields");
    assert_eq!(text(fields, "context"), "notes.check");
    assert_eq!(text(fields, "message"), REMOVED);
    assert_eq!(text(fields, "extra"), REMOVED);

    let fields = context(&got[1], "fields");
    assert_eq!(text(fields, "stack"), "at server/x.ts:3:9");
    assert_eq!(text(fields, "event"), "route_failed");
    assert_eq!(text(fields, "error"), REMOVED);

    let fields = context(&got[2], "fields");
    assert_eq!(text(fields, "collection"), "notes/notes");
    assert_eq!(text(fields, "kind"), "before");
    assert_eq!(text(fields, "detail"), REMOVED);

    // The twin: the log database keeps what Sentry never gets.
    let lines = lines_of(Arc::new(TestClock::at(START_MS)), emit_s2);
    assert_eq!(lines.len(), 3);
    for line in &lines {
        let kept = format!("{} {}", line.message, serde_json::to_string(&line.fields).expect("json"));
        assert!(kept.contains("rec-7f2"), "the line keeps the value: {kept}");
    }
}

#[test]
fn s3_before_send_scrubs() {
    let event = Event {
        request: Some(Request { url: Some("https://x.example/p?t=tok-s3".parse().expect("a url")), ..Request::default() }),
        user: Some(User { email: Some("u@s3.example".to_owned()), ..User::default() }),
        extra: Map::from([("k".to_owned(), Value::from("x-s3"))]),
        modules: Map::from([("m".to_owned(), "1".to_owned())]),
        contexts: Map::from([
            ("device".to_owned(), Context::Other(Map::from([("name".to_owned(), Value::from("dev-s3"))]))),
            (
                "fields".to_owned(),
                Context::Other(Map::from([("title".to_owned(), Value::from("title-s3")), ("code".to_owned(), Value::from("c1"))])),
            ),
        ]),
        tags: Map::from([("request_id".to_owned(), "01S3".to_owned()), ("email".to_owned(), "u@s3.example".to_owned())]),
        ..Event::default()
    };

    let scrubbed = scrub_event(event).expect("the event stays");
    assert!(scrubbed.request.is_none());
    assert!(scrubbed.user.is_none());
    assert!(scrubbed.extra.is_empty());
    assert!(scrubbed.modules.is_empty());
    assert!(!scrubbed.contexts.contains_key("device"));
    let fields = context(&scrubbed, "fields");
    assert_eq!(text(fields, "code"), "c1");
    assert_eq!(text(fields, "title"), REMOVED);
    assert_eq!(scrubbed.tags.keys().map(String::as_str).collect::<Vec<_>>(), ["request_id"]);
}

#[test]
fn s4_before_breadcrumb_scrubs() {
    let mut crumb = Breadcrumb::default();
    crumb.data.insert("title".to_owned(), Value::from("t-s4"));
    crumb.data.insert("count".to_owned(), Value::from(2));
    crumb.data.insert("event".to_owned(), Value::from("e"));
    let scrubbed = scrub_breadcrumb(crumb).expect("the breadcrumb stays");
    assert_eq!(text(&scrubbed.data, "title"), REMOVED);
    assert_eq!(scrubbed.data.get("count"), Some(&Value::from(2)));
    assert_eq!(text(&scrubbed.data, "event"), "e");
}

#[test]
fn s5_the_rate() {
    let transport = RecordingTransport::new();
    let off = SentryClient::new(config(DSN, 0.0, &transport)).expect("a client at rate 0");
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, parts) = Delivery::new(Arc::new(TestClock::at(START_MS)));
    delivery.set_sentry(Some(off));
    run(parts, || tracing::warn!("rate-s5"));
    delivery.set_sentry(None);
    assert_eq!(transport.envelopes().len(), 0, "rate 0 sends nothing");

    let twin = RecordingTransport::new();
    let (_delivery, parts) = delivery_with(&twin);
    run(parts, || tracing::warn!("rate-s5"));
    reach(&twin, 1);

    for rate in [1.5, f32::NAN, -0.5, f32::INFINITY] {
        let refused = SentryClient::new(config(DSN, rate, &transport)).err();
        assert_eq!(refused, Some(SentryError::SampleRate), "rate {rate}");
    }
}

#[test]
fn s6_the_rules_of_a_dsn() {
    let transport = RecordingTransport::new();
    let try_dsn = |dsn: &str| SentryClient::new(config(dsn, 1.0, &transport));
    assert!(try_dsn("https://k6@o.example/1").is_ok());
    for ok in ["http://k6@127.0.0.1:9/1", "http://k6@localhost:9/1", "http://k6@[::1]:9/1", "http://k6@127.9.9.9:9/1"] {
        assert!(try_dsn(ok).is_ok(), "{ok}");
    }
    assert_eq!(try_dsn("http://k6@o.example/1").err(), Some(SentryError::PlainHttp));
    assert_eq!(try_dsn("http://k6@127.0.0.1.example/1").err(), Some(SentryError::PlainHttp));
    assert_eq!(try_dsn("http://k6@128.0.0.1:9/1").err(), Some(SentryError::PlainHttp));
    assert_eq!(try_dsn("junk-k6").err(), Some(SentryError::NotADsn));

    for refused in [try_dsn("http://k6@o.example/1"), try_dsn("junk-k6")] {
        let error = refused.expect_err("refused");
        assert!(!format!("{error} {error:?}").contains("k6"));
    }
    let settings = config("https://k6@o.example/1", 1.0, &transport);
    assert!(!format!("{settings:?}").contains("k6"), "the Debug of the config holds no DSN");
    assert!(format!("{settings:?}").contains("test-env"));
    let made = try_dsn("https://k6@o.example/1").expect("a client");
    assert!(!format!("{made:?}").contains("k6"), "the Debug of the client holds no DSN");
}

#[test]
fn s7_no_env_and_our_options() {
    let transport = RecordingTransport::new();
    let made = client(&transport);
    let options = made.options_for_tests();
    assert!(!options.send_default_pii);
    assert!(!options.accept_invalid_certs);
    assert!(options.http_proxy.is_none());
    assert!(options.https_proxy.is_none());
    assert!(!options.default_integrations);
    assert_eq!(options.max_breadcrumbs, 50);
    let names: Vec<&str> = options.integrations.iter().map(|integration| integration.name()).collect();
    assert_eq!(names, ["contexts", "process-stacktrace"]);
}

/// A thread that logs when told to, under `dispatch`; it gives its sender and its join handle.
fn logger_thread(dispatch: &tracing::Dispatch) -> (mpsc::Sender<&'static str>, std::thread::JoinHandle<()>) {
    let (send, receive) = mpsc::channel::<&'static str>();
    let dispatch = dispatch.clone();
    let thread = std::thread::spawn(move || {
        tracing::dispatcher::with_default(&dispatch, || {
            while let Ok(marker) = receive.recv_timeout(HANG_GUARD) {
                tracing::warn!("{marker}");
            }
        });
    });
    (send, thread)
}

#[test]
fn s8_a_new_client_reaches_a_thread_that_logged_before() {
    ferrobase_testlog::keep_call_sites_open();
    let first = RecordingTransport::new();
    let second = RecordingTransport::new();
    let (delivery, parts) = Delivery::new(Arc::new(TestClock::at(START_MS)));
    delivery.set_sentry(Some(client(&first)));
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(parts));
    let (log, thread) = logger_thread(&dispatch);

    log.send("one-s8").expect("the thread runs");
    reach(&first, 1);

    delivery.set_sentry(Some(client(&second)));
    log.send("two-s8").expect("the thread runs");
    reach(&second, 1);
    assert_eq!(first.envelopes().len(), 1);
    assert_eq!(second.envelopes().len(), 1);

    delivery.set_sentry(None);
    log.send("three-s8").expect("the thread runs");
    drop(log);
    thread.join().expect("the thread ended");
    assert_eq!(first.envelopes().len(), 1);
    assert_eq!(second.envelopes().len(), 1);
}

#[test]
fn s9_the_transport_thread_is_not_captured() {
    for (name, expected) in [("sentry-transport", 0), ("other", 1)] {
        let transport = RecordingTransport::new();
        let (_delivery, parts) = delivery_with(&transport);
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(parts));
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || tracing::dispatcher::with_default(&dispatch, || tracing::warn!("loop-s9")))
            .expect("a thread")
            .join()
            .expect("the thread ended");
        assert_eq!(transport.envelopes().len(), expected, "thread {name}");
    }
}
