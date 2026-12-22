//! The convert service: its places, its wait, its wall-time kill, and its map of failures. Each test starts the
//! worker of this crate's binary through `Convert`, as the server does. The last tests (J7, J8) call `convert` of
//! `ferrobase:server` from a route of a served app.
use crate::server_code;

use crate::common;

#[cfg(target_os = "linux")]
use crate::fonts;

use ferrobase_convert::frame::{FrameError, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES};
use ferrobase_convert::model_depth::MAX_MODEL_DEPTH;
use ferrobase_convert::request::{ModelFormat, Op};
use ferrobase_convert::service::{BackgroundGate, Cause, Convert, ConvertError, ConvertSettings, UNSUPPORTED_MESSAGE, WorkerCommand};
use ferrobase_sync::test_support::HANG_GUARD;
use std::ffi::OsString;
use std::future::Future;
use std::time::Duration;

fn worker() -> WorkerCommand {
    WorkerCommand { program: env!("CARGO_BIN_EXE_ferrobase").into(), args: vec![OsString::from("convert-worker")] }
}

/// The settings of a test: the defaults, with `HANG_GUARD` as the wall time, so that a worker that ought to have ended
/// is killed there and the test fails on its assertion.
fn settings() -> ConvertSettings {
    ConvertSettings { timeout: HANG_GUARD, ..ConvertSettings::default() }
}

fn service() -> Convert {
    Convert::new(settings(), worker())
}

/// A bound on a step that must end; it is passed only on a failure path.
async fn guarded<T>(step: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, step).await.expect("the step ends within HANG_GUARD")
}

fn hello_docx() -> Vec<u8> {
    use omnidoc_docx::{Block, Document, ParaChild, Paragraph, Run, RunContent};
    let run = Run { props: Default::default(), content: RunContent::Text("Hello".to_string()), kept: None };
    let paragraph = Paragraph { props: Default::default(), content: vec![ParaChild::Run(run)], kept: None };
    let document = Document { body: vec![Block::Paragraph(paragraph)], ..Document::default() };
    document.to_bytes().expect("the document is written")
}

/// C1 and C2 through the service.
async fn file_and_text(convert: &Convert) {
    let pdf = convert.file(hello_docx(), "docx", "pdf").await.expect("the docx converts to pdf");
    assert!(pdf.bytes.starts_with(b"%PDF-"));
    let text = convert.text(hello_docx(), "docx").await.expect("the text of the docx");
    assert!(text.text.contains("Hello"), "text: {:?}", text.text);
}

// K0
#[tokio::test]
async fn file_and_text_through_the_service() {
    let convert = service();
    file_and_text(&convert).await;
    assert_eq!(convert.live_children(), 0);
}

/// A docx whose `word/document.xml` is 64 MiB of one fixed paragraph (about 1.8 million paragraphs), deflated by the
/// zip writer of omnidoc. It is under the part limit of omnidoc (256 MiB), so only the memory limit of the worker stops
/// its model.
#[cfg(target_os = "linux")]
fn zip_bomb() -> Vec<u8> {
    const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    const PARAGRAPH: &[u8] = b"<w:p><w:r><w:t>bomb</w:t></w:r></w:p>";
    let head = format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="{W}"><w:body>"#);
    let tail = b"</w:body></w:document>";
    let size = 64usize << 20;
    let mut document = Vec::with_capacity(size + tail.len() + PARAGRAPH.len());
    document.extend_from_slice(head.as_bytes());
    while document.len() < size {
        document.extend_from_slice(PARAGRAPH);
    }
    document.extend_from_slice(tail);
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let (time, date) = omnidoc_zip::dos_time(2026, 12, 19, 0, 0, 0);
    let mut writer = omnidoc_zip::Writer::new();
    writer.add_deflated(b"[Content_Types].xml", content_types, time, date).expect("the entry is added");
    writer.add_deflated(b"_rels/.rels", rels, time, date).expect("the entry is added");
    writer.add_deflated(b"word/document.xml", &document, time, date).expect("the entry is added");
    drop(document);
    writer.finish().expect("the archive is written")
}

// K1. Linux only: macOS does not enforce the address-space limit (ruling 6), so there the model of the bomb would be
// made in full. The memory limit is 512 MiB, the limit of L1. The worker and its small allocations fit under it (the
// twin of L1 passes), but the model of the 1.8 million paragraphs of the bomb is far larger.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_zip_bomb_is_convert_failed() {
    let bomb = zip_bomb();
    assert!(bomb.len() < 4 << 20, "the bomb is small: {} bytes", bomb.len());
    let convert = Convert::new(ConvertSettings { memory_mb: 512, ..settings() }, worker());
    let result = convert.text(bomb, "docx").await;
    assert!(matches!(result, Err(ConvertError::Failed)), "result: {result:?}");
    // The twin: under the same settings, after the bomb, the calls of K0 (a docx to pdf, and its text) work.
    file_and_text(&convert).await;
}

/// The fuzz output of omnidoc's `open_xls` target (11,264 fixed bytes; see `budget-bomb.xls.license`). With omnidoc's
/// default cell budget its open took 1.96 GB.
#[cfg(target_os = "linux")]
fn budget_bomb() -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/convert/budget-bomb.xls");
    std::fs::read(path).expect("the fixture is read")
}

/// A workbook of three small sheets, made by the editor of omnidoc from fixed values.
#[cfg(target_os = "linux")]
fn three_sheets() -> Vec<u8> {
    let mut file = omnidoc_xlsx::File::new();
    for (index, name) in ["Sheet1", "Costs", "Notes"].into_iter().enumerate() {
        let mut sheet = if index == 0 { file.sheet(name) } else { file.add_sheet(name) }.expect("the sheet is there");
        for (row, amount) in (1..=20).zip((1..=20u8).map(|step| f64::from(step) * 1.5)) {
            sheet.set_string(row, 1, &format!("{name} {row}")).expect("a string is set");
            sheet.set_number(row, 2, amount).expect("a number is set");
        }
    }
    file.save().expect("the workbook is written")
}

/// The answer of `test.peak` for `input`: the error kind and the message of the conversion (or null), and the peak of
/// the worker.
#[cfg(target_os = "linux")]
async fn peak_of(convert: &Convert, input: Vec<u8>, from: &str, to: &str) -> (Option<String>, String, u64) {
    let op = Op::TestPeak { from: from.to_string(), to: to.to_string() };
    let report = guarded(convert.run_test_op_with(op, input)).await.expect("the worker answers");
    let report: serde_json::Value = serde_json::from_slice(&report.bytes).expect("the report is JSON");
    let peak = report["peakBytes"].as_u64().expect("the peak is a number");
    let message = report["message"].as_str().unwrap_or_default().to_string();
    (report["error"].as_str().map(str::to_string), message, peak)
}

/// The bound on the peak resident set of a worker that refuses the bomb. Measured on Linux x86_64 (Task 10a): 28 MiB
/// with the sheet budget of the worker; with omnidoc's default budget the bomb converts and the worker peaks at about
/// 1.5 GiB.
#[cfg(target_os = "linux")]
const BOMB_PEAK_BYTES: u64 = 96 << 20;

// Task 10a (owner order). A small hostile .xls whose one sheet has a used range of 25,857 x 12 places (310,284 cells,
// under omnidoc's default budget): with the cell budget of the worker, each conversion is `TooLarge` under a memory
// limit of 256 MiB, whose budget is 32,768 cells (an answer, so not a kill at the memory limit), and the worker stays
// small. Linux only: macOS does not enforce the memory limit (ruling 6).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_sheet_over_the_cell_budget_is_too_large_in_little_memory() {
    let bomb = budget_bomb();
    assert_eq!(bomb.len(), 11_264, "the fixture is the fuzz output");
    let convert = Convert::new(ConvertSettings { memory_mb: 256, ..settings() }, worker());
    let limit = format!("past the limit of {} cells", ferrobase_convert::worker::sheet_cell_budget(256));
    for to in ["text", "pdf"] {
        let (error, message, peak) = peak_of(&convert, bomb.clone(), "xls", to).await;
        assert_eq!(error.as_deref(), Some("too_large"), "to {to}: {message}");
        assert!(message.contains(&limit), "to {to}: the budget refused the bomb: {message}");
        assert!(peak < BOMB_PEAK_BYTES, "to {to}: the worker peaked at {peak} bytes");
    }
    let text = convert.text(bomb.clone(), "xls").await.map(|_| ());
    let pdf = convert.file(bomb.clone(), "xls", "pdf").await.map(|_| ());
    for result in [text, pdf] {
        assert!(matches!(result, Err(ConvertError::TooLarge)), "result: {result:?}");
    }
    // The twin: a normal workbook of a few sheets converts under the same settings.
    let text = convert.text(three_sheets(), "xlsx").await.expect("the workbook converts to text");
    assert!(text.text.contains("Costs 20"), "text: {:?}", text.text);
    let pdf = convert.file(three_sheets(), "xlsx", "pdf").await.expect("the workbook converts to pdf");
    assert!(pdf.bytes.starts_with(b"%PDF-"));
    let (error, message, peak) = peak_of(&convert, three_sheets(), "xlsx", "pdf").await;
    assert_eq!(error, None, "{message}");
    assert!(peak > 1 << 20, "the peak is a real number: {peak}");
}

/// A small CSV whose padded table has `rows` x `widest` empty cells: one row of `widest` fields, then `rows - 1` rows
/// of one field.
#[cfg(target_os = "linux")]
fn ragged_csv(rows: usize, widest: usize) -> Vec<u8> {
    let mut csv = vec![b','; widest.saturating_sub(1)];
    csv.push(b'\n');
    for _ in 1..rows {
        csv.extend_from_slice(b"a\n");
    }
    csv
}

// The budget agrees with the default memory limit: a sheet that fills the budget of `convert.memoryMb` 1,024 (131,072
// cells) converts under it (measured: about 645 MiB at its peak, 4.6 KiB a laid-out cell). A larger budget fails
// here: 1 << 20 cells take about 4.8 GB.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_sheet_at_the_cell_budget_converts_under_the_default_memory_limit() {
    let budget = ferrobase_convert::worker::sheet_cell_budget(settings().memory_mb);
    assert_eq!((settings().memory_mb, budget), (1024, 131_072), "the default memory limit and its budget");
    let widest = 64;
    let csv = ragged_csv(budget / widest, widest);
    let convert = Convert::new(settings(), worker());
    let (error, message, peak) = peak_of(&convert, csv, "csv", "text").await;
    assert_eq!(error, None, "{message}");
    assert!(peak > 256 << 20, "the sheet was laid out: the worker peaked at {peak} bytes");
    // The twin: one row more is over the budget.
    let (error, _, _) = peak_of(&convert, ragged_csv(budget / widest + 1, widest), "csv", "text").await;
    assert_eq!(error.as_deref(), Some("too_large"));
}

// K2. The two places are held by `test.gate` workers, which answer only when the test opens the gate (the choice of
// the gate over a small wall time: the third call is then `Busy` by an event, not by a race of two times).
#[tokio::test]
async fn three_calls_with_two_workers() {
    let convert = Convert::new(ConvertSettings { workers: 2, wait: Duration::from_millis(50), ..settings() }, worker());
    let mut running = convert.running_workers();
    let third = async {
        guarded(running.wait_for(|count| *count == 2)).await.expect("the count of running workers is kept");
        let busy = convert.run_test_op(Op::TestEnv).await;
        convert.open_gate();
        busy
    };
    let (first, second, busy) = tokio::join!(convert.run_test_op(Op::TestGate), convert.run_test_op(Op::TestGate), third);
    assert!(matches!(busy, Err(Cause::Busy)), "the third call: {busy:?}");
    assert_eq!(ConvertError::from(busy.unwrap_err()).code(), "server_busy");
    for gate in [first, second] {
        assert_eq!(gate.expect("the gate worker answers").bytes, b"gate");
    }
    // The twin: with the places free, a new call passes.
    assert!(convert.run_test_op(Op::TestEnv).await.is_ok());
    assert_eq!(*convert.running_workers().borrow(), 0);
}

// K3
#[tokio::test]
async fn a_hang_is_killed_at_the_wall_time() {
    let convert = Convert::new(ConvertSettings { timeout: Duration::from_secs(3), ..settings() }, worker());
    let hang = guarded(convert.run_test_op(Op::TestHang)).await;
    assert!(matches!(hang, Err(Cause::Timeout)), "result: {hang:?}");
    assert_eq!(ConvertError::from(hang.unwrap_err()).code(), "convert_failed");
    // The service read the exit status of the killed worker before the call returned: no zombie.
    assert_eq!(convert.live_children(), 0);
    // The twin: a worker that answers is not killed (with the wall time of the other tests, so that no answer has to
    // come within the short one).
    let env = service().run_test_op(Op::TestEnv).await;
    assert!(env.is_ok(), "result: {:?}", env.map(|_| ()));
}

/// The result of `call` when it ends at its first poll, `None` when it would wait. A background call never waits, so a
/// `Busy` of it is there at the first poll: the test needs no time to see that it did not wait.
fn at_once<T>(call: impl Future<Output = T>) -> Option<T> {
    use futures_util::FutureExt as _;
    call.now_or_never()
}

/// Waits until `count` workers of `convert` run.
async fn running(convert: &Convert, count: usize) {
    let mut running = convert.running_workers();
    guarded(running.wait_for(|running| *running == count)).await.expect("the count of running workers is kept");
}

// CV4: a background call never waits. With one background place held by a `test.gate` worker, a second background call
// (of another org) is `Busy` at its first poll; a foreground call still runs (the pools are apart). When the gate opens,
// `background_freed` rises and a new background call passes.
#[tokio::test]
async fn a_background_call_never_waits() {
    let convert = Convert::new(ConvertSettings { background_workers: 1, workers: 1, ..settings() }, worker());
    let (gate_a, gate_b) = (BackgroundGate::new(), BackgroundGate::new());
    let mut freed = convert.background_freed();
    let held = convert.run_test_op_background(&gate_a, Op::TestGate, HANG_GUARD);
    let checks = async {
        running(&convert, 1).await;
        let second = at_once(convert.run_test_op_background(&gate_b, Op::TestEnv, HANG_GUARD));
        assert!(matches!(second, Some(Err(Cause::Busy))), "the second background call: {second:?}");
        let text = at_once(convert.text_background(&gate_b, hello_docx(), "docx", HANG_GUARD));
        assert!(matches!(text, Some(Err(ConvertError::Busy))), "a background text call: {text:?}");
        // The pools are apart: the one foreground place is free while the background place is held.
        let foreground = guarded(convert.text(hello_docx(), "docx")).await;
        assert!(foreground.as_ref().is_ok_and(|text| text.text.contains("Hello")), "the foreground call: {foreground:?}");
        assert!(!freed.has_changed().expect("the sender is a field of the service"), "no background place was freed yet");
        convert.open_gate();
    };
    let (held, ()) = tokio::join!(held, checks);
    assert_eq!(held.expect("the gate worker answers").bytes, b"gate");
    guarded(freed.changed()).await.expect("the counter rises when the place is freed");
    // The twin: with the place free, a new background call (of the other org) passes, and gives the text.
    let text = guarded(convert.text_background(&gate_b, hello_docx(), "docx", HANG_GUARD)).await;
    assert!(text.as_ref().is_ok_and(|text| text.text.contains("Hello")), "the background call: {text:?}");
    assert_eq!(convert.live_children(), 0);
}

// CV5: one background call for each org. With two background places, a call of org A holds one; a second call of org
// A is `Busy` at its first poll, and a call of org B runs.
#[tokio::test]
async fn one_background_call_for_each_org() {
    let convert = Convert::new(ConvertSettings { background_workers: 2, ..settings() }, worker());
    let (gate_a, gate_b) = (BackgroundGate::new(), BackgroundGate::new());
    let held = convert.run_test_op_background(&gate_a, Op::TestGate, HANG_GUARD);
    let checks = async {
        running(&convert, 1).await;
        let again = at_once(convert.run_test_op_background(&gate_a, Op::TestEnv, HANG_GUARD));
        assert!(matches!(again, Some(Err(Cause::Busy))), "a second call of org A: {again:?}");
        let other = guarded(convert.run_test_op_background(&gate_b, Op::TestEnv, HANG_GUARD)).await;
        assert!(other.is_ok(), "the call of org B: {other:?}");
        convert.open_gate();
    };
    let (held, ()) = tokio::join!(held, checks);
    assert_eq!(held.expect("the gate worker answers").bytes, b"gate");
    // The twin: the gate of org A is free again.
    let again = guarded(convert.run_test_op_background(&gate_a, Op::TestEnv, HANG_GUARD)).await;
    assert!(again.is_ok(), "org A after its call: {again:?}");
}

// CV6 (ruling 23): the wall time of a background call is `min(timeout, convert.timeoutMs)`, and the service kills the
// worker at it. The service's own wall time is one hour, so only the timeout of the call can end the hang (the guard
// fails the test when it does not).
#[tokio::test]
async fn the_background_timeout_kills_the_worker() {
    let hour = Duration::from_secs(3600);
    let convert = Convert::new(ConvertSettings { timeout: hour, ..settings() }, worker());
    let gate = BackgroundGate::new();
    let hang = guarded(convert.run_test_op_background(&gate, Op::TestHang, Duration::ZERO)).await;
    assert!(matches!(hang, Err(Cause::Timeout)), "result: {hang:?}");
    assert_eq!(ConvertError::from(hang.unwrap_err()).code(), "convert_failed");
    // The service read the exit status of the killed worker before the call returned.
    assert_eq!(convert.live_children(), 0);
    // The twin: with a timeout of one hour, a worker that answers is not killed.
    convert.open_gate();
    let gated = guarded(convert.run_test_op_background(&gate, Op::TestGate, hour)).await;
    assert_eq!(gated.expect("the gate worker answers").bytes, b"gate");
    assert_eq!(convert.live_children(), 0);
}

// Fix round 1 of Task 11a: the service starts each worker in a process group of its own, so a signal to the group of
// the worker never reaches the server. The kill at the wall time still ends and reaps such a worker.
#[tokio::test]
async fn the_worker_has_its_own_process_group() {
    let convert = service();
    let report = convert.run_test_op(Op::TestPgid).await.expect("the worker answers");
    let report: serde_json::Value = serde_json::from_slice(&report.bytes).expect("the report is JSON");
    let test_group = nix::unistd::getpgrp().as_raw();
    assert!(report["pid"].is_i64(), "{report}");
    assert_eq!(report["pgid"], report["pid"], "the worker leads its own group: {report}");
    assert_ne!(report["pgid"], serde_json::json!(test_group), "the group of the test: {report}");
    let hang = guarded(convert.run_test_op_background(&BackgroundGate::new(), Op::TestHang, Duration::ZERO)).await;
    assert!(matches!(hang, Err(Cause::Timeout)), "result: {hang:?}");
    assert_eq!(convert.live_children(), 0);
}

// The private directory of the worker: mode 0700, the current directory too, and gone after the call.
#[cfg(unix)]
#[tokio::test]
async fn the_worker_gets_a_private_directory_that_is_deleted() {
    let convert = service();
    let report = convert.run_test_op(Op::TestTmpdir).await.expect("the directory is reported");
    let report: serde_json::Value = serde_json::from_slice(&report.bytes).expect("the report is JSON");
    assert_eq!(report["mode"], 0o700, "report: {report}");
    let path = report["path"].as_str().expect("the path is a string");
    let current = report["current"].as_str().expect("the current directory is a string");
    // macOS gives the current directory through `/private`, a link to the same place.
    assert!(current.ends_with(path.trim_start_matches("/private")), "report: {report}");
    assert!(std::path::Path::new(path).is_absolute(), "report: {report}");
    assert!(!std::path::Path::new(path).exists(), "the directory is still there: {path}");
    // The twin: the parent of the directory exists, so the check above can see a directory there.
    assert!(std::path::Path::new(path).parent().is_some_and(std::path::Path::exists), "report: {report}");
}

// K4
#[tokio::test]
async fn a_broken_answer_is_convert_failed() {
    let convert = service();
    let crash = guarded(convert.run_test_op(Op::TestCrash)).await;
    assert!(matches!(crash, Err(Cause::Frame(FrameError::Closed))), "result: {crash:?}");
    assert_eq!(ConvertError::from(crash.unwrap_err()).code(), "convert_failed");
    // A length that no buffer can hold, and a length over the header limit with its bytes: each header is refused
    // before it is read (the call returns, with no allocation of the length).
    for (length, body) in [(u64::MAX, 0), (1 << 20, 1 << 20)] {
        let bad = guarded(convert.run_test_op(Op::TestBadFrame { header: None, length, body })).await;
        assert!(matches!(bad, Err(Cause::Frame(FrameError::TooLong { .. }))), "length {length}: {bad:?}");
    }
    // A good header, then a data frame over the output limit: refused before it is read.
    let header = Some(r#"{"ok":true,"warnings":[],"error":null,"hasData":true}"#.to_string());
    let length = MAX_OUTPUT_BYTES + 1;
    let bad = guarded(convert.run_test_op(Op::TestBadFrame { header: header.clone(), length, body: 0 })).await;
    assert!(
        matches!(bad, Err(Cause::Frame(FrameError::TooLong { length: got, limit: MAX_OUTPUT_BYTES })) if got == length),
        "result: {bad:?}"
    );
    // The twin: a data frame at a length under the limit gets past the length check (and is then cut, so `Closed`).
    let cut = guarded(convert.run_test_op(Op::TestBadFrame { header, length: 10, body: 0 })).await;
    assert!(matches!(cut, Err(Cause::Frame(FrameError::Closed))), "result: {cut:?}");
    assert_eq!(convert.live_children(), 0);
    // The twin: a whole answer passes.
    assert!(convert.run_test_op(Op::TestEnv).await.is_ok());
}

fn raw_answer(header: &str, data: Option<&str>) -> Op {
    Op::TestAnswer { header: header.to_string(), data: data.map(str::to_string) }
}

// K4: the answer comes from a worker that has read a hostile file, so its fields must agree.
#[tokio::test]
async fn an_inconsistent_answer_is_convert_failed() {
    let convert = service();
    let error = r#"{"kind":"failed","message":"x"}"#;
    let inconsistent = [
        (format!(r#"{{"ok":true,"warnings":[],"error":{error},"hasData":true}}"#), Some("data")),
        (r#"{"ok":true,"warnings":[],"error":null,"hasData":false}"#.to_string(), None),
        (r#"{"ok":false,"warnings":[],"error":null,"hasData":false}"#.to_string(), None),
        (format!(r#"{{"ok":false,"warnings":[],"error":{error},"hasData":true}}"#), Some("data")),
    ];
    for (header, data) in &inconsistent {
        let result = guarded(convert.run_test_op(raw_answer(header, *data))).await;
        assert!(matches!(result, Err(Cause::Inconsistent)), "{header}: {result:?}");
    }
    let bad = guarded(convert.run_test_op(raw_answer(r#"{"ok":true,"warnings":[],"hasData":true,"extra":1}"#, Some("d")))).await;
    assert!(matches!(bad, Err(Cause::BadHeader)), "result: {bad:?}");
    // The twins: a consistent good answer and a consistent failed one.
    let good = guarded(convert.run_test_op(raw_answer(r#"{"ok":true,"warnings":[],"error":null,"hasData":true}"#, Some("data"))));
    assert_eq!(good.await.expect("a consistent answer passes").bytes, b"data");
    let failed = format!(r#"{{"ok":false,"warnings":[],"error":{error},"hasData":false}}"#);
    let failed = guarded(convert.run_test_op(raw_answer(&failed, None))).await;
    assert!(matches!(failed, Err(Cause::Worker(ref message)) if message == "\"x\""), "result: {failed:?}");
}

// The text of a worker can quote the hostile document, so it never reaches the caller's error.
#[tokio::test]
async fn a_worker_text_does_not_reach_the_caller() {
    const MARKER: &str = "MARKER-7f3a";
    let convert = service();
    for kind in ["unsupported_format", "too_large", "failed"] {
        let header = format!(r#"{{"ok":false,"warnings":[],"error":{{"kind":"{kind}","message":"{MARKER}\nnext"}},"hasData":false}}"#);
        let cause = guarded(convert.run_test_op(raw_answer(&header, None))).await.expect_err("the answer is a failure");
        // The log gets the escaped form of the text (no line break).
        let logged = cause.to_string();
        assert!(logged.contains(MARKER) && !logged.contains('\n'), "{kind}: {logged:?}");
        let error = ConvertError::from(cause);
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(MARKER), "{kind}: the caller sees {shown:?}");
    }
    // The twin: an unsupported format from omnidoc gets the fixed text, with its code.
    let error = convert.file(hello_docx(), "abc", "pdf").await.expect_err("the format is refused");
    assert!(matches!(&error, ConvertError::UnsupportedFormat), "error: {error:?}");
    assert_eq!(error.to_string(), ferrobase_convert::service::UNSUPPORTED_MESSAGE);
}

// K5
#[tokio::test]
async fn unsupported_format_keeps_its_code() {
    let convert = service();
    for (from, to) in [("abc", "pdf"), ("docx", "abc")] {
        let error = convert.file(hello_docx(), from, to).await.expect_err("the format is refused");
        assert!(matches!(error, ConvertError::UnsupportedFormat), "{from} to {to}: {error:?}");
        assert_eq!(error.code(), "unsupported_format");
    }
    let error = convert.text(hello_docx(), "abc").await.expect_err("the format is refused");
    assert_eq!(error.code(), "unsupported_format");
    // The twin: a supported pair passes.
    assert!(convert.file(hello_docx(), "docx", "pdf").await.is_ok());
}

// K6
#[tokio::test]
async fn the_service_spawn_has_no_env_and_three_descriptors() {
    let convert = service();
    let fds = convert.run_test_op(Op::TestFds).await.expect("the descriptors are listed");
    let listed: Vec<u64> = serde_json::from_slice(&fds.bytes).expect("the descriptors are a JSON list");
    assert_eq!(listed, [0, 1, 2]);
    let env = convert.run_test_op(Op::TestEnv).await.expect("the names are listed");
    let names: Vec<String> = serde_json::from_slice(&env.bytes).expect("the names are a JSON list");
    // The system, not the service, adds this one to each macOS process that links CoreFoundation.
    let names: Vec<&str> =
        names.iter().map(String::as_str).filter(|name| !(cfg!(target_os = "macos") && *name == "__CF_USER_TEXT_ENCODING")).collect();
    assert_eq!(names, ["TMPDIR"], "only the private directory is set");
    // The twin: the process of the test has variables, which the worker does not get.
    assert!(std::env::vars_os().count() > 0);
}

// LL3 through the service: the workers act as on a kernel with no Landlock (`--test-landlock-unsupported`). With
// `convert.requireLandlock` true (the default) each call is `convert_failed`; with false the conversion passes.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_kernel_without_landlock_fails_closed_through_the_service() {
    let args = vec![OsString::from("convert-worker"), OsString::from("--test-landlock-unsupported")];
    let command = WorkerCommand { program: env!("CARGO_BIN_EXE_ferrobase").into(), args };
    let required = Convert::new(settings(), command.clone());
    let result = required.file(hello_docx(), "docx", "pdf").await;
    assert!(matches!(result, Err(ConvertError::Failed)), "result: {result:?}");
    let cause = required.run_test_op(Op::TestEnv).await;
    assert!(matches!(cause, Err(Cause::Frame(FrameError::Closed))), "an exit with no answer: {cause:?}");
    // The twin: the same workers with `convert.requireLandlock` false convert.
    let optional = Convert::new(ConvertSettings { require_landlock: false, ..settings() }, command);
    let pdf = optional.file(hello_docx(), "docx", "pdf").await;
    assert!(pdf.as_ref().is_ok_and(|pdf| pdf.bytes.starts_with(b"%PDF-")), "the docx converts with no read limit: {:?}", pdf.err());
}

// LL2 through the service: it gives its workers the font folders, so a conversion in an installed font finds the font
// under the read limit.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_service_gives_its_workers_the_font_folders() {
    let (_, family) = fonts::installed_font();
    let html = format!(r#"<p style="font-family: '{family}'">Hello</p>"#);
    let pdf = service().file(html.clone().into_bytes(), "html", "pdf").await.expect("the html converts to pdf");
    assert!(pdf.bytes.starts_with(b"%PDF-"));
    assert!(pdf.warnings.iter().all(|warning| !warning.message.contains("no face")), "{family}: {:?}", pdf.warnings);
    // The twin: a family that is not installed is substituted, and the degradation says so.
    let missing = service().file(b"<p style=\"font-family: 'No Such Family'\">Hello</p>".to_vec(), "html", "pdf").await;
    let missing = missing.expect("the html converts to pdf");
    assert!(missing.warnings.iter().any(|warning| warning.message.contains("no face")), "{:?}", missing.warnings);
}

// K7
#[tokio::test]
async fn too_large_input_is_refused_early() {
    // One place, held by a gate worker: a call that took a place first would be `Busy`, not `TooLarge`.
    let convert = Convert::new(ConvertSettings { workers: 1, wait: Duration::from_millis(50), ..settings() }, worker());
    let mut running = convert.running_workers();
    let refusals = async {
        guarded(running.wait_for(|count| *count == 1)).await.expect("the count of running workers is kept");
        let too_large = usize::try_from(MAX_INPUT_BYTES + 1).expect("the limit fits in usize");
        let file = convert.file(vec![0; too_large], "docx", "pdf").await;
        let text = convert.text(vec![0; too_large], "docx").await;
        // The source fills the limit alone, so the model and the source together are over it.
        let at_limit = usize::try_from(MAX_INPUT_BYTES).expect("the limit fits in usize");
        let model = serde_json::json!({ "a": 1 });
        let write = convert.write(&model, ModelFormat::Xlsx, Some(vec![0; at_limit])).await;
        let busy = convert.file(hello_docx(), "docx", "pdf").await;
        convert.open_gate();
        (file, text, write, busy)
    };
    let (gate, (file, text, write, busy)) = tokio::join!(convert.run_test_op(Op::TestGate), refusals);
    assert!(gate.is_ok(), "gate: {gate:?}");
    let (file, text, write) = (file.map(|_| ()), text.map(|_| ()), write.map(|_| ()));
    for result in [&file, &text, &write] {
        assert!(matches!(result, Err(ConvertError::InputTooLarge)), "result: {result:?}");
    }
    assert_eq!(file.unwrap_err().code(), "convert_failed");
    assert!(matches!(busy, Err(ConvertError::Busy)), "a normal input waits for the place: {busy:?}");
    // The twin: an input at the size of a document passes.
    assert!(convert.file(hello_docx(), "docx", "pdf").await.is_ok());
}

/// A workbook of fixed values, made by the editor of omnidoc: strings, numbers, a formula, a date, a merge and a column
/// width.
fn fixed_workbook() -> Vec<u8> {
    use omnidoc_xlsx::{DateTime, File, Range, Value};
    let mut file = File::new();
    let mut sheet = file.sheet("Sheet1").expect("the blank workbook has Sheet1");
    sheet.set_string(1, 1, "Item").expect("a string is set");
    sheet.set_string(1, 2, "Amount").expect("a string is set");
    sheet.set_string(2, 1, "Paper").expect("a string is set");
    sheet.set_number(2, 2, 2.5).expect("a number is set");
    sheet.set_string(3, 1, "Ink").expect("a string is set");
    sheet.set_number(3, 2, -1.25).expect("a number is set");
    sheet.set_formula(4, 2, "SUM(B2:B3)", &Value::Number(1.25)).expect("a formula is set");
    sheet.set_date(5, 1, DateTime::new(2024, 1, 2, 0, 0, 0, 0).expect("the date is valid")).expect("a date is set");
    sheet.set_merges(&[Range { start_row: 6, start_col: 1, end_row: 6, end_col: 2 }]);
    sheet.set_col_width(1, 20.0).expect("a width is set");
    drop(sheet);
    file.save().expect("the workbook is written")
}

/// The nesting depth of a JSON value: a scalar is 0, and each array or object adds 1.
fn depth(value: &serde_json::Value) -> usize {
    let inner = match value {
        serde_json::Value::Array(items) => items.iter().map(depth).max(),
        serde_json::Value::Object(map) => map.values().map(depth).max(),
        _ => return 0,
    };
    1 + inner.unwrap_or(0)
}

/// The most levels that `convert.write` of `ferrobase:server` takes (`MAX_MODEL_DEPTH` of `web/convert.js`).
const MAX_JS_MODEL_DEPTH: usize = 512;

// X1
#[tokio::test]
async fn xlsx_read_write_round_trips() {
    let convert = service();
    let first = convert.read(fixed_workbook(), ModelFormat::Xlsx).await;
    assert!(first.is_ok(), "the first read: {:?}", first.as_ref().map(|_| ()));
    let first = first.expect("checked above").model().expect("the model parses");
    let cells = &first["sheets"][0]["cells"];
    assert_eq!(cells[1][1]["value"], serde_json::json!({ "type": "number", "value": 2.5 }), "model: {first}");
    assert_eq!(cells[3][1]["formula"], "SUM(B2:B3)", "model: {first}");
    assert_eq!(cells[4][0]["value"]["type"], "date", "model: {first}");
    assert_eq!(first["sheets"][0]["merges"].as_array().map(Vec::len), Some(1), "model: {first}");
    // A real model fits in the nesting limit of the JavaScript half, with room.
    let levels = depth(&first);
    assert!(levels > 3 && levels < MAX_JS_MODEL_DEPTH / 4, "the model is nested {levels} levels");
    let written = convert.write(&first, ModelFormat::Xlsx, None).await.expect("the model is written into a new workbook");
    let second =
        convert.read(written.bytes, ModelFormat::Xlsx).await.expect("the written workbook is read").model().expect("the model parses");
    assert_eq!(second, first);
}

/// The entries of the archive `bytes`, by name, each with its uncompressed bytes.
fn entries(bytes: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    let archive = omnidoc_zip::Archive::new(bytes).expect("the archive opens");
    let entries: std::collections::BTreeMap<_, _> = archive
        .files
        .iter()
        .map(|file| (String::from_utf8_lossy(&file.name).into_owned(), archive.read(file, 1 << 24).expect("the entry is read")))
        .collect();
    assert!(!entries.is_empty(), "the archive has entries");
    entries
}

/// The entries of the archive `bytes`, by name, each with its stored (packed) bytes.
fn raw_entries(bytes: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    let archive = omnidoc_zip::Archive::new(bytes).expect("the archive opens");
    let entries: std::collections::BTreeMap<_, _> = archive
        .files
        .iter()
        .map(|file| (String::from_utf8_lossy(&file.name).into_owned(), archive.raw(file).expect("the entry is raw").to_vec()))
        .collect();
    assert!(!entries.is_empty(), "the archive has entries");
    entries
}

/// The fixture `WithConditionalFormatting.xlsx` (three sheets, a theme, shared strings and a calcChain) with a chart on
/// its second sheet. The editor of omnidoc has no call that adds a chart, so the zip writer of omnidoc copies each
/// entry with its stored bytes and adds the drawing and the chart parts, from fixed text.
fn source_with_chart() -> Vec<u8> {
    const CHART_TYPE: &str = "application/vnd.openxmlformats-officedocument.drawingml.chart+xml";
    const DRAWING_TYPE: &str = "application/vnd.openxmlformats-officedocument.drawing+xml";
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/convert/WithConditionalFormatting.xlsx");
    let fixture = std::fs::read(fixture).expect("the fixture is read");
    let archive = omnidoc_zip::Archive::new(&fixture).expect("the fixture opens");
    let overrides = format!(
        r#"<Override PartName="/xl/drawings/drawing1.xml" ContentType="{DRAWING_TYPE}"/><Override PartName="/xl/charts/chart1.xml" ContentType="{CHART_TYPE}"/></Types>"#
    );
    let sheet_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{RELS}"><Relationship Id="rId1" Type="{REL}/drawing" Target="../drawings/drawing1.xml"/></Relationships>"#
    );
    let drawing = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:r="{REL}"><xdr:twoCellAnchor><xdr:from><xdr:col>0</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>0</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from><xdr:to><xdr:col>6</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>14</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:to><xdr:graphicFrame macro=""><xdr:nvGraphicFramePr><xdr:cNvPr id="2" name="Chart 1"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr><xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rId1"/></a:graphicData></a:graphic></xdr:graphicFrame><xdr:clientData/></xdr:twoCellAnchor></xdr:wsDr>"#
    );
    let drawing_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{RELS}"><Relationship Id="rId1" Type="{REL}/chart" Target="../charts/chart1.xml"/></Relationships>"#
    );
    let chart = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><c:chart><c:plotArea><c:layout/><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:ser><c:idx val="0"/><c:order val="0"/><c:val><c:numRef><c:f>Sheet1!$A$1:$A$7</c:f></c:numRef></c:val></c:ser><c:axId val="1"/><c:axId val="2"/></c:barChart><c:catAx><c:axId val="1"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:axPos val="b"/><c:crossAx val="2"/></c:catAx><c:valAx><c:axId val="2"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:axPos val="l"/><c:crossAx val="1"/></c:valAx></c:plotArea></c:chart></c:chartSpace>"#;
    let (time, date) = omnidoc_zip::dos_time(2026, 12, 19, 0, 0, 0);
    let mut writer = omnidoc_zip::Writer::new();
    for file in &archive.files {
        let name = String::from_utf8_lossy(&file.name).into_owned();
        let text = || String::from_utf8(archive.read(file, 1 << 24).expect("the entry is read")).expect("the entry is UTF-8");
        let changed = match name.as_str() {
            "[Content_Types].xml" => Some(text().replace("</Types>", &overrides)),
            "xl/worksheets/sheet2.xml" => Some(text().replace("</worksheet>", r#"<drawing r:id="rId1"/></worksheet>"#)),
            _ => None,
        };
        match changed {
            Some(changed) => writer.add_deflated(&file.name, changed.as_bytes(), time, date).expect("the entry is added"),
            None => writer.copy(file, archive.raw(file).expect("the entry is raw")).expect("the entry is copied"),
        }
    }
    for (name, data) in [
        ("xl/worksheets/_rels/sheet2.xml.rels", sheet_rels.as_str()),
        ("xl/drawings/drawing1.xml", drawing.as_str()),
        ("xl/drawings/_rels/drawing1.xml.rels", drawing_rels.as_str()),
        ("xl/charts/chart1.xml", chart),
    ] {
        writer.add_deflated(name.as_bytes(), data.as_bytes(), time, date).expect("the entry is added");
    }
    writer.finish().expect("the archive is written")
}

// X2
#[tokio::test]
async fn the_patch_keeps_untouched_parts_byte_for_byte() {
    let source = source_with_chart();
    let before = entries(&source);
    let raw_before = raw_entries(&source);
    for part in ["xl/theme/theme1.xml", "xl/charts/chart1.xml", "xl/worksheets/sheet2.xml", "xl/calcChain.xml"] {
        assert!(before.contains_key(part), "the source has {part}");
    }
    let convert = service();
    let read = convert.read(source.clone(), ModelFormat::Xlsx).await;
    assert!(read.is_ok(), "the read: {:?}", read.as_ref().map(|_| ()));
    let mut model = read.expect("checked above").model().expect("the model parses");
    assert_eq!(model["sheets"].as_array().map(Vec::len), Some(3), "model: {model}");
    let levels = depth(&model);
    assert!(levels < MAX_JS_MODEL_DEPTH / 4, "the model is nested {levels} levels");
    let a1 = &mut model["sheets"][0]["cells"][0][0];
    assert_eq!(a1["value"], serde_json::json!({ "type": "number", "value": 2.0 }), "A1 of the source");
    a1["value"] = serde_json::json!({ "type": "number", "value": 7.0 });
    a1["text"] = serde_json::json!("7");
    let written = convert.write(&model, ModelFormat::Xlsx, Some(source)).await.expect("the model is written into the source");
    let after = entries(&written.bytes);
    // The parts that `apply_workbook` changes (omnidoc O3): the sheet of the cell; the first change of a value drops
    // `xl/calcChain.xml` and its references in the content types and the workbook relationships. The shared strings
    // stay, because the editor writes a string inline.
    let changed = ["xl/worksheets/sheet1.xml", "[Content_Types].xml", "xl/_rels/workbook.xml.rels"];
    assert!(!after.contains_key("xl/calcChain.xml"), "the calcChain is dropped");
    for part in &changed[1..] {
        let text = String::from_utf8_lossy(&after[*part]);
        assert!(!text.contains("calcChain"), "{part} still names the calcChain: {text}");
    }
    let kept: Vec<&String> = before.keys().filter(|name| !changed.contains(&name.as_str()) && *name != "xl/calcChain.xml").collect();
    assert!(kept.len() >= 12, "the kept parts: {kept:?}");
    let raw_after = raw_entries(&written.bytes);
    for name in kept {
        assert!(after.get(name) == Some(&before[name]), "{name} is not kept byte for byte");
        // The stored bytes too: an untouched part is copied, not packed again.
        assert!(raw_after.get(name) == Some(&raw_before[name]), "the stored bytes of {name} are not kept");
    }
    let names = |entries: &std::collections::BTreeMap<String, Vec<u8>>| entries.keys().cloned().collect::<Vec<_>>();
    let mut want = names(&before);
    want.retain(|name| name != "xl/calcChain.xml");
    assert_eq!(names(&after), want);
    let reread =
        convert.read(written.bytes, ModelFormat::Xlsx).await.expect("the patched workbook is read").model().expect("the model parses");
    assert_eq!(reread["sheets"][0]["cells"][0][0]["value"], serde_json::json!({ "type": "number", "value": 7.0 }));
    assert_eq!(reread["sheets"][1], model["sheets"][1], "the second sheet does not change");
}

// X3
#[tokio::test]
async fn a_bad_model_is_convert_failed() {
    const MARKER: &str = "MARKER-x3";
    let convert = service();
    let bad = [serde_json::json!({ "sheets": MARKER }), serde_json::json!([MARKER]), serde_json::json!({ "sheets": [], MARKER: 1 })];
    for model in &bad {
        let error = convert.write(model, ModelFormat::Xlsx, None).await.map(|_| ()).expect_err("the model is refused");
        assert!(matches!(error, ConvertError::Failed), "{model}: {error:?}");
        assert_eq!(error.code(), "convert_failed");
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(MARKER), "the caller sees {shown:?}");
    }
    // The twin: the model of a real workbook is written.
    let model = convert.read(fixed_workbook(), ModelFormat::Xlsx).await.expect("the workbook is read").model().expect("the model parses");
    assert!(convert.write(&model, ModelFormat::Xlsx, None).await.is_ok());
}

/// A document of fixed values: two paragraphs, a run with a style, a table of two rows and two cells.
fn fixed_docx_model() -> omnidoc_docx::Document {
    use omnidoc_docx::{Block, Color, Document, ParaChild, Paragraph, Run, RunContent, RunProps, Table, TableCell, TableRow, Twips};
    let run = |text: &str, props: RunProps| ParaChild::Run(Run { props, content: RunContent::Text(text.to_string()), kept: None });
    let paragraph = |children: Vec<ParaChild>| Block::Paragraph(Paragraph { props: Default::default(), content: children, kept: None });
    let styled = RunProps {
        bold: Some(true),
        italic: Some(true),
        size_half_pts: Some(28),
        color: Some(Color { r: 0x11, g: 0x22, b: 0x33 }),
        ..RunProps::default()
    };
    let cell = |text: &str| TableCell { blocks: vec![paragraph(vec![run(text, RunProps::default())])], ..TableCell::default() };
    let row = |left: &str, right: &str| TableRow { cells: vec![cell(left), cell(right)], ..TableRow::default() };
    let table = Table { grid: vec![Twips(2400), Twips(2400)], rows: vec![row("Item", "Amount"), row("Paper", "2.5")], ..Table::default() };
    Document {
        body: vec![
            paragraph(vec![run("Plain ", RunProps::default()), run("styled", styled)]),
            Block::Table(table),
            paragraph(vec![run("After the table", RunProps::default())]),
        ],
        ..Document::default()
    }
}

/// A document of `levels` nested tables: each cell holds the next table and an empty paragraph.
fn nested_tables(levels: usize) -> Vec<u8> {
    use omnidoc_docx::{Block, Document, ParaChild, Paragraph, Run, RunContent, Table, TableCell, TableRow, Twips};
    let run = Run { props: Default::default(), content: RunContent::Text("inner".to_string()), kept: None };
    let mut block = Block::Paragraph(Paragraph { props: Default::default(), content: vec![ParaChild::Run(run)], kept: None });
    for _ in 0..levels {
        let cell = TableCell { blocks: vec![block, Block::Paragraph(Paragraph::default())], ..TableCell::default() };
        let row = TableRow { cells: vec![cell], ..TableRow::default() };
        block = Block::Table(Table { grid: vec![Twips(1000)], rows: vec![row], ..Table::default() });
    }
    Document { body: vec![block], ..Document::default() }.to_bytes().expect("the document is written")
}

// D1
#[tokio::test]
async fn docx_read_write_round_trips() {
    let convert = service();
    let source = fixed_docx_model().to_bytes().expect("the document is written");
    let first = convert.read(source, ModelFormat::Docx).await;
    assert!(first.is_ok(), "the first read: {:?}", first.as_ref().map(|_| ()));
    let first = first.expect("checked above").model().expect("the model parses");
    let text = first.to_string();
    for part in ["styled", "Paper", "After the table"] {
        assert!(text.contains(part), "the model has {part}: {first}");
    }
    assert_eq!(first["body"][1]["type"], "table", "model: {first}");
    let written = convert.write(&first, ModelFormat::Docx, None).await;
    assert!(written.is_ok(), "the write: {:?}", written.as_ref().map(|_| ()));
    let written = written.expect("checked above");
    let second =
        convert.read(written.bytes, ModelFormat::Docx).await.expect("the written document is read").model().expect("the model parses");
    assert_eq!(second, first);
}

const OMNIDOC_NESTING: usize = 64;

// D1-deep: omnidoc reads 64 nested tables, and the model of that document (457 levels) goes through `read`, `write`
// (with no source and into the source) and `read` again.
#[tokio::test]
async fn a_docx_at_the_nesting_limit_of_omnidoc_round_trips() {
    let convert = service();
    let source = nested_tables(OMNIDOC_NESTING);
    let first = convert.read(source.clone(), ModelFormat::Docx).await;
    assert!(first.is_ok(), "the first read: {:?}", first.as_ref().map(|_| ()));
    let first = first.expect("checked above").model().expect("the model parses");
    let levels = depth(&first);
    assert_eq!(levels, 9 + 7 * OMNIDOC_NESTING, "the model is nested {levels} levels");
    assert!(levels > 128 && levels <= MAX_MODEL_DEPTH, "the model is nested {levels} levels");
    for source in [None, Some(source)] {
        let patch = source.is_some();
        let written = convert.write(&first, ModelFormat::Docx, source).await;
        assert!(written.is_ok(), "the write (source: {patch}): {:?}", written.as_ref().map(|_| ()));
        let written = written.expect("checked above");
        let second =
            convert.read(written.bytes, ModelFormat::Docx).await.expect("the written document is read").model().expect("the model parses");
        assert_eq!(second, first, "source: {patch}");
    }
    // The twin: one level more is over the limit of omnidoc, and the read fails.
    let over = convert.read(nested_tables(OMNIDOC_NESTING + 1), ModelFormat::Docx).await.map(|_| ());
    assert!(matches!(over, Err(ConvertError::Failed)), "result: {over:?}");
}

const W_MAIN: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const OFFICE_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// A docx made from fixed XML text: a header, a custom XML part with its properties, and an element that the model does
/// not know (`w14:marker`) in the body, between two paragraphs.
fn source_docx() -> Vec<u8> {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/><Override PartName="/customXml/itemProps1.xml" ContentType="application/vnd.openxmlformats-officedocument.customXmlProperties+xml"/></Types>"#.to_string();
    let rels = |body: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{body}</Relationships>"#
        )
    };
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="{W_MAIN}" xmlns:r="{OFFICE_REL}" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body><w:p><w:r><w:t>First</w:t></w:r></w:p><w14:marker w14:val="kept"><w14:inner/></w14:marker><w:p><w:r><w:t>Second</w:t></w:r></w:p><w:sectPr><w:headerReference w:type="default" r:id="rId1"/><w:pgSz w:w="12240" w:h="15840"/></w:sectPr></w:body></w:document>"#
    );
    let parts = [
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", rels(&format!(r#"<Relationship Id="rId1" Type="{OFFICE_REL}/officeDocument" Target="word/document.xml"/>"#))),
        ("word/document.xml", document),
        (
            "word/_rels/document.xml.rels",
            rels(&format!(
                r#"<Relationship Id="rId1" Type="{OFFICE_REL}/header" Target="header1.xml"/><Relationship Id="rId2" Type="{OFFICE_REL}/customXml" Target="../customXml/item1.xml"/>"#
            )),
        ),
        (
            "word/header1.xml",
            format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="{W_MAIN}"><w:p><w:r><w:t>Head</w:t></w:r></w:p></w:hdr>"#),
        ),
        ("customXml/item1.xml", r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><data xmlns="urn:fixed"><v>1</v></data>"#.to_string()),
        (
            "customXml/itemProps1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><ds:datastoreItem xmlns:ds="http://schemas.openxmlformats.org/officeDocument/2006/customXml" ds:itemID="{1}"/>"#.to_string(),
        ),
        ("customXml/_rels/item1.xml.rels", rels(&format!(r#"<Relationship Id="rId1" Type="{OFFICE_REL}/customXmlProps" Target="itemProps1.xml"/>"#))),
    ];
    let (time, date) = omnidoc_zip::dos_time(2026, 12, 19, 0, 0, 0);
    let mut writer = omnidoc_zip::Writer::new();
    for (name, data) in &parts {
        writer.add_deflated(name.as_bytes(), data.as_bytes(), time, date).expect("the entry is added");
    }
    writer.finish().expect("the archive is written")
}

/// Replace each string `from` in `value` with `to`; the count of the replaced strings.
fn replace_text(value: &mut serde_json::Value, from: &str, to: &str) -> usize {
    match value {
        serde_json::Value::String(text) if text == from => {
            *text = to.to_string();
            1
        }
        serde_json::Value::Array(items) => items.iter_mut().map(|item| replace_text(item, from, to)).sum(),
        serde_json::Value::Object(map) => map.values_mut().map(|item| replace_text(item, from, to)).sum(),
        _ => 0,
    }
}

// D2
#[tokio::test]
async fn the_docx_patch_keeps_untouched_parts_and_unknown_xml() {
    let source = source_docx();
    let before = entries(&source);
    let raw_before = raw_entries(&source);
    let kept = ["word/header1.xml", "customXml/item1.xml", "customXml/itemProps1.xml", "customXml/_rels/item1.xml.rels"];
    let convert = service();
    let read = convert.read(source.clone(), ModelFormat::Docx).await;
    assert!(read.is_ok(), "the read: {:?}", read.as_ref().map(|_| ()));
    let mut model = read.expect("checked above").model().expect("the model parses");
    assert_eq!(replace_text(&mut model, "First", "Changed"), 1, "model: {model}");
    let written = convert.write(&model, ModelFormat::Docx, Some(source)).await;
    assert!(written.is_ok(), "the write: {:?}", written.as_ref().map(|_| ()));
    let written = written.expect("checked above").bytes;
    let after = entries(&written);
    let raw_after = raw_entries(&written);
    for name in kept {
        assert!(after.get(name) == Some(&before[name]), "{name} is not kept byte for byte");
        assert!(raw_after.get(name) == Some(&raw_before[name]), "the stored bytes of {name} are not kept");
    }
    let document = String::from_utf8_lossy(&after["word/document.xml"]).into_owned();
    assert!(document.contains("w14:marker") && document.contains("w14:inner"), "the unknown element is lost: {document}");
    assert!(document.contains("Changed") && !document.contains("First"), "the change is not written: {document}");
    assert_eq!(after.keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>());
    let reread = convert.read(written, ModelFormat::Docx).await.expect("the patched document is read").model().expect("the model parses");
    assert_eq!(reread, model);
}

// D3
#[tokio::test]
async fn a_bad_docx_model_is_convert_failed() {
    const MARKER: &str = "MARKER-d3";
    let convert = service();
    let mut too_deep = serde_json::json!(MARKER);
    for _ in 0..=MAX_MODEL_DEPTH {
        too_deep = serde_json::Value::Array(vec![too_deep]);
    }
    let bad = [serde_json::json!({ "body": MARKER }), serde_json::json!([MARKER]), serde_json::json!({ "body": [], MARKER: 1 }), too_deep];
    for model in &bad {
        let error = convert.write(model, ModelFormat::Docx, None).await.map(|_| ()).expect_err("the model is refused");
        assert!(matches!(error, ConvertError::Failed), "{error:?}");
        assert_eq!(error.code(), "convert_failed");
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(MARKER), "the caller sees {shown:?}");
    }
    // The twin: the model of a real document is written, with no source and into a source.
    let model = convert.read(source_docx(), ModelFormat::Docx).await.expect("the document is read").model().expect("the model parses");
    assert!(convert.write(&model, ModelFormat::Docx, None).await.is_ok());
    assert!(convert.write(&model, ModelFormat::Docx, Some(source_docx())).await.is_ok());
}

/// The status and the body of `POST <path>` of the package `notes` of `server`, with the body `body`.
fn post(server: &common::Server, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let url = format!("{}/api/notes{path}", server.url);
    let response = match ureq::post(&url).send_bytes(body) {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{url}: {error}"),
    };
    let status = response.status();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes).expect("the body is read");
    (status, bytes)
}

// J7
#[test]
fn a_route_converts_a_docx_to_pdf() {
    let app = server_code::fixture_copy("convert");
    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app(app.path(), data.path());
    let (status, body) = post(&server, "/pdf", &hello_docx());
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert!(body.starts_with(b"%PDF-"), "the answer is a PDF: {:?}", body.get(..16));
    // The twin: a body that is not a docx is no PDF, and the route sees the code of the service.
    let (status, body) = post(&server, "/pdf", b"not a document");
    assert_eq!(status, 500);
    let failure: serde_json::Value = serde_json::from_slice(&body).expect("the failure is JSON");
    assert_eq!(failure["code"], "convert_failed", "{failure}");
}

// J8, X4 and D4: the models of xlsx and docx go through `ferrobase:server`: `read`, `write` into the source, and `read`
// again gives the same model. The docx has 64 nested tables, so its model (457 levels) is over the general depth limit
// of the runtime (64) and under the limit of a convert model (512).
#[test]
fn a_route_reads_and_writes_the_models() {
    let app = server_code::fixture_copy("convert");
    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app(app.path(), data.path());
    let worked = serde_json::json!({ "code": "worked" });
    for (path, file) in
        [("/model-xlsx", source_with_chart()), ("/model-docx", nested_tables(OMNIDOC_NESTING)), ("/model-docx", source_docx())]
    {
        let (status, body) = post(&server, path, &file);
        assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&body));
        let answer: serde_json::Value = serde_json::from_slice(&body).expect("the answer is JSON");
        assert_eq!(answer, serde_json::json!({ "read": worked, "write": worked, "same": true }), "{path}");
    }
    // The twin: a format that has no model keeps its code.
    let (status, body) = post(&server, "/model-pdf", &hello_docx());
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let answer: serde_json::Value = serde_json::from_slice(&body).expect("the answer is JSON");
    let unsupported = serde_json::json!({ "code": "unsupported_format", "message": UNSUPPORTED_MESSAGE });
    assert_eq!(answer["read"], unsupported, "{answer}");
}
