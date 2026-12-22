//! The extraction job (spec 10.6, plan rulings 6 and 24): the text of the other parts of a message in
//! `attachment_text`. A NULL `attachment_text` is the durable work list; `''` means done with no text. The job takes
//! the NULL rows at its start (oldest `received_at` first, 100 at a time), then each id of the extraction queue. A part
//! that gives no text is `''`, so it does not run again at each start. When the background pool of the convert service
//! is busy, the message keeps its NULL, and the job waits for the next free place (a change of `Extractor::freed`) and
//! scans the NULL rows again: no text is lost, and no timer runs. The job never runs in an SMTP or IMAP session (spec
//! 10.6.1 "When").

use std::sync::Arc;

use ferrobase_data::files::FileRecord;
use ferrobase_data::{Direction, Expr, Nulls, OrderTerm, Row, Scalar, Value};
use ferrobase_packages::package_data::{DataError, PackageData, PackageFiles};
use ferrobase_packages::rust_package::PackageError;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::extract::adapter::{ExtractFailure, ExtractOutcome, Extractor, format_of};
use crate::extract::builtin::{builtin_text, cut_text, is_builtin};
use crate::extract::registry::{RegistryText, call_extract};
use crate::instance::MailInstance;
use crate::rows::{MESSAGES, field, int, text};
use crate::store::parse::{ParseLimits, PartEntry, parse_message};

/// The rows of one page of the start scan.
pub const SCAN_PAGE: usize = 100;

/// The text between the texts of two parts.
const PART_SEPARATOR: &str = "\n\n";

/// The end of the work on one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStep {
    /// `attachment_text` is written, or the message is gone or was done before.
    Done,
    /// The background pool or the org gate of the convert service, or an entry of `mailproto.extract`, was busy:
    /// `attachment_text` is still NULL.
    Busy,
}

/// What the job did (the counts that a test waits on).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtractCounts {
    /// The messages whose `attachment_text` the job wrote.
    pub done: u64,
    /// The times that the job found the convert service busy and started to wait for a free place.
    pub busy: u64,
    /// The scans of the NULL rows that ended (not stopped and not busy).
    pub scans: u64,
}

/// A failure of one message, as a [`PackageError`].
fn failure(code: &'static str, message: impl Into<String>) -> PackageError {
    PackageError { code, message: message.into() }
}

/// A data fault of a step of one message.
fn data_failure(fault: &DataError) -> PackageError {
    failure("mail_extract_data", format!("a read or a write of the extraction failed: {}", fault.code()))
}

/// A blocking thread that did not end (a panic or a stopped runtime).
fn stopped_failure() -> PackageError {
    failure("stopped", "a blocking step of the extraction did not end")
}

/// The parse limits of the settings of `inst`.
pub(crate) fn parse_limits(inst: &MailInstance) -> ParseLimits {
    let settings = &inst.settings;
    ParseLimits {
        max_parts: usize::try_from(settings.max_indexed_parts).unwrap_or(usize::MAX),
        max_text_bytes: usize::try_from(settings.max_indexed_text_bytes).unwrap_or(usize::MAX),
        max_message_bytes: settings.max_message_bytes,
    }
}

/// True when the row's `attachment_text` is NULL (no field reads as NULL).
fn is_pending(row: &Row) -> bool {
    matches!(row.get("attachment_text"), None | Some(Value::Null))
}

/// The bytes of the blob `record`.
async fn read_blob(files: &PackageFiles, record: &FileRecord) -> std::io::Result<Vec<u8>> {
    let mut blob = files.open(record, None).await?;
    let mut bytes = Vec::with_capacity(usize::try_from(record.size).unwrap_or(0));
    while let Some(chunk) = blob.next_chunk().await? {
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The other parts of `raw` (spec 10.6: each part that is not the main body), in order, each with its body decoded
/// from its transfer encoding. A part whose range is not inside `raw` is left out.
fn other_parts(raw: &[u8], limits: &ParseLimits) -> Vec<(PartEntry, Vec<u8>)> {
    let parsed = parse_message(raw, limits);
    let mut parts = Vec::with_capacity(parsed.other_parts.len());
    for id in &parsed.other_parts {
        let Some(entry) = parsed.parts.iter().find(|part| &part.id == id) else { continue };
        let Some(bytes) = decoded_body(raw, entry) else { continue };
        parts.push((entry.clone(), bytes));
    }
    parts
}

/// The body of `entry` in `raw`, with its transfer encoding decoded; `None` when its range is not inside `raw`.
fn decoded_body(raw: &[u8], entry: &PartEntry) -> Option<Vec<u8>> {
    let start = usize::try_from(entry.body[0]).ok()?;
    let end = start.checked_add(usize::try_from(entry.body[1]).ok()?)?;
    let encoded = raw.get(start..end)?;
    let mut decoder = crate::http::decode::TransferDecoder::new(entry.encoding.as_deref());
    let mut bytes = Vec::with_capacity(encoded.len());
    decoder.push(encoded, &mut bytes);
    decoder.finish(&mut bytes);
    Some(bytes)
}

/// A busy part: its message keeps its NULL.
struct Busy;

/// The text of one part: the registry first, then the built-in extractor of the server process, then the convert
/// worker for a type of [`format_of`]. `Err(Busy)` is a busy registry entry or a busy convert service. A panic of a
/// built-in extractor gives no text and one `warn` line `mail_extract_failed` with the code `crash`.
async fn part_text(
    inst: &Arc<MailInstance>,
    extractor: &dyn Extractor,
    message: &str,
    (part, bytes): (PartEntry, Vec<u8>),
) -> Result<Option<String>, Busy> {
    let max_input = inst.settings.extract_max_input_bytes;
    let input_fits = u64::try_from(bytes.len()).is_ok_and(|length| length <= max_input);
    if input_fits && let Some(pool) = inst.cx.pool() {
        match call_extract(&pool, &part, &bytes).await {
            RegistryText::Text(text) => return Ok(Some(text)),
            // An entry of the type replaces the built-in extractor (spec 10.6): a busy entry is a busy part.
            RegistryText::Busy => return Err(Busy),
            RegistryText::NoText => {}
        }
    }
    if is_builtin(&part.part_type) {
        let limits = parse_limits(inst);
        let mime = part.part_type.clone();
        return match ferrobase_spawn::spawn_blocking(move || builtin_text(&part, &bytes, &limits)).await {
            Ok(text) => Ok(text),
            Err(_) => {
                tracing::warn!(
                    event = "mail_extract_failed",
                    code = "crash",
                    mime = mime.as_str(),
                    id = message,
                    "a built-in extractor ended with a panic"
                );
                Ok(None)
            }
        };
    }
    if format_of(&part.part_type).is_none() {
        return Ok(None);
    }
    match extractor.extract(&part.part_type, bytes).await {
        ExtractOutcome::Text(text) => Ok(Some(text)),
        ExtractOutcome::Busy => Err(Busy),
        ExtractOutcome::NotSupported => Ok(None),
        ExtractOutcome::Failed(kind) => {
            tracing::debug!(
                event = "mail_extract_failed",
                code = failure_kind(kind),
                mime = part.part_type.as_str(),
                id = message,
                "a part gave no text"
            );
            Ok(None)
        }
    }
}

/// The reason kind of spec 10.6.1.
fn failure_kind(kind: ExtractFailure) -> &'static str {
    match kind {
        ExtractFailure::Timeout => "timeout",
        ExtractFailure::Output => "output",
        ExtractFailure::Crash => "crash",
        ExtractFailure::Refused => "refused",
    }
}

/// For one message: each other part, in order; registry first, then built-in, then the Extractor for a type of
/// `format_of`; texts joined with a blank line; cut at maxIndexedTextBytes at a character boundary; `attachment_text`
/// written with system() (`''` when none). A `Busy` stops the message with `attachment_text` still NULL and gives
/// `JobStep::Busy`. A message that is gone, or whose `attachment_text` is not NULL, is `Done` with no write.
///
/// # Errors
/// `mail_no_data` or `mail_no_files` for a context with no data or files handle; a data fault (`DataError::code`) of the
/// read or the write; `mail_read_failed` when the raw blob cannot be read; `stopped` when a blocking step did not end. The
/// row then keeps its NULL, and the next start does it again.
pub async fn extract_message(inst: &Arc<MailInstance>, extractor: &dyn Extractor, message: &str) -> Result<JobStep, PackageError> {
    extract_message_with(inst, extractor, message, &mut Progress::default()).await
}

/// The part texts of the message in progress: the message that a `Busy` stopped, the number of its parts that are done,
/// and their joined text (at most `maxIndexedTextBytes`). The task keeps one, so a try after a `Busy` starts at the busy
/// part; a part that is done is not converted again.
#[derive(Debug, Default)]
pub struct Progress {
    message: String,
    parts_done: usize,
    joined: String,
}

/// As [`extract_message`], with the part texts of `progress`: when `progress` holds `message`, the work starts at its
/// first part that is not done. A `Busy` keeps the texts in `progress`; each other end clears it.
///
/// # Errors
/// As [`extract_message`].
pub async fn extract_message_with(
    inst: &Arc<MailInstance>,
    extractor: &dyn Extractor,
    message: &str,
    progress: &mut Progress,
) -> Result<JobStep, PackageError> {
    one_message(inst, extractor, message, progress, &mut || {}).await
}

/// As [`extract_message`] (feature `test-support`): `before_write` runs after the parts are done and before the write of
/// `attachment_text`, so a test can change the row in between.
///
/// # Errors
/// As [`extract_message`].
#[cfg(feature = "test-support")]
pub async fn extract_message_with_hook(
    inst: &Arc<MailInstance>,
    extractor: &dyn Extractor,
    message: &str,
    before_write: &mut (dyn FnMut() + Send),
) -> Result<JobStep, PackageError> {
    one_message(inst, extractor, message, &mut Progress::default(), before_write).await
}

/// The work of [`extract_message_with`], with the hook `before_write` (a no-op in production).
async fn one_message(
    inst: &Arc<MailInstance>,
    extractor: &dyn Extractor,
    message: &str,
    progress: &mut Progress,
    before_write: &mut (dyn FnMut() + Send),
) -> Result<JobStep, PackageError> {
    if progress.message != message {
        *progress = Progress { message: message.to_string(), ..Progress::default() };
    }
    let step = message_steps(inst, extractor, message, progress, before_write).await;
    if !matches!(step, Ok(JobStep::Busy)) {
        *progress = Progress::default();
    }
    step
}

/// The steps of one message; see [`extract_message`].
async fn message_steps(
    inst: &Arc<MailInstance>,
    extractor: &dyn Extractor,
    message: &str,
    progress: &mut Progress,
    before_write: &mut (dyn FnMut() + Send),
) -> Result<JobStep, PackageError> {
    // A system() handle: the job reads the row and writes only `attachment_text`, a field that it derives from the row's
    // own raw blob (spec 10.6, 15.1), and a user may not write it. The caller is the package's own job, not a user or a
    // request; the id comes from its own scan or from `store_copy`, and the read below checks that the row exists and
    // still has no text before any work.
    let Some(system) = inst.cx.system() else {
        return Err(failure("mail_no_data", "the context has no data handle"));
    };
    let Some(files) = inst.cx.files() else {
        return Err(failure("mail_no_files", "the context has no files service"));
    };
    let reader = system.clone();
    let id = message.to_string();
    let row = ferrobase_spawn::spawn_blocking(move || reader.get(MESSAGES, &id)).await.map_err(|_| stopped_failure())?;
    let Some(row) = row.map_err(|fault| data_failure(&fault))? else {
        return Ok(JobStep::Done);
    };
    if !is_pending(&row) {
        return Ok(JobStep::Done);
    }
    // The write lands only on this version of the row: a newer run that wrote the text first wins.
    let version = int(&row, "_version");
    let parts = match blob_of(&files, &row).await? {
        Some(record) if record.size <= inst.settings.max_message_bytes => {
            let raw = read_blob(&files, &record).await.map_err(|_| failure("mail_read_failed", "the raw blob cannot be read"))?;
            let limits = parse_limits(inst);
            ferrobase_spawn::spawn_blocking(move || other_parts(&raw, &limits)).await.map_err(|_| stopped_failure())?
        }
        // A message above the size limit was never parsed (spec 10.4): it has no other part. A row with no blob has
        // no text.
        _ => Vec::new(),
    };
    let max = usize::try_from(inst.settings.max_indexed_text_bytes).unwrap_or(usize::MAX);
    for (index, part) in parts.into_iter().enumerate().skip(progress.parts_done) {
        if progress.joined.len() >= max {
            break;
        }
        let Ok(text) = part_text(inst, extractor, message, part).await else {
            return Ok(JobStep::Busy);
        };
        progress.parts_done = index.saturating_add(1);
        // The white space at the end of a part would add to the blank line between two parts.
        let Some(text) = text.as_deref().map(str::trim_end).filter(|text| !text.is_empty()) else { continue };
        if !progress.joined.is_empty() {
            progress.joined.push_str(PART_SEPARATOR);
        }
        progress.joined.push_str(text);
        // The kept text stays at most `maxIndexedTextBytes` (a registry text is not cut before).
        progress.joined = cut_text(std::mem::take(&mut progress.joined), max);
    }
    before_write();
    let joined = std::mem::take(&mut progress.joined);
    if write_text(system, message, joined, version).await? {
        inst.count_extract(|counts| counts.done = counts.done.saturating_add(1));
    }
    Ok(JobStep::Done)
}

/// The `_files` row of the raw blob of `row`; `None` when the row names no file that exists.
async fn blob_of(files: &PackageFiles, row: &Row) -> Result<Option<FileRecord>, PackageError> {
    let Some(raw) = text(row, "raw").map(str::to_string) else {
        return Ok(None);
    };
    let lookup = files.clone();
    let record = ferrobase_spawn::spawn_blocking(move || lookup.get(&raw)).await.map_err(|_| stopped_failure())?;
    record.map_err(|_| failure("mail_read_failed", "the file row of the raw blob cannot be read"))
}

/// The most writes of one text: a row that another writer changes each time gets its text at the next start.
const MAX_WRITE_TRIES: usize = 8;

/// Writes `attachment_text` of the message `message` with the `system()` handle `system` (see [`extract_message`]),
/// only when the row still has the `_version` `version` of the read. `true` when the text was written. A message that is
/// gone is not an error. When the row changed after the read (`Stale`), it is read again: a row that has a text now
/// (another run wrote it first) gets no write; a row that is still NULL (another field changed, such as the HTML cache)
/// gets the write with its new version. The text comes from the raw blob, which never changes.
async fn write_text(system: PackageData, message: &str, joined: String, mut version: Option<i64>) -> Result<bool, PackageError> {
    for _ in 0..MAX_WRITE_TRIES {
        let writer = system.clone();
        let id = message.to_string();
        let set: Row = [("attachment_text".to_string(), Value::Text(joined.clone()))].into_iter().collect();
        let written =
            ferrobase_spawn::spawn_blocking(move || writer.update(MESSAGES, &id, set, version)).await.map_err(|_| stopped_failure())?;
        match written {
            Ok(_) => return Ok(true),
            Err(DataError::NotFound) => return Ok(false),
            Err(DataError::Stale) => {}
            Err(fault) => return Err(data_failure(&fault)),
        }
        let reader = system.clone();
        let id = message.to_string();
        let row = ferrobase_spawn::spawn_blocking(move || reader.get(MESSAGES, &id)).await.map_err(|_| stopped_failure())?;
        match row.map_err(|fault| data_failure(&fault))? {
            Some(row) if is_pending(&row) => version = int(&row, "_version"),
            _ => return Ok(false),
        }
    }
    tracing::warn!(
        event = "mail_extract_stale",
        code = "stale",
        id = message,
        "other writers changed the row at each write: the next start writes the text"
    );
    Ok(false)
}

/// How a scan of the NULL rows ended.
enum ScanEnd {
    /// Each NULL row was read once.
    Done,
    /// The convert service or a registry entry was busy: the scan stopped at a message, which keeps its NULL.
    Busy,
}

/// The filter of one page of the scan: `attachment_text` IS NULL, after the row `after` in the order of the scan.
fn scan_filter(after: Option<&(i64, String)>) -> Expr {
    let mut all = vec![Expr::IsNull(field("attachment_text"))];
    if let Some((received_at, id)) = after {
        let at = || Box::new(Expr::Value(Scalar::Int(*received_at)));
        all.push(Expr::Or(vec![
            Expr::Gt(field("received_at"), at()),
            Expr::And(vec![Expr::Eq(field("received_at"), at()), Expr::Gt(field("id"), Box::new(Expr::Value(Scalar::Text(id.clone()))))]),
        ]));
    }
    Expr::And(all)
}

/// The order of the scan: the oldest `received_at` first, then the id.
fn scan_order() -> [OrderTerm; 2] {
    [
        OrderTerm { field: "received_at".to_string(), direction: Direction::Asc, nulls: Nulls::First },
        OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First },
    ]
}

/// One scan of the NULL rows, [`SCAN_PAGE`] rows at a time. A message that fails is logged and keeps its NULL; the scan
/// goes on after it.
async fn scan(inst: &Arc<MailInstance>, extractor: &dyn Extractor, progress: &mut Progress) -> Result<ScanEnd, PackageError> {
    // A system() handle: the scan reads the ids of the rows that the job derives `attachment_text` for (see
    // `extract_message`). The caller is the package's own job; no user rule applies to it.
    let Some(system) = inst.cx.system() else {
        return Err(failure("mail_no_data", "the context has no data handle"));
    };
    let mut after: Option<(i64, String)> = None;
    loop {
        let reader = system.clone();
        let filter = scan_filter(after.as_ref());
        let page = ferrobase_spawn::spawn_blocking(move || reader.find(MESSAGES, Some(&filter), &scan_order(), Some(SCAN_PAGE)))
            .await
            .map_err(|_| stopped_failure())?
            .map_err(|fault| data_failure(&fault))?;
        for row in &page {
            let Some(id) = text(row, "id") else { continue };
            match extract_message_with(inst, extractor, id, progress).await {
                Ok(JobStep::Done) => {}
                Ok(JobStep::Busy) => return Ok(ScanEnd::Busy),
                Err(error) => log_failure(&error, id),
            }
        }
        let last = page.last().and_then(|row| Some((int(row, "received_at")?, text(row, "id")?.to_string())));
        if page.len() < SCAN_PAGE || last.is_none() {
            return Ok(ScanEnd::Done);
        }
        after = last;
    }
}

/// The `warn` line of a message that failed.
fn log_failure(error: &PackageError, id: &str) {
    tracing::warn!(event = "mail_extract_message_failed", code = error.code, id = id, "the text of a message was not extracted");
}

/// The counters that end the wait after a `Busy`. Each is read before the calls, so a change after a `Busy` and before
/// the wait still ends the wait.
struct Wakes {
    /// The free places of the convert service ([`Extractor::freed`]).
    freed: watch::Receiver<u64>,
    /// The runs of the hourly task of the instance: a busy registry has no counter of its own, so a NULL row waits at
    /// most about one hour in an org with no new mail.
    hourly: watch::Receiver<u64>,
}

impl Wakes {
    fn new(inst: &MailInstance, extractor: &dyn Extractor) -> Wakes {
        Wakes { freed: extractor.freed(), hourly: inst.hourly_runs() }
    }
}

/// A change of `counter`; a closed counter never changes.
async fn changed(counter: &mut watch::Receiver<u64>) {
    if counter.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// The wait after a `Busy`: for a change of `freed` (a free place of the convert service), for a run of the hourly task,
/// or for a new id on the queue (a new message is a reason to try again). The id is not kept: its row is NULL, and the
/// scan after the wait finds it.
async fn wait_wake(wakes: &mut Wakes, jobs: &mut Option<mpsc::Receiver<String>>) {
    tokio::select! {
        () = changed(&mut wakes.freed) => {}
        () = changed(&mut wakes.hourly) => {}
        _ = next_id(jobs) => {}
    }
}

/// The next id of the queue; with no queue (an earlier task took it), never.
async fn next_id(jobs: &mut Option<mpsc::Receiver<String>>) -> String {
    match jobs.as_mut() {
        Some(queue) => match queue.recv().await {
            Some(id) => id,
            // The instance holds the sender, so the queue closes only with the instance.
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

/// The work of the task: the scan, then the queue; after a `Busy`, the wait for a free place and the scan again.
async fn work(inst: &Arc<MailInstance>, extractor: &dyn Extractor, jobs: &mut Option<mpsc::Receiver<String>>) {
    // The part texts of the message that a `Busy` stopped: only one message, at most `maxIndexedTextBytes`.
    let mut progress = Progress::default();
    loop {
        loop {
            let mut wakes = Wakes::new(inst, extractor);
            match scan(inst, extractor, &mut progress).await {
                Ok(ScanEnd::Done) => break,
                Ok(ScanEnd::Busy) => {
                    inst.count_extract(|counts| counts.busy = counts.busy.saturating_add(1));
                    wait_wake(&mut wakes, jobs).await;
                }
                Err(error) => {
                    tracing::warn!(event = "mail_extract_scan_failed", code = error.code, "the scan of the messages with no text failed");
                    break;
                }
            }
        }
        inst.count_extract(|counts| counts.scans = counts.scans.saturating_add(1));
        loop {
            let id = next_id(jobs).await;
            let mut wakes = Wakes::new(inst, extractor);
            match extract_message_with(inst, extractor, &id, &mut progress).await {
                Ok(JobStep::Done) => {}
                Ok(JobStep::Busy) => {
                    inst.count_extract(|counts| counts.busy = counts.busy.saturating_add(1));
                    wait_wake(&mut wakes, jobs).await;
                    // The scan finds this message and each other one that a busy pool left NULL.
                    break;
                }
                Err(error) => log_failure(&error, &id),
            }
        }
    }
}

/// The task: at start, the messages with attachment_text IS NULL (oldest first, 100 at a time); then each id on
/// `MailInstance::extract_queue` (capacity 1024; a full queue drops the id and the next start scan finds it); after a
/// Busy, it waits for a change of `freed()` (or a new id) and does the NULL scan again. Never in an SMTP or IMAP session
/// (spec 10.6.1 "When"). [`MailInstance::stop`] ends it; the caller then waits for the handle. At its end the task gives
/// the queue back to the instance, so a later start of the same instance reads it (the senders never see it closed).
pub fn start_extract_task(inst: &Arc<MailInstance>, extractor: Arc<dyn Extractor>) -> JoinHandle<()> {
    let inst = Arc::clone(inst);
    let mut stop = inst.stop_watch();
    ferrobase_spawn::spawn(async move {
        let mut jobs = inst.take_extract_jobs();
        if jobs.is_none() {
            tracing::debug!(event = "mail_extract_no_queue", code = "taken", "an earlier task took the queue: this task scans only");
        }
        // The task ends at the stop and does not wait for the work; a blocking step that runs ends by itself.
        tokio::select! {
            // A closed watch is a stop too: the instance that holds the sender is gone.
            _ = stop.wait_for(|stopped| *stopped) => {}
            () = work(&inst, extractor.as_ref(), &mut jobs) => {}
        }
        inst.give_back_extract_jobs(jobs);
    })
}
