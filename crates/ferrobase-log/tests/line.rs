//! The line of an event (Task 1 of part 1e-4).

use std::sync::Arc;

use ferrobase_data::TestClock;
use ferrobase_log::line::{Line, MAX_FIELDS, MAX_SPANS, MAX_TEXT_BYTES, level_name, parse_level};
use ferrobase_log::test_support::lines_of;
use serde_json::json;
use tracing::Level;
use tracing::level_filters::LevelFilter;

const NOW: i64 = 1_765_000_000_000;

fn lines(work: impl FnOnce()) -> Vec<Line> {
    lines_of(Arc::new(TestClock::at(NOW)), work)
}

fn object(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match value {
        serde_json::Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

#[test]
fn l1_the_types_of_the_fields() {
    let got = lines(|| {
        tracing::info!(text = "a", small = -3i64, big = u64::MAX, flag = true, half = 0.5f64, shown = %"d", dbg = ?vec![1], "fixed text");
    });
    assert_eq!(got.len(), 1);
    let line = &got[0];
    assert_eq!(line.message, "fixed text");
    assert_eq!(line.level, Level::INFO);
    assert_eq!(line.at_ms, NOW);
    let want = object(
        json!({"text": "a", "small": -3, "big": 18_446_744_073_709_551_615_u64, "flag": true, "half": 0.5, "shown": "d", "dbg": "[1]"}),
    );
    assert_eq!(line.fields, want);
    assert_eq!(line.fields.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>());
}

#[test]
fn l2_the_message_of_server_code_is_the_message() {
    let got = lines(|| {
        tracing::warn!(target: "ferrobase::server_code", context = "notes.check", message = "app text", extra = "{\"t\":1}");
    });
    assert_eq!(got.len(), 1);
    let line = &got[0];
    assert_eq!(line.message, "app text");
    assert_eq!(line.target, "ferrobase::server_code");
    assert_eq!(line.fields, object(json!({"context": "notes.check", "extra": "{\"t\":1}"})));
}

#[test]
fn l3_the_request_id() {
    let got = lines(|| {
        let span = tracing::info_span!("write", request_id = tracing::field::Empty);
        span.record("request_id", "01REQ");
        {
            let _inside = span.enter();
            tracing::info!("in span");
            tracing::info!(request_id = "01EV", "own id");
        }
        tracing::info!("outside");
    });
    assert_eq!(got.len(), 3);
    assert_eq!(got[0].request_id.as_deref(), Some("01REQ"));
    assert_eq!(got[0].spans.len(), 1);
    assert_eq!(got[0].spans[0].name, "write");
    assert_eq!(got[0].spans[0].fields, object(json!({"request_id": "01REQ"})));
    assert_eq!(got[1].request_id.as_deref(), Some("01EV"));
    assert_eq!(got[2].request_id, None);
    assert!(got[2].spans.is_empty());
}

#[test]
fn l4_spans_outermost_first() {
    let got = lines(|| {
        let outer = tracing::info_span!("connection");
        let _outer = outer.enter();
        let inner = tracing::info_span!("ferrobase.route", route = "/x");
        let _inner = inner.enter();
        tracing::info!("deep");
    });
    assert_eq!(got.len(), 1);
    let names: Vec<&str> = got[0].spans.iter().map(|span| span.name.as_str()).collect();
    assert_eq!(names, ["connection", "ferrobase.route"]);
    assert_eq!(got[0].spans[1].fields, object(json!({"route": "/x"})));
}

/// A text of `bytes` bytes that ends in the middle of a two-byte character when a cut falls on an odd byte.
fn long_text(bytes: usize) -> String {
    let mut text = String::from("a");
    while text.len() + 2 <= bytes {
        text.push('é');
    }
    while text.len() < bytes {
        text.push('a');
    }
    text
}

#[test]
fn l5_the_cuts() {
    let over = long_text(MAX_TEXT_BYTES + 1);
    let exact = long_text(MAX_TEXT_BYTES);
    assert_eq!(over.len(), MAX_TEXT_BYTES + 1);
    assert_eq!(exact.len(), MAX_TEXT_BYTES);

    let got = lines(|| {
        tracing::info!("{over}");
        tracing::info!(big = over.as_str(), "short");
        tracing::info!("{exact}");
        tracing::info!(big = exact.as_str(), "short");
        tracing::info!(
            f01 = 1,
            f02 = 1,
            f03 = 1,
            f04 = 1,
            f05 = 1,
            f06 = 1,
            f07 = 1,
            f08 = 1,
            f09 = 1,
            f10 = 1,
            f11 = 1,
            f12 = 1,
            f13 = 1,
            f14 = 1,
            f15 = 1,
            f16 = 1,
            f17 = 1,
            f18 = 1,
            f19 = 1,
            f20 = 1,
            f21 = 1,
            f22 = 1,
            f23 = 1,
            f24 = 1,
            f25 = 1,
            f26 = 1,
            f27 = 1,
            f28 = 1,
            f29 = 1,
            f30 = 1,
            f31 = 1,
            f32 = 1,
            f33 = 1,
            f34 = 1,
            f35 = 1,
            f36 = 1,
            f37 = 1,
            f38 = 1,
            f39 = 1,
            f40 = 1,
            f41 = 1,
            f42 = 1,
            f43 = 1,
            f44 = 1,
            f45 = 1,
            f46 = 1,
            f47 = 1,
            f48 = 1,
            f49 = 1,
            f50 = 1,
            f51 = 1,
            f52 = 1,
            f53 = 1,
            f54 = 1,
            f55 = 1,
            f56 = 1,
            f57 = 1,
            f58 = 1,
            f59 = 1,
            f60 = 1,
            f61 = 1,
            f62 = 1,
            f63 = 1,
            f64 = 1,
            f65 = 1,
            "many"
        );
    });
    assert_eq!(got.len(), 5);

    let cut_message = &got[0];
    assert!(cut_message.message.ends_with(" [cut]"), "ends: {}", &cut_message.message[cut_message.message.len() - 10..]);
    assert!(cut_message.message.len() <= MAX_TEXT_BYTES);
    assert!(cut_message.message.len() > MAX_TEXT_BYTES - 10, "the cut keeps nearly all the room");
    assert_eq!(cut_message.fields.get("log.cut"), Some(&json!(true)));

    let cut_field = &got[1];
    let text = cut_field.fields.get("big").and_then(serde_json::Value::as_str).expect("the field");
    assert!(text.ends_with(" [cut]"));
    assert!(text.len() <= MAX_TEXT_BYTES);
    assert_eq!(cut_field.fields.get("log.cut"), Some(&json!(true)));

    assert_eq!(got[2].message, exact);
    assert!(!got[2].fields.contains_key("log.cut"));
    assert_eq!(got[3].fields.get("big").and_then(serde_json::Value::as_str), Some(exact.as_str()));
    assert!(!got[3].fields.contains_key("log.cut"));

    let many = &got[4];
    assert_eq!(many.fields.len(), MAX_FIELDS + 1, "64 fields and log.cut");
    assert_eq!(many.fields.get("log.cut"), Some(&json!(true)));
    assert!(many.fields.contains_key("f64"));
    assert!(!many.fields.contains_key("f65"));

    let spans = lines(|| {
        let mut guards = Vec::new();
        for depth in 0..=MAX_SPANS {
            let span = tracing::info_span!("s", depth);
            guards.push(span.entered());
        }
        tracing::info!("deepest");
    });
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].spans.len(), MAX_SPANS);
    assert_eq!(spans[0].spans[0].fields, object(json!({"depth": 1})), "the outermost span of the 17 is dropped");
    assert_eq!(spans[0].spans[MAX_SPANS - 1].fields, object(json!({"depth": 16})));
}

#[test]
fn l6_a_record_of_the_log_bridge() {
    let got = lines(|| {
        let record = tracing_log::log::Record::builder()
            .args(format_args!("hello"))
            .level(tracing_log::log::Level::Info)
            .target("rustls::client::hs")
            .module_path_static(Some("rustls::client::hs"))
            .file_static(Some("hs.rs"))
            .line(Some(7))
            .build();
        tracing_log::format_trace(&record).expect("traced");
    });
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].target, "rustls::client::hs");
    assert_eq!(got[0].message, "hello");
    assert!(got[0].fields.keys().all(|name| !name.starts_with("log.")), "fields: {:?}", got[0].fields);
}

#[test]
fn l7_level_names() {
    let pairs = [(Level::ERROR, "error"), (Level::WARN, "warn"), (Level::INFO, "info"), (Level::DEBUG, "debug"), (Level::TRACE, "trace")];
    for (level, name) in pairs {
        assert_eq!(level_name(level), name);
    }
    assert_eq!(parse_level("off"), Some(LevelFilter::OFF));
    assert_eq!(parse_level("error"), Some(LevelFilter::ERROR));
    assert_eq!(parse_level("warn"), Some(LevelFilter::WARN));
    assert_eq!(parse_level("info"), Some(LevelFilter::INFO));
    assert_eq!(parse_level("debug"), Some(LevelFilter::DEBUG));
    assert_eq!(parse_level("trace"), Some(LevelFilter::TRACE));
    for bad in ["INFO", "verbose", ""] {
        assert_eq!(parse_level(bad), None, "{bad:?}");
    }
}

#[test]
fn l8_debug_holds_no_value() {
    let got = lines(|| {
        tracing::info!(title = "val-marker-l8", "msg-marker-l8");
    });
    assert_eq!(got.len(), 1);
    let text = format!("{:?}", got[0]);
    assert!(text.contains("title"), "{text}");
    assert!(!text.contains("val-marker-l8"), "{text}");
    assert!(!text.contains("msg-marker-l8"), "{text}");
}
