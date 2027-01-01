//! The import of a raw message into a mailbox (lane mail-gaps, G205; rulings 11 to 14).
//!
//! `POST /api/mailproto/mailboxes/{id}/import?folder=<special>&seen=<bool>&flagged=<bool>&receivedAt=<ms>`, with the raw
//! message as the body and `Content-Type: message/rfc822`: 200 `{"message": <id>, "duplicate": <bool>}`.
//!
//! The route checks, in this order: the bearer with the scopes `read` and `write`, no impersonation mark and the caller
//! again (`write_caller` of the write routes); a free place of the [`IMPORT_CONCURRENCY`] places of the instance (else 503 `server_busy`
//! with `Retry-After: 1`); the type (else 415 `mail_bad_type`); the query (400 `mail_bad_folder`, `mail_bad_flag`,
//! `mail_bad_time` or `mail_bad_query`); the read of the mailbox as the caller (404, the same as no mailbox); the caller
//! is a writer of the mailbox (403 `forbidden`). Only then does it read the body, at most `maxMessageBytes` (413
//! `mail_too_large`) and at a rate of at least [`IMPORT_MIN_RATE`] after [`IMPORT_BODY_GRACE`], as a mean and in the
//! last window of that length (408 `mail_body_slow`), and call [`import_message`].
//!
//! [`import_message`] uses the parse and store path of a delivery: `put_message` (our own `Authentication-Results`
//! headers go first) and one `store_copy` with a strict quota. It runs no filter, writes no trace block, no after-commit
//! row (no push, no `mailproto.delivered`) and no outbound row: an import is the user's own mail, not a receipt, and it
//! sends nothing. After the commit the id of a new copy goes to the extraction queue.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use ferrobase_data::files::PutError;
use ferrobase_packages::package_data::DataError;
use http_body::Body as _;
use serde_json::json;

use crate::extract::job::parse_limits;
use crate::http::parts::{Refused, error};
use crate::http::writes::{read_mailbox, write_caller};
use crate::ids::{ClockIds, RowIds as _};
use crate::instance::MailInstance;
use crate::members::is_writer;
use crate::model::{Direction, SpecialFolder, Verdict};
use crate::store::blob::{RawError, put_message};
use crate::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, StoreError, store_copy};

/// The most imports of one instance whose bytes are in memory at one time (ruling 12): each holds up to two times
/// `maxMessageBytes` (the body and the stripped copy).
pub const IMPORT_CONCURRENCY: usize = 4;

/// The time that the body of an import may take before [`IMPORT_MIN_RATE`] counts: the default grace of the body of a
/// JS route (`routes.streamGraceMs`).
pub const IMPORT_BODY_GRACE: Duration = Duration::from_secs(30);

/// The least mean rate of the body of an import after the grace, in bytes per second: the default of a JS route
/// (`routes.streamMinBytesPerSecond`).
pub const IMPORT_MIN_RATE: u64 = 16 * 1024;

/// The most milliseconds that an explicit `receivedAt` may be after now (ruling 11).
const AHEAD_MS: i64 = 86_400_000;

/// The type of the body of an import.
const RFC822: &str = "message/rfc822";

/// Where an import goes and its flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportOptions {
    /// The special folder of the copy: not `Drafts`. `Sent` makes an outbound copy of the caller.
    pub folder: SpecialFolder,
    /// The `seen` flag of the state row.
    pub seen: bool,
    /// The `flagged` flag of the state row.
    pub flagged: bool,
    /// The time of the receipt, in milliseconds, from 1 to now + 1 day; `None` for the `Date` of the message when it is
    /// from 1 to now, else now.
    pub received_at: Option<i64>,
}

impl Default for ImportOptions {
    fn default() -> ImportOptions {
        ImportOptions { folder: SpecialFolder::Inbox, seen: false, flagged: false, received_at: None }
    }
}

/// The result of an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    /// The id of the new message, or of the message with the same `Message-ID` and the same bytes.
    pub message: String,
    /// True when the mailbox has the message already: nothing was written.
    pub duplicate: bool,
}

/// Why an import wrote nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImportRefusal {
    /// The folder is `Drafts`.
    #[error("mail_bad_folder")]
    BadFolder,
    /// The explicit time of the receipt is not from 1 to now + 1 day.
    #[error("mail_bad_time")]
    BadTime,
    /// The caller is not an owner or a member of the mailbox (a reader, a guest, a deleted user, no member, no mailbox).
    #[error("forbidden")]
    NotWriter,
    /// The mailbox went before the write.
    #[error("not_found")]
    NotFound,
    /// The message has no byte after the removal of our own `Authentication-Results` headers.
    #[error("mail_malformed")]
    Malformed,
    /// The message is above `maxMessageBytes`.
    #[error("mail_too_large")]
    TooLarge,
    /// The copy puts the mailbox above its quota.
    #[error("mail_over_quota")]
    OverQuota,
    /// The caller was disabled or deleted before the write.
    #[error("session_ended")]
    SessionEnded,
    /// The database or the files service is busy or failed: a retry of the same bytes is safe.
    #[error("server_busy")]
    Busy,
    /// The context has no data or files handle.
    #[error("mail_no_data")]
    NoData,
}

impl ImportRefusal {
    /// The stable code of the refusal.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            ImportRefusal::BadFolder => "mail_bad_folder",
            ImportRefusal::BadTime => "mail_bad_time",
            ImportRefusal::NotWriter => "forbidden",
            ImportRefusal::NotFound => "not_found",
            ImportRefusal::Malformed => "mail_malformed",
            ImportRefusal::TooLarge => "mail_too_large",
            ImportRefusal::OverQuota => "mail_over_quota",
            ImportRefusal::SessionEnded => "session_ended",
            ImportRefusal::Busy => "server_busy",
            ImportRefusal::NoData => "mail_no_data",
        }
    }

    /// The HTTP status of the refusal.
    #[must_use]
    pub fn status(self) -> StatusCode {
        match self {
            ImportRefusal::BadFolder | ImportRefusal::BadTime | ImportRefusal::Malformed => StatusCode::BAD_REQUEST,
            ImportRefusal::NotWriter => StatusCode::FORBIDDEN,
            ImportRefusal::NotFound => StatusCode::NOT_FOUND,
            ImportRefusal::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ImportRefusal::OverQuota => StatusCode::INSUFFICIENT_STORAGE,
            ImportRefusal::SessionEnded => StatusCode::UNAUTHORIZED,
            ImportRefusal::Busy => StatusCode::SERVICE_UNAVAILABLE,
            ImportRefusal::NoData => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

/// The refusal of a failed read or write of the database. The log line has the code only: no subject and no sender
/// (security C50).
fn read_refusal(fault: &DataError) -> ImportRefusal {
    tracing::warn!(event = "mail_import_failed", code = fault.code(), "a read or a write of an import failed");
    ImportRefusal::Busy
}

/// The refusal of a failed `put_message`.
fn raw_refusal(fault: &RawError) -> ImportRefusal {
    match fault {
        RawError::Malformed => ImportRefusal::Malformed,
        RawError::Put(PutError::TooLarge { .. }) => ImportRefusal::TooLarge,
        other => {
            tracing::warn!(event = "mail_import_failed", code = other.code(), "the blob of an import could not be stored");
            ImportRefusal::Busy
        }
    }
}

/// The refusal of a failed `store_copy`.
fn store_refusal(fault: &StoreError) -> ImportRefusal {
    match fault {
        StoreError::OverQuota => ImportRefusal::OverQuota,
        StoreError::Data(DataError::UnknownActor) => ImportRefusal::SessionEnded,
        StoreError::Data(DataError::NotFound) => ImportRefusal::NotFound,
        StoreError::Data(data) => read_refusal(data),
        other => {
            tracing::warn!(event = "mail_import_failed", code = %other, "the copy of an import could not be stored");
            ImportRefusal::Busy
        }
    }
}

/// Checks an explicit time of the receipt: from 1 to `now` + 1 day.
fn check_time(received_at: i64, now: i64) -> Result<i64, ImportRefusal> {
    if (1..=now.saturating_add(AHEAD_MS)).contains(&received_at) { Ok(received_at) } else { Err(ImportRefusal::BadTime) }
}

/// Imports `raw` into `mailbox` for `user` (ruling 14: the Rust API of a peer; the route calls it after its checks).
/// `user` must be an owner or a member of `mailbox`: the function checks it again before the write, in the blocking
/// step of the store. An explicit time of the receipt and the folder are checked before any write. A blob whose copy
/// was refused stays unattached, and the files trim removes it.
///
/// # Errors
/// An [`ImportRefusal`]; nothing is written for each.
pub async fn import_message(
    inst: &Arc<MailInstance>,
    user: &str,
    mailbox: &str,
    raw: &[u8],
    options: ImportOptions,
) -> Result<ImportOutcome, ImportRefusal> {
    if options.folder == SpecialFolder::Drafts {
        return Err(ImportRefusal::BadFolder);
    }
    let now = inst.cx.clock().now_ms();
    let explicit = options.received_at.map(|received_at| check_time(received_at, now)).transpose()?;
    let (Some(files), Some(system)) = (inst.cx.files(), inst.cx.system()) else { return Err(ImportRefusal::NoData) };
    let settings = Arc::clone(&inst.settings);
    let stored = put_message(&files, None, raw, &settings.hostname, settings.max_message_bytes, parse_limits(inst))
        .await
        .map_err(|fault| raw_refusal(&fault))?;
    let received_at = explicit.unwrap_or_else(|| stored.parsed.date.filter(|date| (1..=now).contains(date)).unwrap_or(now));
    let sent = options.folder == SpecialFolder::Sent;
    let ids = ClockIds::new(inst.cx.clock());
    let (user, mailbox) = (user.to_string(), mailbox.to_string());
    let copied = ferrobase_spawn::spawn_blocking(move || -> Result<CopyOutcome, ImportRefusal> {
        if !is_writer(&system, &user, &mailbox).map_err(|fault| read_refusal(&fault))? {
            return Err(ImportRefusal::NotWriter);
        }
        // Derived rows after the writer check: the caller is an owner or a member of the mailbox (checked above), and
        // the copy writes the message, the thread, the state and the mailbox counters, which have no client write rule
        // (only the server stores a message, spec 9.1). `with_actor` records the caller as the actor of each write.
        let data = system.with_actor(&user);
        let store = Store { data: &data, files: &files, settings: &settings, ids: &ids };
        let target = CopyTarget {
            mailbox,
            delivered_to: None,
            state: StateTarget { folder: options.folder, seen: options.seen, flagged: options.flagged },
        };
        let meta = CopyMeta {
            id: ids.new_id().map_err(|fault| read_refusal(&fault))?,
            direction: if sent { Direction::Out } else { Direction::In },
            verdict: Verdict::Accept,
            score: 0.0,
            reasons: Vec::new(),
            auth: None,
            envelope_from: None,
            sent_by: sent.then(|| user.clone()),
            received_at,
            quota: QuotaMode::Strict,
        };
        store_copy(store, &stored.record, &stored.parsed, &target, &meta, &[]).map_err(|fault| store_refusal(&fault))
    })
    .await;
    match copied {
        Ok(Ok(CopyOutcome::Stored { message, .. })) => {
            if inst.extract_queue.try_send(message.clone()).is_err() {
                tracing::debug!(event = "mail_extract_queue_full", id = message.as_str(), "the start scan finds the message");
            }
            Ok(ImportOutcome { message, duplicate: false })
        }
        Ok(Ok(CopyOutcome::Duplicate { message })) => Ok(ImportOutcome { message, duplicate: true }),
        Ok(Err(refusal)) => Err(refusal),
        Err(_) => {
            tracing::warn!(event = "mail_import_failed", code = "mail_task_failed", "the store step of an import did not end");
            Err(ImportRefusal::Busy)
        }
    }
}

/// A JSON error answer; a 503 also has `Retry-After: 1` (ruling 12).
fn refusal(status: StatusCode, code: &str) -> Refused {
    let mut answer = error(status, code);
    if status == StatusCode::SERVICE_UNAVAILABLE {
        answer.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    Box::new(answer)
}

/// The answer of an [`ImportRefusal`].
fn refusal_of(refused: ImportRefusal) -> Refused {
    refusal(refused.status(), refused.code())
}

/// True when the type of the body is `message/rfc822` (parameters and case aside).
fn is_rfc822(headers: &HeaderMap) -> bool {
    let Some(kind) = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()) else { return false };
    kind.split(';').next().is_some_and(|media| media.trim().eq_ignore_ascii_case(RFC822))
}

/// A flag of the query: `true`, `false`, or `false` when the query does not have it.
fn flag_of(query: &HashMap<String, String>, name: &str) -> Result<bool, Refused> {
    match query.get(name).map(String::as_str) {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(refusal(StatusCode::BAD_REQUEST, "mail_bad_flag")),
    }
}

/// The options of the query `query` of an import (ruling 11); `now` is the time of the request.
fn options_of(query: &HashMap<String, String>, now: i64) -> Result<ImportOptions, Refused> {
    let folder = match query.get("folder").map(|text| SpecialFolder::parse(text)) {
        None => SpecialFolder::Inbox,
        Some(Some(folder)) if folder != SpecialFolder::Drafts => folder,
        Some(_) => return Err(refusal_of(ImportRefusal::BadFolder)),
    };
    let received_at = match query.get("receivedAt") {
        None => None,
        Some(text) => {
            let value = text.parse::<i64>().map_err(|_| refusal_of(ImportRefusal::BadTime))?;
            Some(check_time(value, now).map_err(refusal_of)?)
        }
    };
    Ok(ImportOptions { folder, seen: flag_of(query, "seen")?, flagged: flag_of(query, "flagged")?, received_at })
}

/// The writer check of the route, before the body is read.
async fn check_writer(inst: &MailInstance, user: &str, mailbox: &str) -> Result<(), Refused> {
    let Some(system) = inst.cx.system() else { return Err(refusal_of(ImportRefusal::NoData)) };
    let (user, mailbox) = (user.to_string(), mailbox.to_string());
    match ferrobase_spawn::spawn_blocking(move || is_writer(&system, &user, &mailbox)).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(refusal_of(ImportRefusal::NotWriter)),
        Ok(Err(fault)) => Err(refusal_of(read_refusal(&fault))),
        Err(_) => {
            tracing::warn!(event = "mail_import_failed", code = "mail_task_failed", "the writer check of an import did not end");
            Err(refusal_of(ImportRefusal::Busy))
        }
    }
}

/// The time that a body may take when `read` bytes of it came: [`IMPORT_BODY_GRACE`], and one second for each
/// [`IMPORT_MIN_RATE`] bytes. The import holds a place while it reads, so a slow body must end (security: a member with
/// four connections that send one byte at a time would else hold each place of the instance).
fn allowed(read: u64) -> Duration {
    IMPORT_BODY_GRACE.saturating_add(Duration::from_millis(read.saturating_mul(1000) / IMPORT_MIN_RATE))
}

/// The steps of a window of [`BodyRate`]: the marks of a window that are at most 1/32 of it apart are one mark, as in
/// the window of a JS route.
const RATE_STEPS: u32 = 32;

/// The lowest rate of the body of an import in a window that slides, as the body of a JS route (`routes.streamGraceMs`
/// and `routes.streamMinBytesPerSecond`): the window has the length of [`IMPORT_BODY_GRACE`], and after the grace the
/// bytes of the last window must be at least [`IMPORT_MIN_RATE`] for each second of it. The mean rate of [`allowed`]
/// alone lets a body that sends most of its bytes fast and then stalls keep its place for many minutes; with the window
/// it ends at most one window and one step after its last bytes.
///
/// A byte counts at the end of its step (1/32 of the window), so a body that is not cut has its marks in one window and
/// one step: at most 32 + 2 marks.
struct BodyRate {
    /// (the time since the start at which the bytes count, the bytes read by then), the oldest first. The oldest mark
    /// is the last one whose bytes the window still needs.
    marks: std::collections::VecDeque<(Duration, u64)>,
}

impl BodyRate {
    /// The bytes that a window must hold.
    const NEED: u64 = IMPORT_MIN_RATE * IMPORT_BODY_GRACE.as_secs();

    fn new() -> BodyRate {
        BodyRate { marks: std::collections::VecDeque::from([(Duration::ZERO, 0)]) }
    }

    /// The body has `read` bytes `at` the time since its start.
    fn arrived(&mut self, at: Duration, read: u64) {
        let step = IMPORT_BODY_GRACE / RATE_STEPS;
        let steps = u32::try_from(at.as_nanos() / step.as_nanos()).unwrap_or(u32::MAX).saturating_add(1);
        let at = step.saturating_mul(steps);
        match self.marks.back_mut() {
            Some(last) if last.0 == at => last.1 = read,
            _ => self.marks.push_back((at, read)),
        }
        // After a mark whose bytes and the need are not more than `read`, the window has its need: it no longer counts.
        while self.marks.len() > 1 && self.marks.front().is_some_and(|&(_, bytes)| bytes.saturating_add(Self::NEED) <= read) {
            self.marks.pop_front();
        }
    }

    /// The time since the start at which the body of `read` bytes is too slow if no more bytes come: the end of the
    /// window of the oldest mark that it still needs, not before the grace, and not after the mean rate of [`allowed`].
    fn end(&self, read: u64) -> Duration {
        let oldest = self.marks.front().map_or(Duration::ZERO, |&(at, _)| at);
        IMPORT_BODY_GRACE.max(oldest.saturating_add(IMPORT_BODY_GRACE)).min(allowed(read))
    }
}

/// The body of an import: at most `limit` bytes, at a rate of at least [`IMPORT_MIN_RATE`] after the grace, both as a
/// mean ([`allowed`]) and in the last window ([`BodyRate`]), on the clock of Tokio. A `Content-Length` above the limit
/// is refused before any byte is read; else the read stops at the first chunk past the limit.
///
/// # Errors
/// 413 `mail_too_large`; 408 `mail_body_slow` when the next bytes do not come in the time of [`BodyRate::end`]; 400
/// `mail_body_cut` when the body ends with an error (the client went). The place of the import goes with the refusal.
async fn body_of(headers: &HeaderMap, mut body: Body, limit: u64) -> Result<Bytes, Refused> {
    let declared = headers.get(header::CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit) {
        return Err(refusal_of(ImportRefusal::TooLarge));
    }
    let started = tokio::time::Instant::now();
    let mut rate = BodyRate::new();
    let mut raw = BytesMut::new();
    loop {
        let read = u64::try_from(raw.len()).unwrap_or(u64::MAX);
        let next = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx));
        // `timeout` takes a wait that is too large for an `Instant` as no bound, with no overflow.
        let Ok(frame) = tokio::time::timeout(rate.end(read).saturating_sub(started.elapsed()), next).await else {
            return Err(refusal(StatusCode::REQUEST_TIMEOUT, "mail_body_slow"));
        };
        let data = match frame {
            None => return Ok(raw.freeze()),
            Some(Err(_)) => return Err(refusal(StatusCode::BAD_REQUEST, "mail_body_cut")),
            Some(Ok(frame)) => match frame.into_data() {
                Ok(data) => data,
                // A trailer frame has no bytes of the message.
                Err(_) => continue,
            },
        };
        let now_read = read.saturating_add(u64::try_from(data.len()).unwrap_or(u64::MAX));
        if now_read > limit {
            return Err(refusal_of(ImportRefusal::TooLarge));
        }
        rate.arrived(started.elapsed(), now_read);
        raw.extend_from_slice(&data);
    }
}

/// `POST /api/mailproto/mailboxes/{id}/import` (ruling 11).
pub(crate) async fn import_route(State(inst): State<Arc<MailInstance>>, Path(id): Path<String>, request: Request) -> Response {
    match import_answer(&inst, &id, request).await {
        Ok(answer) => answer,
        Err(refused) => *refused,
    }
}

async fn import_answer(inst: &Arc<MailInstance>, id: &str, request: Request) -> Result<Response, Refused> {
    let (parts, body) = request.into_parts();
    let caller = write_caller(inst, &parts.headers).await?;
    let Ok(_place) = inst.imports.try_acquire() else { return Err(refusal_of(ImportRefusal::Busy)) };
    if !is_rfc822(&parts.headers) {
        return Err(refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, "mail_bad_type"));
    }
    let Ok(Query(query)) = Query::<HashMap<String, String>>::try_from_uri(&parts.uri) else {
        return Err(refusal(StatusCode::BAD_REQUEST, "mail_bad_query"));
    };
    let options = options_of(&query, inst.cx.clock().now_ms())?;
    read_mailbox(inst, &caller, id).await?;
    let user = caller.user().id.as_str();
    check_writer(inst, user, id).await?;
    let raw = body_of(&parts.headers, body, inst.settings.max_message_bytes).await?;
    let outcome = import_message(inst, user, id, &raw, options).await.map_err(refusal_of)?;
    Ok((StatusCode::OK, Json(json!({ "message": outcome.message, "duplicate": outcome.duplicate }))).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect()
    }

    /// The type check ignores the case and the parameters; each other type is refused.
    #[test]
    fn only_rfc822_is_a_body() {
        let headers = |kind: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(kind).expect("a header"));
            headers
        };
        assert!(is_rfc822(&headers("message/rfc822")));
        assert!(is_rfc822(&headers("Message/RFC822 ; charset=utf-8")));
        for kind in ["text/plain", "message/rfc8220", "message/rfc822x", "application/octet-stream", ""] {
            assert!(!is_rfc822(&headers(kind)), "{kind}");
        }
        assert!(!is_rfc822(&HeaderMap::new()), "no type");
    }

    /// The times of the receipt: 1 and now + 1 day pass; 0, a negative time and one more millisecond are refused.
    #[test]
    fn the_time_bounds() {
        let now = 1_000_000;
        assert_eq!(check_time(1, now), Ok(1));
        assert_eq!(check_time(now + AHEAD_MS, now), Ok(now + AHEAD_MS));
        for bad in [0, -1, now + AHEAD_MS + 1, i64::MIN] {
            assert_eq!(check_time(bad, now), Err(ImportRefusal::BadTime), "{bad}");
        }
    }

    /// The time of a body: the grace with no byte, one second more for each `IMPORT_MIN_RATE` bytes.
    #[test]
    fn the_body_time_grows_with_the_bytes() {
        assert_eq!(allowed(0), IMPORT_BODY_GRACE);
        assert_eq!(allowed(IMPORT_MIN_RATE), IMPORT_BODY_GRACE + Duration::from_secs(1));
        assert_eq!(allowed(26_214_400), IMPORT_BODY_GRACE + Duration::from_millis(1_600_000));
        assert!(allowed(u64::MAX) > IMPORT_BODY_GRACE, "no overflow");
    }

    /// The window: with no byte the grace; a body at the least rate keeps going; bytes that came fast count for one
    /// window (and their step) only; the mean rate still bounds a body that is slow from the start.
    #[test]
    fn the_window_of_the_body_rate() {
        let step = IMPORT_BODY_GRACE / RATE_STEPS;
        let mut rate = BodyRate::new();
        assert_eq!(rate.end(0), IMPORT_BODY_GRACE);

        // 20 MiB at once: the end is one window after the step of those bytes, not the 21 minutes of the mean rate
        rate.arrived(Duration::from_millis(1), 20 << 20);
        assert_eq!(rate.end(20 << 20), step + IMPORT_BODY_GRACE);

        // the least rate for each step after it: each end is after the time of the next step
        let mut rate = BodyRate::new();
        let per_step = u64::try_from(u128::from(IMPORT_MIN_RATE) * step.as_nanos() / 1_000_000_000).expect("a small count") + 1;
        let mut read = 0;
        for n in 1..=200_u32 {
            read += per_step;
            let at = step * n - Duration::from_millis(1);
            rate.arrived(at, read);
            assert!(rate.end(read) > at + step, "step {n}: {:?}", rate.end(read));
            assert!(rate.marks.len() <= RATE_STEPS as usize + 2, "step {n}: {} marks", rate.marks.len());
        }

        // a trickle from the start ends at the grace
        let mut rate = BodyRate::new();
        rate.arrived(Duration::from_secs(1), 1);
        assert_eq!(rate.end(1), IMPORT_BODY_GRACE);

        // the need of one window at 20 s counts at the end of its step (the 22nd): one window after it, before the 60 s
        // of the mean rate
        let mut rate = BodyRate::new();
        rate.arrived(Duration::from_secs(20), BodyRate::NEED);
        assert_eq!(allowed(BodyRate::NEED), Duration::from_secs(60));
        assert_eq!(rate.end(BodyRate::NEED), step * 22 + IMPORT_BODY_GRACE);
    }

    /// The defaults of an empty query, and `sent` as a folder.
    #[test]
    fn the_query_defaults() {
        assert_eq!(options_of(&query(&[]), 5).ok(), Some(ImportOptions::default()));
        let sent = options_of(&query(&[("folder", "sent"), ("seen", "true")]), 5).ok();
        assert_eq!(sent, Some(ImportOptions { folder: SpecialFolder::Sent, seen: true, ..ImportOptions::default() }));
    }
}
