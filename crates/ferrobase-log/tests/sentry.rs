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
        tracing::info!(target: "ferrobase::s1", n = 1, "first-s1");
        tracing::debug!(target: "ferrobase::s1", "debug-s1");
        tracing::warn!(target: "ferrobase::s1", request_id = "01S1", "second-s1");
    });
    reach(&transport, 1);
    let got = events(&transport);
    assert_eq!(got.len(), 1, "only the warn is an event");
    let event = &got[0];
    assert_eq!(event.level, Level::Warning);
    assert_eq!(event.logger.as_deref(), Some("ferrobase::s1"));
    assert_site(event.message.as_deref(), "ferrobase::s1");
    assert_eq!(event.tags.get("request_id").map(String::as_str), Some("01S1"));
    assert_eq!(event.release.as_deref(), Some(release().as_str()));
    assert_eq!(event.environment.as_deref(), Some("test-env"));
    assert_eq!(event.breadcrumbs.values.len(), 1);
    let crumb = &event.breadcrumbs.values[0];
    assert_site(crumb.message.as_deref(), "ferrobase::s1");
    assert_eq!(serde_json::to_value(&crumb.data).expect("json"), serde_json::json!({"n": 1}));
    assert!(!holds(&transport, "debug-s1"), "a debug line never goes");
    assert!(!holds(&transport, "first-s1") && !holds(&transport, "second-s1"), "the text of a line never goes");
}

/// A Sentry message is `<target> <file>:<line>` of the call site, never the text of a line.
fn assert_site(message: Option<&str>, target: &str) {
    let message = message.expect("a message");
    let rest = message.strip_prefix(&format!("{target} {}:", file!())).unwrap_or_else(|| panic!("not a call site: {message}"));
    assert!(rest.parse::<u32>().is_ok(), "a line number follows: {message}");
}

/// The three events of S2: server code, a route that threw, a hook that failed.
fn emit_s2() {
    tracing::warn!(target: "ferrobase::server_code", context = "notes.check", message = "msg-rec-7f2", extra = "{\"title\":\"rec-7f2\"}");
    tracing::error!(target: "ferrobase::s2", error = "rec-7f2 was bad", stack = "at server/x.ts:3:9", event = "route_failed", "route_failed: the route threw");
    tracing::error!(target: "ferrobase::s2", detail = %"rec-7f2", collection = "notes/notes", kind = "before", "a hook failed; its batch fails");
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

    assert_site(got[0].message.as_deref(), "ferrobase::server_code");
    let fields = context(&got[0], "fields");
    assert_eq!(text(fields, "context"), "notes.check");
    assert_eq!(text(fields, "message"), REMOVED);
    assert_eq!(text(fields, "extra"), REMOVED);

    let fields = context(&got[1], "fields");
    assert_eq!(text(fields, "stack"), REMOVED, "the stack is the app's text");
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

#[test]
fn s10_the_text_of_a_line_never_goes() {
    let transport = RecordingTransport::new();
    let (_delivery, parts) = delivery_with(&transport);
    run(parts, || {
        // An address in an info message: a breadcrumb that rides on each later event.
        tracing::info!(target: "ferrobase::s10", "crumb {}", "u@crumb-p0.example");
        // The thrown text of a load error.
        tracing::warn!(target: "ferrobase::s10", "runtime_start_failed: {}", "the script failed: Error: tok-p1 secret");
        // A record of the `log` bridge (a dependency) with a recipient address.
        let traced = tracing_log::format_trace(
            &tracing_log::log::Record::builder()
                .args(format_args!("recipient {} rejected by server: {}", "u@p2.example", "550 no"))
                .level(tracing_log::log::Level::Warn)
                .target("lettre")
                .module_path_static(Some("lettre"))
                .file_static(Some("transport.rs"))
                .line(Some(7))
                .build(),
        );
        traced.expect("the record is traced");
    });
    reach(&transport, 2);
    for secret in ["u@crumb-p0.example", "tok-p1", "u@p2.example", "550 no"] {
        assert!(!holds(&transport, secret), "an envelope holds {secret}");
    }
    let got = events(&transport);
    assert_site(got[0].message.as_deref(), "ferrobase::s10");
    assert_eq!(got[1].message.as_deref(), Some("lettre transport.rs:7"));
}

#[test]
fn s11_a_dependency_sends_no_field_and_the_removed_names_stay_removed() {
    let transport = RecordingTransport::new();
    let (_delivery, parts) = delivery_with(&transport);
    run(parts, || {
        tracing::info!(target: "hyper::proto", code = "dep-code", n = 3, "dep-crumb");
        tracing::warn!(target: "hyper::proto", code = "dep-code", kind = "dep-kind", n = 3, "dep-warn");
        tracing::warn!(target: "ferrobase::s11", reason = "free-reason", header = "bad-header", code = "ok-code");
    });
    reach(&transport, 2);
    assert!(!holds(&transport, "dep-code") && !holds(&transport, "dep-kind"));
    let got = events(&transport);
    assert!(context(&got[0], "fields").is_empty(), "a dependency sends no field");
    assert!(got[0].breadcrumbs.values[0].data.is_empty(), "a dependency breadcrumb sends no field");
    let fields = context(&got[1], "fields");
    assert_eq!(text(fields, "reason"), REMOVED);
    assert_eq!(text(fields, "header"), REMOVED);
    assert_eq!(text(fields, "code"), "ok-code");
    assert!(!holds(&transport, "free-reason") && !holds(&transport, "bad-header"));
}

fn lines(work: impl FnOnce()) -> Vec<ferrobase_log::line::Line> {
    lines_of(Arc::new(TestClock::at(START_MS)), work)
}

#[test]
fn s12_spans_the_cut_a_server_code_breadcrumb_and_a_span_request_id() {
    let made = lines(|| {
        let span = tracing::info_span!(target: "ferrobase::s12", "ferrobase.job", job = "j", title = "span-secret", request_id = "01SP");
        span.in_scope(|| {
            tracing::warn!(target: "ferrobase::s12", code = "a".repeat(300), accent = "é".repeat(200), "s12");
            tracing::info!(target: "ferrobase::server_code", context = "c12", message = "m-s12");
        });
    });
    let event = ferrobase_log::sentry::event_of(&made[0]);
    assert_eq!(event.tags.get("request_id").map(String::as_str), Some("01SP"), "the tag comes from the span");
    let spans = context(&event, "spans");
    let job = spans.get("ferrobase.job").and_then(Value::as_object).expect("the span");
    assert_eq!(job.get("job"), Some(&Value::from("j")));
    assert_eq!(job.get("title"), Some(&Value::from(REMOVED)));
    assert!(!format!("{event:?}").contains("span-secret"));
    let fields = context(&event, "fields");
    assert_eq!(text(fields, "code").len(), 256, "an allowed text is cut at 256 bytes");
    assert_eq!(text(fields, "accent"), REMOVED);

    let crumb = ferrobase_log::sentry::breadcrumb_of(&made[1]);
    assert_site(crumb.message.as_deref(), "ferrobase::server_code");
    assert_eq!(text(&crumb.data, "context"), "c12");
    assert_eq!(text(&crumb.data, "message"), REMOVED);
    assert!(!format!("{crumb:?}").contains("m-s12"));
}

#[test]
fn s12_a_long_allowed_text_is_cut_at_a_character_boundary() {
    let made = lines(|| tracing::warn!(target: "ferrobase::s12", code = "é".repeat(200), "s12"));
    let event = ferrobase_log::sentry::event_of(&made[0]);
    let code = text(context(&event, "fields"), "code");
    assert!(code.len() <= 256 && code.len() >= 254 && code.chars().all(|c| c == 'é'));
}

#[test]
fn s12_before_send_scrubs_the_span_context() {
    let event = Event {
        contexts: Map::from([(
            "spans".to_owned(),
            Context::Other(Map::from([
                ("ferrobase.job".to_owned(), serde_json::json!({"job": "j", "title": "t-s12", "n": 2})),
                ("loose".to_owned(), Value::from("loose-s12")),
            ])),
        )]),
        ..Event::default()
    };
    let scrubbed = scrub_event(event).expect("the event stays");
    let spans = context(&scrubbed, "spans");
    assert_eq!(spans.get("ferrobase.job"), Some(&serde_json::json!({"job": "j", "title": REMOVED, "n": 2})));
    assert_eq!(spans.get("loose"), Some(&Value::from(REMOVED)));
}

#[test]
fn s13_before_send_enforces_the_message_rule() {
    let event = Event {
        logger: Some("ferrobase::s13".to_owned()),
        message: Some("thrown text tok-s13".to_owned()),
        culprit: Some("culprit-s13".to_owned()),
        transaction: Some("txn-s13".to_owned()),
        logentry: Some(sentry::protocol::LogEntry { message: "entry-s13".to_owned(), params: Vec::new() }),
        ..Event::default()
    };
    let scrubbed = scrub_event(event).expect("the event stays");
    assert!(scrubbed.message.is_none() && scrubbed.culprit.is_none() && scrubbed.transaction.is_none() && scrubbed.logentry.is_none());

    let site = Event { logger: Some("ferrobase::s13".to_owned()), message: Some("ferrobase::s13 a/b.rs:5".to_owned()), ..Event::default() };
    assert_eq!(scrub_event(site).expect("kept").message.as_deref(), Some("ferrobase::s13 a/b.rs:5"));

    let dependency = Event {
        logger: Some("hyper".to_owned()),
        contexts: Map::from([("fields".to_owned(), Context::Other(Map::from([("code".to_owned(), Value::from("dep-s13"))])))]),
        ..Event::default()
    };
    assert!(context(&scrub_event(dependency).expect("kept"), "fields").is_empty());

    let crumb = Breadcrumb {
        category: Some("hyper".to_owned()),
        message: Some("crumb text s13".to_owned()),
        data: Map::from([("code".to_owned(), Value::from("dep-s13"))]),
        ..Breadcrumb::default()
    };
    let scrubbed = scrub_breadcrumb(crumb).expect("kept");
    assert!(scrubbed.message.is_none() && scrubbed.data.is_empty());
}

#[test]
fn s14_the_options_view_prints_no_dsn() {
    let transport = RecordingTransport::new();
    let made = client(&transport);
    assert!(!format!("{:?}", made.options_for_tests()).contains("pubkey"));
}

#[test]
fn s15_an_absolute_path_is_cut_to_the_crate() {
    let made = lines(|| {
        let traced = tracing_log::format_trace(
            &tracing_log::log::Record::builder()
                .args(format_args!("s15"))
                .level(tracing_log::log::Level::Warn)
                .target("foo")
                .file_static(Some("/home/x/.cargo/registry/src/index/foo-1.0/src/lib.rs"))
                .line(Some(9))
                .build(),
        );
        traced.expect("the record is traced");
    });
    let event = ferrobase_log::sentry::event_of(&made[0]);
    assert_eq!(event.message.as_deref(), Some("foo src/lib.rs:9"));
    assert!(!format!("{event:?}").contains("/home/x"));

    let shallow = lines(|| {
        let traced = tracing_log::format_trace(
            &tracing_log::log::Record::builder()
                .args(format_args!("s15"))
                .level(tracing_log::log::Level::Warn)
                .target("foo")
                .file_static(Some("/home/nas/x.rs"))
                .line(Some(3))
                .build(),
        );
        traced.expect("the record is traced");
    });
    let event = ferrobase_log::sentry::event_of(&shallow[0]);
    assert_eq!(event.message.as_deref(), Some("foo nas/x.rs:3"), "a short absolute path keeps at most two parts");
}

#[test]
fn s16_a_server_code_context_goes_only_as_a_name() {
    let transport = RecordingTransport::new();
    let (_delivery, parts) = delivery_with(&transport);
    run(parts, || {
        tracing::info!(target: "ferrobase::server_code", context = "order a@b.example", message = "m");
        tracing::warn!(target: "ferrobase::server_code", context = "orders.sync", message = "m");
        tracing::warn!(target: "ferrobase::server_code", context = "order a@b.example", message = "m");
    });
    reach(&transport, 2);
    assert!(!holds(&transport, "a@b.example"));
    let got = events(&transport);
    assert_eq!(text(context(&got[0], "fields"), "context"), "orders.sync");
    assert_eq!(text(context(&got[1], "fields"), "context"), REMOVED);
    assert_eq!(text(&got[0].breadcrumbs.values[0].data, "context"), REMOVED);
    for bad in ["Orders", "1orders", "", "a b", &"a".repeat(65)] {
        let made = lines(|| tracing::warn!(target: "ferrobase::server_code", context = bad, message = "m"));
        let event = ferrobase_log::sentry::event_of(&made[0]);
        assert_eq!(text(context(&event, "fields"), "context"), REMOVED, "{bad:?}");
    }
}

#[test]
fn s17_a_method_goes_only_when_it_is_standard() {
    let made = lines(|| {
        for method in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "get", "X-EVIL@a.example"] {
            tracing::warn!(target: "ferrobase::s17", method, "s17");
        }
    });
    let sent: Vec<String> =
        made.iter().map(|line| text(context(&ferrobase_log::sentry::event_of(line), "fields"), "method").to_owned()).collect();
    assert_eq!(sent, ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "OTHER", "OTHER"]);
}

#[test]
fn s18_a_dependency_span_sends_no_field() {
    let mut made = lines(|| tracing::warn!(target: "ferrobase::s18", "s18"));
    let fields = serde_json::json!({"code": "dep-span-code", "job": "j"});
    let Value::Object(fields) = fields else { panic!("an object") };
    made[0].spans.push(ferrobase_log::line::SpanFields { name: "dep.span".to_owned(), target: "hyper::x".to_owned(), fields });
    let event = ferrobase_log::sentry::event_of(&made[0]);
    let spans = context(&event, "spans");
    assert_eq!(spans.get("dep.span"), Some(&serde_json::json!({})));
}

#[test]
fn s19_a_log_record_with_a_odd_target_or_file_is_replaced() {
    let made = lines(|| {
        let traced = tracing_log::format_trace(
            &tracing_log::log::Record::builder()
                .args(format_args!("s19"))
                .level(tracing_log::log::Level::Warn)
                .target("evil target@x.example")
                .file_static(Some("a b@c.rs"))
                .line(Some(4))
                .build(),
        );
        traced.expect("the record is traced");
    });
    let event = ferrobase_log::sentry::event_of(&made[0]);
    assert_eq!(event.message.as_deref(), Some("log"));
    assert_eq!(event.logger.as_deref(), Some("log"));
    assert!(!format!("{event:?}").contains("evil"));
}

/// The warn line of the log writer (`log_lines_dropped`) reaches Sentry like each other warn line (the final review,
/// item 1), and it is not queued: the database holds one report row and no row of that line.
#[test]
fn s21_the_drop_report_of_the_writer_reaches_sentry() {
    use std::os::unix::fs::PermissionsExt as _;

    use ferrobase_log::database::{CHANNEL_LINES, DatabaseConfig};
    let data = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().expect("a data directory");
    let transport = RecordingTransport::new();
    let (delivery, parts) = delivery_with(&transport);
    run(parts, || {
        delivery
            .open_database(data.path(), DatabaseConfig { level: tracing::level_filters::LevelFilter::INFO, keep_days: 14 })
            .expect("the database opens");
        let hold = delivery.hold_writer();
        tracing::info!("s21-marker");
        let (reached, wait) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            hold.reached();
            let _ = reached.send(hold);
        });
        let hold = wait.recv_timeout(HANG_GUARD).expect("the writer reached the hold");
        thread.join().expect("the thread ended");
        for _ in 0..CHANNEL_LINES + 5 {
            tracing::info!("s21-marker");
        }
        assert_eq!(delivery.dropped(), 5);
        hold.release();
        delivery.flush();
        delivery.stop();
    });
    reach(&transport, 1);
    let events = events(&transport);
    let report = events.iter().find(|event| event.logger.as_deref() == Some("ferrobase::log")).expect("the report of the writer");
    assert_eq!(report.level, Level::Warning);
    assert_eq!(context(report, "fields").get("count"), Some(&Value::from(5)));
    let query = ferrobase_log::read::Query { min_level: tracing::Level::TRACE, since: None, grep: None, limit: 100_000 };
    let (rows, _) = ferrobase_log::read::read(&ferrobase_log::database::log_file(&data.path().canonicalize().unwrap()), &query, 0).unwrap();
    let reports = rows.iter().filter(|row| row.message == "log_lines_dropped").count();
    assert_eq!(reports, 1, "the report is one row, written by the writer, and its warn line is not queued");
}

#[test]
fn s20_before_send_wants_a_path_and_a_line_number() {
    for message in ["ferrobase::x u@a.example", "ferrobase::x tok123", "ferrobase::x a@b.rs:5", "ferrobase::x a/b.rs:x"] {
        let event = Event { logger: Some("ferrobase::x".to_owned()), message: Some(message.to_owned()), ..Event::default() };
        assert!(scrub_event(event).expect("kept").message.is_none(), "{message}");
    }
    let event =
        Event { logger: Some("ferrobase::x".to_owned()), message: Some("ferrobase::x a/b-c_d.rs:5".to_owned()), ..Event::default() };
    assert!(scrub_event(event).expect("kept").message.is_some());
}
