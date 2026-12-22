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
use crate::extract::registry::call_extract;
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
    /// The background pool or the org gate of the convert service was busy: `attachment_text` is still NULL.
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
fn parse_limits(inst: &MailInstance) -> ParseLimits {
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

/// The text of one part: the registry first, then the built-in extractor of the server process, then the convert
/// worker for a type of [`format_of`]. `Err(())` is a busy convert service.
async fn part_text(
    inst: &Arc<MailInstance>,
    extractor: &dyn Extractor,
    message: &str,
    (part, bytes): (PartEntry, Vec<u8>),
) -> Result<Option<String>, ()> {
    let max_input = inst.settings.extract_max_input_bytes;
    let input_fits = u64::try_from(bytes.len()).is_ok_and(|length| length <= max_input);
    if input_fits
        && let Some(pool) = inst.cx.pool()
        && let Some(text) = call_extract(&pool, &part, &bytes).await
    {
        return Ok(Some(text));
    }
    if is_builtin(&part.part_type) {
        let limits = parse_limits(inst);
        let text = ferrobase_spawn::spawn_blocking(move || builtin_text(&part, &bytes, &limits)).await.ok().flatten();
        return Ok(text);
    }
    if format_of(&part.part_type).is_none() {
        return Ok(None);
    }
    match extractor.extract(&part.part_type, bytes).await {
        ExtractOutcome::Text(text) => Ok(Some(text)),
        ExtractOutcome::Busy => Err(()),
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
    let mut joined = String::new();
    for part in parts {
        if joined.len() >= max {
            break;
        }
        let Ok(text) = part_text(inst, extractor, message, part).await else {
            return Ok(JobStep::Busy);
        };
        // The white space at the end of a part would add to the blank line between two parts.
        let Some(text) = text.as_deref().map(str::trim_end).filter(|text| !text.is_empty()) else { continue };
        if !joined.is_empty() {
            joined.push_str(PART_SEPARATOR);
        }
        joined.push_str(text);
    }
    let joined = cut_text(joined, max);
    write_text(system, message, joined).await?;
    inst.count_extract(|counts| counts.done = counts.done.saturating_add(1));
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

/// Writes `attachment_text` of the message `message` with the `system()` handle `system` (see [`extract_message`]). A
/// message that is gone is not an error.
async fn write_text(system: PackageData, message: &str, joined: String) -> Result<(), PackageError> {
    let id = message.to_string();
    let set: Row = [("attachment_text".to_string(), Value::Text(joined))].into_iter().collect();
    let written = ferrobase_spawn::spawn_blocking(move || system.update(MESSAGES, &id, set, None)).await.map_err(|_| stopped_failure())?;
    match written {
        Ok(_) | Err(DataError::NotFound) => Ok(()),
        Err(fault) => Err(data_failure(&fault)),
    }
}

/// How a scan of the NULL rows ended.
enum ScanEnd {
    /// Each NULL row was read once.
    Done,
    /// The convert service was busy: the scan stopped at a message, which keeps its NULL.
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
async fn scan(inst: &Arc<MailInstance>, extractor: &dyn Extractor) -> Result<ScanEnd, PackageError> {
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
            match extract_message(inst, extractor, id).await {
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

/// Waits for a change of `freed`. A closed counter never changes: the wait then lasts until the stop of the task.
async fn wait_freed(freed: &mut watch::Receiver<u64>) {
    if freed.changed().await.is_err() {
        std::future::pending::<()>().await;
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
    loop {
        loop {
            // The counter is read before the calls, so a place that is freed after a `Busy` and before the wait
            // still wakes the wait.
            let mut freed = extractor.freed();
            match scan(inst, extractor).await {
                Ok(ScanEnd::Done) => break,
                Ok(ScanEnd::Busy) => {
                    inst.count_extract(|counts| counts.busy = counts.busy.saturating_add(1));
                    wait_freed(&mut freed).await;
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
            let mut freed = extractor.freed();
            match extract_message(inst, extractor, &id).await {
                Ok(JobStep::Done) => {}
                Ok(JobStep::Busy) => {
                    inst.count_extract(|counts| counts.busy = counts.busy.saturating_add(1));
                    wait_freed(&mut freed).await;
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
/// Busy, it waits for a change of `freed()` and does the NULL scan again. Never in an SMTP or IMAP session (spec 10.6.1
/// "When"). [`MailInstance::stop`] ends it; the caller then waits for the handle.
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
    })
}
