//! The mail extraction adapter (plan mail-2, Task 11b): the text of an attachment comes from the background pool of the
//! convert service, which runs the worker of this crate's binary, as the server does. mail parses no attachment in the
//! server process.
use crate::log_lines::test_log_all;

use ferrobase_convert::request::Op;
use ferrobase_convert::service::{BackgroundGate, Convert, ConvertSettings, WorkerCommand};
use ferrobase_packages::package_convert::PackageConvert;
use ferrobase_pkg_mailproto::MailSettings;
use ferrobase_pkg_mailproto::extract::adapter::{ExtractAdapter, ExtractFailure, ExtractOutcome, Extractor, format_of};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::future::Future;
use std::net::TcpListener;
use std::sync::Arc;

/// The 13 fixtures that the test reads as they are, with their MIME type and the format name of the table. `a.html` is
/// the 14th: the test writes the port of its listener into it ([`html_for`]).
const FIXTURES: [(&str, &str, &str); 13] = [
    ("a.pdf", "application/pdf", "pdf"),
    ("a.docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx"),
    ("a.xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx"),
    ("a.xls", "application/vnd.ms-excel", "xls"),
    ("a.pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation", "pptx"),
    ("a.epub", "application/epub+zip", "epub"),
    ("a.rtf", "application/rtf", "rtf"),
    ("a.md", "text/markdown", "md"),
    ("a.csv", "text/csv", "csv"),
    ("a.tsv", "text/tab-separated-values", "tsv"),
    ("a.odt", "application/vnd.oasis.opendocument.text", "odt"),
    ("a.ods", "application/vnd.oasis.opendocument.spreadsheet", "ods"),
    ("a.odp", "application/vnd.oasis.opendocument.presentation", "odp"),
];

const PDF: &str = "application/pdf";

fn worker() -> WorkerCommand {
    WorkerCommand { program: env!("CARGO_BIN_EXE_ferrobase").into(), args: vec![OsString::from("convert-worker")] }
}

/// The bytes of the fixture `name` of `crates/ferrobase-pkg-mailproto/tests/fixtures/docs/`.
fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/../ferrobase-pkg-mailproto/tests/fixtures/docs/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|error| panic!("the fixture {path}: {error}"))
}

/// `a.html` with the port of the image URL set to `port`.
fn html_for(port: u16) -> Vec<u8> {
    let html = String::from_utf8(fixture("a.html")).expect("a.html is UTF-8");
    assert!(html.contains("{PORT}"), "a.html has the port mark");
    html.replace("{PORT}", &port.to_string()).into_bytes()
}

/// A listener of the test on a port of the kernel, which never blocks on `accept`.
fn listener() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener on port 0");
    listener.set_nonblocking(true).expect("the listener does not block");
    listener
}

/// The mail settings with the two required keys and `more`.
fn mail_settings(more: &[(&str, Value)]) -> MailSettings {
    let mut map =
        BTreeMap::from([("hostname".to_string(), Some(json!("mx.example.test"))), ("outbound".to_string(), Some(json!("direct")))]);
    for (key, value) in more {
        map.insert((*key).to_string(), Some(value.clone()));
    }
    MailSettings::from_map(&map).expect("the settings parse")
}

/// The convert service of one test (its wall time is `HANG_GUARD`, so a worker that ought to have ended is killed
/// there and the test fails on its assertion), the gate of the org, and the adapter with the mail settings `more`.
struct Scene {
    convert: Arc<Convert>,
    gate: BackgroundGate,
    adapter: ExtractAdapter,
}

fn scene(more: &[(&str, Value)]) -> Scene {
    let convert = Arc::new(Convert::new(ConvertSettings { timeout: HANG_GUARD, ..ConvertSettings::default() }, worker()));
    let gate = BackgroundGate::new();
    let adapter = ExtractAdapter::new(PackageConvert::new(Arc::clone(&convert), gate.clone()), &mail_settings(more));
    Scene { convert, gate, adapter }
}

/// A bound on a step that must end; it is passed only on a failure path.
async fn guarded<T>(step: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, step).await.expect("the step ends within HANG_GUARD")
}

/// The output of `call` at its first poll, or `None` when it waits.
fn at_once<T>(call: impl Future<Output = T>) -> Option<T> {
    use futures_util::FutureExt as _;
    call.now_or_never()
}

fn text_of(outcome: ExtractOutcome) -> String {
    match outcome {
        ExtractOutcome::Text(text) => text,
        other => panic!("not a text: {other:?}"),
    }
}

// X2 (B11): each of the 14 formats gives its text through the background pool; a type that the table does not have is
// not sent (no worker runs).
#[tokio::test]
async fn each_format_gives_its_text() {
    let scene = scene(&[]);
    for (name, mime, format) in FIXTURES {
        assert_eq!(format_of(mime), Some(format), "{mime}");
        let text = text_of(guarded(scene.adapter.extract(mime, fixture(name))).await);
        assert!(text.contains("ferrobase"), "{name}: {text:?}");
    }
    let listener = listener();
    let port = listener.local_addr().expect("the address of the listener").port();
    assert_eq!(format_of("text/html"), Some("html"));
    let text = text_of(guarded(scene.adapter.extract("text/html", html_for(port))).await);
    assert!(text.contains("ferrobase"), "a.html: {text:?}");
    // The type is read with no parameter and in any case.
    assert_eq!(format_of("Application/PDF; name=\"a.pdf\""), Some("pdf"));

    let running = scene.convert.running_workers();
    for mime in ["application/x-msdownload", "", "text/plain", "application/octet-stream"] {
        assert_eq!(format_of(mime), None, "{mime}");
        let outcome = guarded(scene.adapter.extract(mime, fixture("a.pdf"))).await;
        assert_eq!(outcome, ExtractOutcome::NotSupported, "{mime}");
    }
    assert!(!running.has_changed().expect("the sender is a field of the service"), "a worker ran for a type of no format");
    assert_eq!(scene.convert.live_children(), 0);
}

// X3: `extract.timeout` is the wall time of the call; at its end the service kills the worker, and the adapter gives
// `Timeout`. The twin: with one hour, the call passes. A file that the converter cannot read before the wall time is a
// crash, not a timeout.
#[tokio::test]
async fn the_timeout_kills() {
    let zero = scene(&[("extract.timeout", json!(0))]);
    let outcome = guarded(zero.adapter.extract(PDF, fixture("a.pdf"))).await;
    assert_eq!(outcome, ExtractOutcome::Failed(ExtractFailure::Timeout));
    // The service read the exit status of the killed worker before the call returned.
    assert_eq!(zero.convert.live_children(), 0);

    let hour = scene(&[("extract.timeout", json!(3_600_000))]);
    let text = text_of(guarded(hour.adapter.extract(PDF, fixture("a.pdf"))).await);
    assert!(text.contains("ferrobase"), "{text:?}");
    let broken = guarded(hour.adapter.extract(PDF, b"%PDF-1.7\nnot a document".to_vec())).await;
    assert_eq!(broken, ExtractOutcome::Failed(ExtractFailure::Crash));
    assert_eq!(hour.convert.live_children(), 0);
}

/// A CSV of about 100 KiB of two-byte characters, with a one-byte cell first, so that a cut at an even byte count
/// falls inside a character.
fn wide_csv() -> Vec<u8> {
    let mut csv = String::from("a,b\n");
    while csv.len() < 100 * 1024 {
        csv.push('x');
        csv.push_str(&"é".repeat(40));
        csv.push(',');
        csv.push_str(&"ü".repeat(40));
        csv.push('\n');
    }
    csv.into_bytes()
}

// X5: the text is cut at `maxIndexedTextBytes` at a character boundary; a file over `extract.maxInputBytes` is
// `Failed(Output)`, and no worker runs. The twins: a large limit keeps the whole text, and a file of exactly the input
// limit is sent.
#[tokio::test]
async fn a_huge_text_is_cut() {
    let whole = text_of(guarded(scene(&[]).adapter.extract("text/csv", wide_csv())).await);
    assert!(whole.len() > 1024, "the whole text: {} bytes", whole.len());
    let cut = text_of(guarded(scene(&[("maxIndexedTextBytes", json!(1024))]).adapter.extract("text/csv", wide_csv())).await);
    assert!(cut.len() <= 1024, "the cut text: {} bytes", cut.len());
    assert!(cut.len() > 1024 - 4, "the cut keeps each whole character up to the limit: {} bytes", cut.len());
    assert!(whole.starts_with(&cut), "the cut text is the start of the whole text");
    assert!(cut.chars().any(|character| character.len_utf8() == 2), "the text holds two-byte characters");

    let pdf = fixture("a.pdf");
    assert!(pdf.len() > 1024);
    let small = scene(&[("extract.maxInputBytes", json!(1024))]);
    let running = small.convert.running_workers();
    let outcome = guarded(small.adapter.extract(PDF, pdf.clone())).await;
    assert_eq!(outcome, ExtractOutcome::Failed(ExtractFailure::Output));
    assert!(!running.has_changed().expect("the sender is a field of the service"), "a worker ran for a file over the limit");
    assert_eq!(small.convert.live_children(), 0);

    let exact = scene(&[("extract.maxInputBytes", json!(pdf.len()))]);
    let text = text_of(guarded(exact.adapter.extract(PDF, pdf)).await);
    assert!(text.contains("ferrobase"), "{text:?}");
}

// X6: the worker fetches no URL of a document: the image of `a.html` points at a listener of the test, which gets no
// connection. The twin: a connection of the test is seen by the same check.
#[tokio::test]
async fn no_url_is_fetched() {
    let scene = scene(&[]);
    let listener = listener();
    let port = listener.local_addr().expect("the address of the listener").port();
    let text = text_of(guarded(scene.adapter.extract("text/html", html_for(port))).await);
    assert!(text.contains("ferrobase"), "{text:?}");
    let accepted = listener.accept();
    assert!(
        accepted.as_ref().is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock),
        "the listener got a connection: {accepted:?}"
    );

    // The kernel can queue a connection a short time after `connect` returns, so the twin waits for it: a blocking
    // `accept` on a thread of its own.
    let _client = std::net::TcpStream::connect(("127.0.0.1", port)).expect("the test connects");
    listener.set_nonblocking(false).expect("the listener blocks");
    let accepted = guarded(ferrobase_log::spawn_blocking(move || listener.accept())).await.expect("the accept thread ends");
    assert!(accepted.is_ok(), "the check sees a connection: {accepted:?}");
}

// X8: when the org's gate is taken, the adapter gives `Busy` at its first poll, with no failure line; when the gate is
// freed, `freed()` rises and the next call gives the text.
#[tokio::test]
async fn busy_is_busy() {
    let log = test_log_all("mailproto_extract::busy_is_busy");
    let scene = scene(&[]);
    let mut freed = scene.adapter.freed();
    let held = scene.convert.run_test_op_background(&scene.gate, Op::TestGate, HANG_GUARD);
    let checks = async {
        let mut running = scene.convert.running_workers();
        guarded(running.wait_for(|running| *running == 1)).await.expect("the count of running workers is kept");
        let busy = at_once(scene.adapter.extract(PDF, fixture("a.pdf")));
        assert_eq!(busy, Some(ExtractOutcome::Busy));
        assert!(!freed.has_changed().expect("the sender is a field of the service"), "nothing was freed yet");
        scene.convert.open_gate();
    };
    let (held, ()) = tokio::join!(held, checks);
    assert_eq!(held.expect("the gate worker answers").bytes, b"gate");
    guarded(freed.changed()).await.expect("the counter rises when the gate is freed");
    let text = text_of(guarded(scene.adapter.extract(PDF, fixture("a.pdf"))).await);
    assert!(text.contains("ferrobase"), "{text:?}");
    // The twin of the check: a line of the test is in the log that the check reads.
    tracing::debug!(event = "busy_is_busy_end", "the test is at its end");
    let lines = log.text();
    assert!(lines.contains("busy_is_busy_end"), "the log of the test: {lines}");
    assert!(!lines.contains("mail_extract_failed"), "{lines}");
}
