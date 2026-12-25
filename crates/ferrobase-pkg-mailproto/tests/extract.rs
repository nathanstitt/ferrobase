//! The extraction job (plan mail-2, Task 12; spec 10.6, 23.4; rulings 6, 20, 21, 24, 25; security T12).
//!
//! Each test starts a `MailHarness` with the user `bob` (the owner of his personal mailbox) and stores fixture messages
//! in his mailbox with `store_copy`. A `FakeExtractor` stands in for the convert worker: no test starts a worker or
//! parses an attachment in this process.
//!
//! Test rules: no sleep, no poll, no random input. A test waits on a watch (the counts of the job, the call log of the
//! fake). The one time bound is `HANG_GUARD`, on a failure path only. Each "refused" case has a twin that passes.
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{Expr, Row, Value, test_id};
use ferrobase_packages::package_data::PackageFiles;
use ferrobase_packages::rust_package::RustPackage;
use ferrobase_pkg_mailproto::extract::adapter::{ExtractFailure, ExtractOutcome};
use ferrobase_pkg_mailproto::extract::fake::FakeExtractor;
use ferrobase_pkg_mailproto::extract::job::{
    ExtractCounts, JobStep, Progress, extract_message, extract_message_with, extract_message_with_hook, start_extract_task,
};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::instance::EXTRACT_QUEUE;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_pkg_mailproto::{Mail, MailInstance, MailSettings};
use tokio::sync::watch;

const HANG_GUARD: Duration = Duration::from_secs(60);

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const MESSAGES: &str = "mailproto/messages";

/// The most bytes of a raw blob in these tests.
const LIMIT: u64 = 26_214_400;

const T0: i64 = 1_800_000_000_000;

const PDF_TYPE: &str = "application/pdf";
const DOCX_TYPE: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

/// The PDF of `attachments.eml` (part 2), decoded.
const PDF: &[u8] = b"%PDF-1.4\n%fake pdf for a test\n%%EOF\n";
/// The PDF of `attachments.eml` as base64, as the message has it.
const PDF_BASE64: &str = "JVBERi0xLjQKJWZha2UgcGRmIGZvciBhIHRlc3QKJSVFT0YK";
/// The DOCX of `attachments.eml` (part 3), decoded.
const DOCX: &[u8] = b"PK\x03\x04fake docx for a test";

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn pdf_text(text: &str) -> ExtractOutcome {
    ExtractOutcome::Text(text.to_string())
}

struct Fx {
    h: MailHarness,
    settings: MailSettings,
    files: PackageFiles,
    ids: ClockIds,
    bob: String,
    bob_box: String,
}

async fn fixture(settings: &[(&str, &str)]) -> Fx {
    fixture_of(MailHarness::start(settings).await)
}

fn fixture_of(h: MailHarness) -> Fx {
    h.clock().set(T0);
    let bob = h.make_user("bob", "member");
    let fx = Fx {
        settings: MailSettings::from_context(h.cx()).expect("the settings"),
        files: h.cx().files().expect("the files service"),
        ids: ClockIds::new(h.cx().clock()),
        bob_box: test_id("box-bob"),
        bob,
        h,
    };
    let system = fx.h.system();
    let mailbox = row(&[("id", text(&fx.bob_box)), ("kind", text("personal")), ("name", text("bob")), ("owner", text(&fx.bob))]);
    system.insert(MAILBOXES, mailbox).expect("the mailbox");
    let member =
        row(&[("id", text(&test_id("own-bob"))), ("mailbox", text(&fx.bob_box)), ("user", text(&fx.bob)), ("role", text("owner"))]);
    system.insert(MEMBERS, member).expect("the member row");
    fx
}

impl Fx {
    fn limits(&self) -> ParseLimits {
        ParseLimits {
            max_parts: usize::try_from(self.settings.max_indexed_parts).expect("a small count"),
            max_text_bytes: usize::try_from(self.settings.max_indexed_text_bytes).expect("a small count"),
            max_message_bytes: self.settings.max_message_bytes,
        }
    }

    fn instance(&self) -> Arc<MailInstance> {
        MailInstance::of_context(self.h.cx()).expect("an instance")
    }

    /// Stores the fixture `name` in bob's mailbox as the message with the id `id`; gives the message id. With
    /// `keep_message_id` false the copy has no `Message-ID`, so many copies of one fixture are not duplicates.
    async fn store_as(&self, name: &str, id: String, keep_message_id: bool) -> String {
        let raw = fixture_bytes(name);
        let blob = put_raw(&self.files, None, RawSource::Bytes(Bytes::copy_from_slice(&raw)), LIMIT).await.expect("the blob");
        let system = self.h.system();
        let store = Store { data: &system, files: &self.files, settings: &self.settings, ids: &self.ids };
        let target = CopyTarget {
            mailbox: self.bob_box.clone(),
            delivered_to: None,
            state: StateTarget { folder: SpecialFolder::Inbox, seen: false, flagged: false },
        };
        let meta = CopyMeta {
            id,
            direction: Direction::In,
            verdict: Verdict::Accept,
            score: 0.5,
            reasons: Vec::new(),
            auth: None,
            envelope_from: Some("ann@example.test".into()),
            sent_by: None,
            received_at: T0,
            quota: QuotaMode::Grace,
        };
        let mut parsed = parse_message(&raw, &self.limits());
        if !keep_message_id {
            parsed.message_id = None;
        }
        match store_copy(store, &blob, &parsed, &target, &meta, &[]).expect("the copy") {
            CopyOutcome::Stored { message, .. } => message,
            other => panic!("a stored copy: {other:?}"),
        }
    }

    async fn store(&self, name: &str, key: &str) -> String {
        self.store_as(name, test_id(key), true).await
    }

    /// The `attachment_text` of the message `id`: `None` for NULL.
    fn attachment_text(&self, id: &str) -> Option<String> {
        let message = self.h.system().get(MESSAGES, id).expect("the read").expect("the message is there");
        match message.get("attachment_text") {
            Some(Value::Text(value)) => Some(value.clone()),
            Some(Value::Null) | None => None,
            other => panic!("attachment_text is not a text: {other:?}"),
        }
    }

    /// The ids of the messages with a NULL `attachment_text`, and the number of all messages.
    fn pending(&self) -> (Vec<String>, usize) {
        let system = self.h.system();
        let all = system.find(MESSAGES, None, &[], None).expect("the read");
        let null = Expr::IsNull(Box::new(Expr::Field("attachment_text".to_string())));
        let pending = system.find(MESSAGES, Some(&null), &[], None).expect("the read");
        let ids = pending.iter().filter_map(|row| match row.get("id") {
            Some(Value::Text(id)) => Some(id.clone()),
            _ => None,
        });
        (ids.collect(), all.len())
    }
}

/// Waits until the counts of the job pass `done`.
async fn wait_counts(counts: &mut watch::Receiver<ExtractCounts>, what: &str, done: impl FnMut(&ExtractCounts) -> bool) {
    tokio::time::timeout(HANG_GUARD, counts.wait_for(done))
        .await
        .unwrap_or_else(|_| panic!("the job did not reach: {what}"))
        .expect("open");
}

/// Waits until the fake has `count` calls.
async fn wait_calls(fake: &FakeExtractor, count: usize) {
    let mut calls = fake.watch_calls();
    tokio::time::timeout(HANG_GUARD, calls.wait_for(|calls| calls.len() >= count)).await.expect("the fake was called").expect("open");
}

/// E0 (security T11b, T12): a start with no convert service is a `PackageError` at start, never a start that skips the
/// extraction. The twin: the same start with a convert service passes.
#[tokio::test]
async fn a_start_with_no_convert_service_fails() {
    let h = MailHarness::start(&[]).await;
    let mail = Mail::default();
    let started = mail.start(Arc::clone(h.cx())).await;
    assert_eq!(started.as_ref().err().map(|error| error.code), Some("mail_no_convert"));

    let with = MailHarness::with_convert(&[]).await;
    let mail = Mail::default();
    let handle = mail.start(Arc::clone(with.cx())).await.expect("a start with a convert service passes");
    handle.stop().await;
}

/// E1: the texts of the other parts are joined with a blank line, in part order; the EXE has no format, so the fake gets
/// no call for it. Each call gets the decoded bytes of its part.
#[tokio::test]
async fn attachment_text_is_joined() {
    let fx = fixture(&[]).await;
    let id = fx.store("attachments.eml", "msg-e1").await;
    assert_eq!(fx.attachment_text(&id), None, "a new message waits for the job");
    let fake = FakeExtractor::new();
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    fake.answer(DOCX_TYPE, pdf_text("docx-text"));
    let step = extract_message(&fx.instance(), &fake, &id).await.expect("the job");
    assert_eq!(step, JobStep::Done);
    assert_eq!(fx.attachment_text(&id).as_deref(), Some("pdf-text\n\ndocx-text"));
    assert_eq!(fake.calls(), vec![(PDF_TYPE.to_string(), PDF.to_vec()), (DOCX_TYPE.to_string(), DOCX.to_vec())]);
}

/// E2 (security T12): a message with no other part gets `''`, not NULL. A part whose extraction fails gives `''` for
/// that part, one `debug` line `mail_extract_failed` with the kind `timeout` and the type (no file name), and the
/// message stays.
#[tokio::test]
async fn no_text_is_empty_not_null() {
    let fx = fixture(&[]).await;
    let plain = fx.store("plain.eml", "msg-e2a").await;
    let fake = FakeExtractor::new();
    extract_message(&fx.instance(), &fake, &plain).await.expect("the job");
    assert_eq!(fx.attachment_text(&plain).as_deref(), Some(""));
    assert!(fake.calls().is_empty());

    let id = fx.store("attachments.eml", "msg-e2b").await;
    fake.answer(PDF_TYPE, ExtractOutcome::Failed(ExtractFailure::Timeout));
    let inst = fx.instance();
    let (log, step) = ferrobase_testlog::capture_async(extract_message(&inst, &fake, &id)).await;
    assert_eq!(step.expect("the job"), JobStep::Done);
    assert_eq!(fx.attachment_text(&id).as_deref(), Some(""), "the message is there, with no text");
    let failed: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_extract_failed")).collect();
    assert_eq!(failed.len(), 1, "one line for the PDF; the DOCX is not supported by the fake");
    let line = failed[0];
    assert_eq!(line.level, tracing::Level::DEBUG);
    assert_eq!(line.field("code"), Some("timeout"));
    assert_eq!(line.field("mime"), Some(PDF_TYPE));
    for event in &log.events {
        for value in event.fields.values() {
            assert!(!value.contains("report.pdf") && !value.contains("example.test"), "a log line holds a name: {value}");
        }
    }
}

/// The code of an entry that answers `{ text: 'app …' }` for a PDF, with the keys and values of its input, and nothing
/// for each other type.
const APP_EXTRACTOR: &str = "import { registries } from 'ferrobase:server'
registries.provide('mailproto.extract', (input) => {
    if (input.type !== 'application/pdf') return undefined
    return { text: 'app ' + Object.keys(input).sort().join(',') + ' ' + input.name + ' ' + input.size + ' ' + input.bytes }
})
";

/// The code of an entry that answers more than 1 MiB of JSON for a PDF.
const HUGE_EXTRACTOR: &str = "import { registries } from 'ferrobase:server'
registries.provide('mailproto.extract', (input) => {
    if (input.type !== 'application/pdf') return undefined
    return { text: 'x'.repeat(1100000) }
})
";

/// E3 (security T12): the registry is called first, and its text wins over the convert worker; a type that the entry
/// does not read goes on to the worker. The input is the type, the name, the size and the base64 bytes of one part,
/// with no other key (no address). An answer above 1 MiB of JSON gives the worker's text and one `debug` line.
#[tokio::test]
async fn the_registry_wins() {
    let fx = fixture_of(MailHarness::with_registry(&[], APP_EXTRACTOR).await);
    let id = fx.store("attachments.eml", "msg-e3a").await;
    let fake = FakeExtractor::new();
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    fake.answer(DOCX_TYPE, pdf_text("docx-text"));
    extract_message(&fx.instance(), &fake, &id).await.expect("the job");
    let expected = format!("app bytes,name,size,type report.pdf {} {PDF_BASE64}\n\ndocx-text", PDF.len());
    assert_eq!(fx.attachment_text(&id), Some(expected));
    assert_eq!(fake.calls(), vec![(DOCX_TYPE.to_string(), DOCX.to_vec())], "the worker gets no call for the PDF");

    let fx = fixture_of(MailHarness::with_registry(&[], HUGE_EXTRACTOR).await);
    let id = fx.store("attachments.eml", "msg-e3b").await;
    let inst = fx.instance();
    let (log, step) = ferrobase_testlog::capture_async(extract_message(&inst, &fake, &id)).await;
    step.expect("the job");
    assert_eq!(fx.attachment_text(&id).as_deref(), Some("pdf-text\n\ndocx-text"));
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_extract_registry_failed")).collect();
    assert_eq!(lines.len(), 1, "one line for the answer that is too large");
    assert_eq!(lines[0].level, tracing::Level::DEBUG);
    assert_eq!(lines[0].field("code"), Some("registry_result_invalid"));
}

/// E4: the text is cut at `maxIndexedTextBytes` at a character boundary: 10 bytes of 20 two-byte characters are 5
/// characters. With 11 bytes the cut falls inside a character, and the text is still the 5 whole characters.
#[tokio::test]
async fn text_is_cut() {
    for max in ["10", "11"] {
        let fx = fixture(&[("maxIndexedTextBytes", max)]).await;
        let id = fx.store("attachments.eml", "msg-e4").await;
        let fake = FakeExtractor::new();
        fake.answer(PDF_TYPE, pdf_text(&"é".repeat(20)));
        extract_message(&fx.instance(), &fake, &id).await.expect("the job");
        let text = fx.attachment_text(&id).expect("a text");
        assert_eq!(text, "é".repeat(5), "maxIndexedTextBytes = {max}");
        assert_eq!(text.chars().count(), 5);
    }
}

/// E5 (security T12): the rows that are NULL at a stop are done after a new start. The twin of "done" is the NULL that
/// the stop left.
#[tokio::test]
async fn a_restart_finds_the_pending_rows() {
    let fx = fixture(&[]).await;
    let first = fx.store("attachments.eml", "msg-e5a").await;
    let second = fx.store("plain.eml", "msg-e5b").await;
    let held = Arc::new(FakeExtractor::new());
    held.hold();
    let inst = fx.instance();
    let task = start_extract_task(&inst, Arc::clone(&held) as _);
    wait_calls(&held, 1).await;
    inst.stop();
    tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
    assert_eq!(fx.attachment_text(&first), None, "the stop left the first message NULL");

    let fake = Arc::new(FakeExtractor::new());
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    let inst = fx.instance();
    let mut counts = inst.extract_counts();
    let task = start_extract_task(&inst, Arc::clone(&fake) as _);
    wait_counts(&mut counts, "one scan", |counts| counts.scans >= 1).await;
    assert_eq!(fx.attachment_text(&first).as_deref(), Some("pdf-text"));
    assert_eq!(fx.attachment_text(&second).as_deref(), Some(""));
    inst.stop();
    tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
}

/// E6 (security T12): a `message/rfc822` part gives its header lines and its body, one level (the PDF inside the second
/// message is not read); `text/csv` and `text/html` attachments are read in the server process, with no call of the
/// worker.
#[tokio::test]
async fn rfc822_and_text_parts() {
    let fx = fixture(&[]).await;
    let forwarded = fx.store("forwarded.eml", "msg-e6a").await;
    let parts = fx.store("text-parts.eml", "msg-e6b").await;
    let fake = FakeExtractor::new();
    fake.answer(PDF_TYPE, pdf_text("inner-pdf-text"));
    let inst = fx.instance();
    extract_message(&inst, &fake, &forwarded).await.expect("the job");
    extract_message(&inst, &fake, &parts).await.expect("the job");

    let text = fx.attachment_text(&forwarded).expect("a text");
    for expected in [
        "From: First Sender <first@example.test>",
        "Subject: The first message",
        "The body of the first message.",
        "From: Second Sender <second@example.test>",
        "Subject: The second message",
        "The body of the second message.",
    ] {
        assert!(text.contains(expected), "{expected:?} is not in {text:?}");
    }
    assert!(!text.contains("inner-pdf-text"), "one level: the parts of an inner message are not read");

    let text = fx.attachment_text(&parts).expect("a text");
    assert_eq!(text, "name,legs\nzebra,4\n\nA giraffe & an okapi");
    assert!(fake.calls().is_empty(), "no call of the worker: {:?}", fake.calls());
}

/// E7 (security T12): a busy convert service leaves `attachment_text` NULL with no `debug` line, and the job waits for
/// a change of `freed`, not for a timer; after the change it does the message again.
#[tokio::test]
async fn busy_keeps_null_and_retries() {
    let fx = fixture(&[]).await;
    let id = fx.store("attachments.eml", "msg-e7").await;
    let fake = Arc::new(FakeExtractor::new());
    fake.answer_once(PDF_TYPE, ExtractOutcome::Busy);
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    fake.answer(DOCX_TYPE, pdf_text("docx-text"));
    let inst = fx.instance();
    let mut counts = inst.extract_counts();
    let (log, ()) = ferrobase_testlog::capture_async(async {
        let task = start_extract_task(&inst, Arc::clone(&fake) as _);
        // A job that wrote the message instead of a wait ends this wait too, and then fails the asserts below.
        wait_counts(&mut counts, "a busy convert service", |counts| counts.busy >= 1 || counts.done >= 1).await;
        assert_eq!(fx.attachment_text(&id), None, "a busy part keeps the message NULL");
        assert_eq!(*counts.borrow(), ExtractCounts { done: 0, busy: 1, scans: 0 });
        fake.free();
        wait_counts(&mut counts, "the message after the free place", |counts| counts.done >= 1).await;
        inst.stop();
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
    })
    .await;
    assert_eq!(fx.attachment_text(&id).as_deref(), Some("pdf-text\n\ndocx-text"));
    assert!(log.events.iter().all(|event| event.field("event") != Some("mail_extract_failed")), "a busy part logs no failure");
    assert_eq!(fake.calls().iter().filter(|(mime, _)| mime == PDF_TYPE).count(), 2, "the PDF is tried again");
}

/// E8 (security T12): a full queue drops ids, and a new start finds each dropped message. The twin of "no row is NULL"
/// is the NULL rows that the full queue left before the new start.
#[tokio::test]
async fn a_full_queue_loses_nothing() {
    let fx = fixture(&[]).await;
    let fake = Arc::new(FakeExtractor::new());
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    let inst = fx.instance();
    let mut counts = inst.extract_counts();
    let task = start_extract_task(&inst, Arc::clone(&fake) as _);
    wait_counts(&mut counts, "the start scan", |counts| counts.scans >= 1).await;

    fake.hold();
    let first = fx.store("attachments.eml", "msg-e8").await;
    inst.extract_queue.try_send(first.clone()).expect("an empty queue takes an id");
    wait_calls(&fake, 1).await;
    let mut dropped = 0_usize;
    for number in 0..1_100_u32 {
        let id = fx.store_as("plain.eml", test_id(&format!("e8-{number}")), false).await;
        if inst.extract_queue.try_send(id).is_err() {
            dropped += 1;
        }
    }
    assert_eq!(dropped, 1_100 - EXTRACT_QUEUE, "the full queue dropped the ids above its capacity");
    fake.release();
    let queued = u64::try_from(EXTRACT_QUEUE + 1).expect("a small count");
    wait_counts(&mut counts, "the queued messages", |counts| counts.done >= queued).await;
    inst.stop();
    tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
    let (left, all) = fx.pending();
    assert_eq!(all, 1_101);
    assert_eq!(left.len(), dropped, "the dropped ids are still NULL");

    let inst = fx.instance();
    let mut counts = inst.extract_counts();
    let task = start_extract_task(&inst, Arc::clone(&fake) as _);
    wait_counts(&mut counts, "the scan of the new start", |counts| counts.scans >= 1).await;
    let (left, all) = fx.pending();
    assert_eq!(all, 1_101);
    assert_eq!(left.len(), 0, "no row is NULL after the new start");
    assert_eq!(fx.attachment_text(&first).as_deref(), Some("pdf-text"));
    inst.stop();
    tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
}

/// The text of the message `id` that another run writes: a field write of the `system()` handle.
fn write_field(fx: &Fx, id: &str, name: &str, value: &str) {
    let set = row(&[(name, text(value))]);
    fx.h.system().update(MESSAGES, id, set, None).expect("the write of the other run");
}

/// E9 (fix round 1, item 1): the write of the text lands only on the version of the NULL read. A newer run that wrote
/// the text between the read and the write wins. The twin: a change of another field (the row is still NULL) does not
/// stop the write.
#[tokio::test]
async fn an_old_write_does_not_land() {
    let fx = fixture(&[]).await;
    let fake = FakeExtractor::new();
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    let inst = fx.instance();

    let id = fx.store("attachments.eml", "msg-e9a").await;
    let step = extract_message_with_hook(&inst, &fake, &id, &mut || write_field(&fx, &id, "attachment_text", "newer")).await;
    assert_eq!(step.expect("the job"), JobStep::Done);
    assert_eq!(fx.attachment_text(&id).as_deref(), Some("newer"), "the old write did not land");

    let other = fx.store_as("attachments.eml", test_id("msg-e9b"), false).await;
    let step = extract_message_with_hook(&inst, &fake, &other, &mut || write_field(&fx, &other, "snippet", "changed")).await;
    assert_eq!(step.expect("the job"), JobStep::Done);
    assert_eq!(fx.attachment_text(&other).as_deref(), Some("pdf-text"), "a row that is still NULL gets the text");
}

/// E10 (fix round 1, item 2): after a stop and a new start of the same instance, the queue takes an id, and the job
/// extracts that message.
#[tokio::test]
async fn a_new_start_of_the_instance_reads_the_queue() {
    let fx = fixture_of(MailHarness::with_convert(&[]).await);
    let mail = Mail::default();
    let _router = mail.router(fx.h.cx());
    let handle = mail.start(Arc::clone(fx.h.cx())).await.expect("the first start");
    handle.stop().await;
    let inst = mail.made_instance().expect("the instance");
    let mut counts = inst.extract_counts();
    let before = *counts.borrow();
    let handle = mail.start(Arc::clone(fx.h.cx())).await.expect("the second start");
    assert!(Arc::ptr_eq(&inst, &mail.made_instance().expect("the instance")), "the same instance");
    wait_counts(&mut counts, "the scan of the second start", |counts| counts.scans > before.scans).await;

    let id = fx.store("plain.eml", "msg-e10").await;
    let sent = inst.extract_queue.try_send(id.clone());
    assert!(sent.is_ok(), "the queue takes the id: {sent:?}");
    wait_counts(&mut counts, "the queued message", |counts| counts.done > before.done).await;
    assert_eq!(fx.attachment_text(&id).as_deref(), Some(""));
    handle.stop().await;
}

/// E11 (fix round 1, item 3): a try after a `Busy` starts at the busy part: the part before it is not converted again.
#[tokio::test]
async fn a_busy_part_does_not_redo_the_parts_before() {
    let fx = fixture(&[]).await;
    let id = fx.store("attachments.eml", "msg-e11").await;
    let fake = FakeExtractor::new();
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    fake.answer_once(DOCX_TYPE, ExtractOutcome::Busy);
    fake.answer(DOCX_TYPE, pdf_text("docx-text"));
    let inst = fx.instance();
    let mut progress = Progress::default();
    let step = extract_message_with(&inst, &fake, &id, &mut progress).await.expect("the job");
    assert_eq!(step, JobStep::Busy);
    assert_eq!(fx.attachment_text(&id), None);
    fake.free();
    let step = extract_message_with(&inst, &fake, &id, &mut progress).await.expect("the job");
    assert_eq!(step, JobStep::Done);
    assert_eq!(fx.attachment_text(&id).as_deref(), Some("pdf-text\n\ndocx-text"));
    let mimes: Vec<String> = fake.calls().into_iter().map(|(mime, _)| mime).collect();
    assert_eq!(mimes, [PDF_TYPE, DOCX_TYPE, DOCX_TYPE], "the PDF is converted one time");
}

/// The code of an entry that holds its place for the type `text/x-hold` until the gate `hold` opens, and answers a text
/// for a PDF.
const HOLDING_EXTRACTOR: &str = "import { registries } from 'ferrobase:server'
registries.provide('mailproto.extract', async (input) => {
    if (input.type === 'text/x-hold') { await __test.wait('hold'); return undefined }
    if (input.type === 'application/pdf') return { text: 'app' }
    return undefined
})
";

/// E12 (fix round 1, item 5): a busy registry entry leaves the message NULL, as a busy convert service does, and the
/// worker gets no call. The twin: when the place is free, the entry's text wins.
#[tokio::test]
async fn a_busy_registry_entry_keeps_null() {
    let fx = fixture_of(MailHarness::with_one_registry_place(&[], HOLDING_EXTRACTOR).await);
    let id = fx.store("attachments.eml", "msg-e12").await;
    let fake = FakeExtractor::new();
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    fake.answer(DOCX_TYPE, pdf_text("docx-text"));
    let pool = fx.h.js_pool().expect("the pool");
    let holder = Arc::clone(&pool);
    let held = ferrobase_spawn::spawn(async move {
        holder.call_registry("mailproto.extract", &serde_json::json!({ "type": "text/x-hold" }), None).await.map(|answers| answers.len())
    });
    let waiter = Arc::clone(&pool);
    ferrobase_spawn::spawn_blocking(move || waiter.wait_for_counts(|counts| counts.shared_calls == 1)).await.expect("the wait");

    let inst = fx.instance();
    let step = extract_message(&inst, &fake, &id).await.expect("the job");
    assert_eq!(step, JobStep::Busy);
    assert_eq!(fx.attachment_text(&id), None, "a busy entry keeps the message NULL");
    assert!(fake.calls().is_empty(), "the worker gets no call for a busy part");

    pool.open_for_tests("hold");
    tokio::time::timeout(HANG_GUARD, held).await.expect("the held call ends").expect("no panic").expect("the call");
    let step = extract_message(&inst, &fake, &id).await.expect("the job");
    assert_eq!(step, JobStep::Done);
    assert_eq!(fx.attachment_text(&id).as_deref(), Some("app\n\ndocx-text"));
}

/// E14 (fix round 2, item 1): after a busy registry entry, with no new mail and no free place of the convert service,
/// the run of the hourly task wakes the job, and the message gets its text. The twin: before the hourly run the message
/// is still NULL, also after the registry place is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hourly_run_wakes_the_job() {
    let fx = fixture_of(MailHarness::with_one_registry_place(&[], HOLDING_EXTRACTOR).await);
    let id = fx.store("attachments.eml", "msg-e14").await;
    let fake = Arc::new(FakeExtractor::new());
    fake.answer(DOCX_TYPE, pdf_text("docx-text"));
    let pool = fx.h.js_pool().expect("the pool");
    let holder = Arc::clone(&pool);
    let held = ferrobase_spawn::spawn(async move {
        holder.call_registry("mailproto.extract", &serde_json::json!({ "type": "text/x-hold" }), None).await.map(|answers| answers.len())
    });
    let waiter = Arc::clone(&pool);
    ferrobase_spawn::spawn_blocking(move || waiter.wait_for_counts(|counts| counts.shared_calls == 1)).await.expect("the wait");

    let inst = fx.instance();
    let mut counts = inst.extract_counts();
    let mut tasks = inst.start_tasks();
    tasks.push(start_extract_task(&inst, Arc::clone(&fake) as _));
    wait_counts(&mut counts, "a busy registry entry", |counts| counts.busy >= 1).await;
    pool.open_for_tests("hold");
    tokio::time::timeout(HANG_GUARD, held).await.expect("the held call ends").expect("no panic").expect("the call");
    assert_eq!(fx.attachment_text(&id), None, "the twin: no wake before the hourly run");

    fx.h.clock().set(T0 + 3_600_000);
    inst.wake_hourly();
    wait_counts(&mut counts, "the message after the hourly run", |counts| counts.done >= 1).await;
    assert_eq!(fx.attachment_text(&id).as_deref(), Some("app\n\ndocx-text"));
    assert!(fake.calls().iter().all(|(mime, _)| mime != PDF_TYPE), "the worker gets no call for the PDF");
    inst.stop();
    for task in tasks {
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
    }
}

/// The code of an entry that throws for a PDF.
const THROWING_EXTRACTOR: &str = "import { registries } from 'ferrobase:server'
registries.provide('mailproto.extract', (input) => {
    if (input.type === 'application/pdf') throw new Error('the entry fails')
    return undefined
})
";

/// E13 (fix round 1, item 5): an entry that throws gives one `debug` line, and the part falls back to the worker.
#[tokio::test]
async fn a_failed_registry_entry_falls_back() {
    let fx = fixture_of(MailHarness::with_registry(&[], THROWING_EXTRACTOR).await);
    let id = fx.store("attachments.eml", "msg-e13").await;
    let fake = FakeExtractor::new();
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    fake.answer(DOCX_TYPE, pdf_text("docx-text"));
    let inst = fx.instance();
    let (log, step) = ferrobase_testlog::capture_async(extract_message(&inst, &fake, &id)).await;
    assert_eq!(step.expect("the job"), JobStep::Done);
    assert_eq!(fx.attachment_text(&id).as_deref(), Some("pdf-text\n\ndocx-text"));
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_extract_registry_failed")).collect();
    assert_eq!(lines.len(), 1, "one line for the entry that threw");
    assert_eq!(lines[0].level, tracing::Level::DEBUG);
    assert_eq!(lines[0].field("code"), Some("registry_entry_failed"));
}

/// The code of an entry that throws an error with the text `SECRET-BODY-TEXT` and the base64 bytes of the PDF part.
const SECRET_EXTRACTOR: &str = "import { registries } from 'ferrobase:server'
registries.provide('mailproto.extract', (input) => {
    if (input.type === 'application/pdf') throw new Error('SECRET-BODY-TEXT ' + input.bytes)
    return undefined
})
";

/// E13b (ruling T12-b, security C50): the log of an entry that throws holds a fixed code, never the text of the throw.
/// The entry throws `SECRET-BODY-TEXT` and the bytes of the attachment: no captured event (its message, a field or a
/// field of a span) and no span holds the text or the bytes.
#[tokio::test]
async fn a_throw_logs_no_attachment_text() {
    let fx = fixture_of(MailHarness::with_registry(&[], SECRET_EXTRACTOR).await);
    let id = fx.store("attachments.eml", "msg-e13b").await;
    let fake = FakeExtractor::new();
    fake.answer(PDF_TYPE, pdf_text("pdf-text"));
    fake.answer(DOCX_TYPE, pdf_text("docx-text"));
    let inst = fx.instance();
    let (log, step) = ferrobase_testlog::capture_async(extract_message(&inst, &fake, &id)).await;
    assert_eq!(step.expect("the job"), JobStep::Done);
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_extract_registry_failed")).collect();
    assert_eq!(lines.len(), 1, "{:?}", log.events);
    assert_eq!(lines[0].field("code"), Some("registry_entry_failed"));
    for needle in ["SECRET-BODY-TEXT", PDF_BASE64] {
        let held = |map: &std::collections::BTreeMap<String, String>| map.values().any(|value| value.contains(needle));
        let in_events = log
            .events
            .iter()
            .any(|event| event.message.contains(needle) || held(&event.fields) || event.spans.iter().any(|(_, fields)| held(fields)));
        assert!(!in_events && !log.spans.iter().any(|span| held(&span.fields)), "a captured line holds {needle}: {:?}", log.events);
    }
}
