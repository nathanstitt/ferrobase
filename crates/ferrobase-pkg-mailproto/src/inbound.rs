//! The delivery of one inbound message (spec 7.2 steps 4-5, 12.5, 15.2; plan mail-3 rulings 10, 12, 17, 22, 28, 29 and
//! the controller carries of Task 11).
//!
//! The order: the auth checks, the filter chain, then the target mailboxes and a read of the room of each, then one
//! blob (the trace block above the received bytes) and ONE transaction for every copy (`store_copies`). A read that
//! fails writes nothing, and a write that fails rolls back every copy: each gives [`InboundOutcome::StorageFailed`]
//! (`451 4.3.0`), so the sender sends the same bytes again and each copy is stored one time. The blob of a failed
//! delivery is a files row that no index row names; the files trim removes it after its `unattached` limit.
//!
//! The log lines hold the transaction id, the message ids, the mailbox ids and codes; never an address, a subject or a
//! body (spec 25.3).

use std::borrow::Cow;
use std::sync::Arc;

use bytes::Bytes;
use ferrobase_data::files::{FileRecord, PutError};
use ferrobase_packages::package_data::{PackageData, PackageFiles};

use crate::after_commit::{PendingCopy, copy_users, pending_rows};
use crate::auth_results::AuthResults;
use crate::filters::{FilterInput, FilterResult, InboundPath, run_chain};
use crate::ids::{ClockIds, RowIds};
use crate::instance::MailInstance;
use crate::members::mailbox_users;
use crate::model::{Direction, Verdict};
use crate::quota::{QuotaRoom, room};
use crate::route::{Recipient, targets};
use crate::rows::{DOMAINS, every_row, find_all, text};
use crate::smtp::codec::{self, Reply};
use crate::smtp::session::RcptRefusal;
use crate::smtp::{Envelope, SessionLimits};
use crate::store::blob::{RawError, RawSource, put_raw};
use crate::store::deliver::{CopyMeta, CopyOutcome, CopyPlan, CopyTarget, QuotaMode, Signed, Store, StoreError, store_copies};
use crate::store::parse::{CalendarPart, MAX_HEADER_BLOCK_BYTES, ParsedMessage, PartEntry, parse_message};
use crate::store::pending::PrivateWrite;
use crate::store::trace::{Prepared, TraceInput, prepare, trace_block};

/// The window of the dedupe of the inbound path (R-MAIL-2): 7 days, in milliseconds.
const DEDUPE_WINDOW_MS: i64 = 7 * 86_400_000;

/// What a hook reads again after the commit. The index row has no calendar field and no `ParsedMessage`, so `load`
/// gives the row fields and the part list, and reads the bytes of the first `text/calendar` part from the blob by its
/// range (pre-flight F13).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredCopy {
    /// The id of the message.
    pub message: String,
    /// The id of its mailbox.
    pub mailbox: String,
    /// The id of its thread.
    pub thread: String,
    /// The member users of the mailbox (empty when the read after the commit failed: one `warn` line).
    pub users: Vec<String>,
    /// The verdict of the copy.
    pub verdict: Verdict,
    /// The From address.
    pub from_address: String,
    /// The subject.
    pub subject: String,
    /// The part list (the ranges of the stored blob).
    pub parts: Vec<PartEntry>,
    /// The first calendar part.
    pub calendar: Option<CalendarPart>,
    /// The auth results.
    pub auth: Option<Arc<AuthResults>>,
}

impl StoredCopy {
    /// Reads the copy `message` again after the commit (ruling 24): the index row (a whole row: no field selection,
    /// ruling 30), the member users of its mailbox, its part list and stored auth results, and the bytes of the first
    /// `text/calendar` part by its range (`PackageFiles::open`). The reads of the rows run in `spawn_blocking`. `None`
    /// when the message is gone. A calendar part that cannot be read or parsed gives `calendar: None`.
    ///
    /// # Errors
    /// `Data` for a failed read of a row (or no data handle); `Files` for a failed read of the file row.
    pub async fn load(inst: &Arc<MailInstance>, message: &str) -> Result<Option<StoredCopy>, StoreError> {
        let (Some(data), Some(files)) = (inst.cx.system(), inst.cx.files()) else {
            return Err(StoreError::Data(ferrobase_packages::package_data::DataError::Storage("the context has no data".to_string())));
        };
        let id = message.to_string();
        let read = ferrobase_spawn::spawn_blocking(move || {
            let Some(row) = data.get(crate::rows::MESSAGES, &id)? else { return Ok(None) };
            let mailbox = text(&row, "mailbox").unwrap_or_default().to_string();
            let users = mailbox_users(&data, &mailbox)?.into_iter().map(|(user, _)| user).collect::<Vec<_>>();
            Ok(Some((row, mailbox, users)))
        })
        .await
        .map_err(|_| StoreError::Files("task_failed".to_string()))?;
        let Some((row, mailbox, users)) = read.map_err(StoreError::Data)? else { return Ok(None) };
        let json = |name: &str| match row.get(name) {
            Some(ferrobase_data::Value::Json(value)) => Some(value.clone()),
            Some(ferrobase_data::Value::Text(value)) => serde_json::from_str(value).ok(),
            _ => None,
        };
        let parts: Vec<PartEntry> = json("parts").and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default();
        let auth = json("auth").and_then(|value| serde_json::from_value::<AuthResults>(value).ok()).map(Arc::new);
        let calendar = match parts.iter().find(|part| part.part_type == "text/calendar") {
            Some(part) => calendar_of(inst, &files, &row, part).await?,
            None => None,
        };
        Ok(Some(StoredCopy {
            message: message.to_string(),
            mailbox,
            thread: text(&row, "thread").unwrap_or_default().to_string(),
            users,
            verdict: text(&row, "verdict").and_then(Verdict::parse).unwrap_or(Verdict::Accept),
            from_address: text(&row, "from_address").unwrap_or_default().to_string(),
            subject: text(&row, "subject").unwrap_or_default().to_string(),
            parts,
            calendar,
            auth,
        }))
    }
}

/// The calendar part of `part` (a `text/calendar` entry of the index row `row`): its header block and body read from the
/// blob by their range, then parsed as one message (the method and the decoded text, as the delivery parse gives them).
async fn calendar_of(
    inst: &MailInstance,
    files: &PackageFiles,
    row: &ferrobase_data::Row,
    part: &PartEntry,
) -> Result<Option<CalendarPart>, StoreError> {
    let Some(raw) = text(row, "raw").map(str::to_string) else { return Ok(None) };
    let lookup = files.clone();
    let record = ferrobase_spawn::spawn_blocking(move || lookup.get(&raw))
        .await
        .map_err(|_| StoreError::Files("task_failed".to_string()))?
        .map_err(|error| StoreError::Files(error.code.to_string()))?;
    let Some(record) = record else { return Ok(None) };
    let start = part.header[0];
    let len = part.body[0].saturating_add(part.body[1]).saturating_sub(start);
    let Ok(mut blob) = files.open(&record, Some(ferrobase_data::files::ByteRange { start, len })).await else { return Ok(None) };
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    loop {
        match blob.next_chunk().await {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            Ok(None) => break,
            Err(_) => return Ok(None),
        }
    }
    Ok(parse_message(&bytes, &crate::extract::job::parse_limits(inst)).calendar)
}

/// The result of [`receive`].
#[derive(Debug, Clone, PartialEq)]
pub enum InboundOutcome {
    /// The message is stored (or each copy was a duplicate).
    Stored {
        /// The outcome of each copy, by mailbox id.
        copies: Vec<(String, CopyOutcome)>,
        /// The recipients that were left out at the end of the data (a full mailbox, no admin).
        refused: Vec<(String, RcptRefusal)>,
        /// The stored copies (not the duplicates).
        stored: Vec<StoredCopy>,
    },
    /// Refused with a permanent error: the reply of the filter result, or of a check of the bytes.
    Rejected {
        /// The reply code.
        reply: u16,
        /// The enhanced status code.
        code: String,
        /// The reply text. It holds no address of a user.
        text: String,
    },
    /// Refused with a temporary error.
    Tempfail {
        /// The reply code.
        reply: u16,
        /// The enhanced status code.
        code: String,
        /// The reply text.
        text: String,
    },
    /// Accepted and not stored.
    Discarded,
    /// A read or a write failed: nothing is stored (`451 4.3.0`).
    StorageFailed,
}

impl InboundOutcome {
    /// The SMTP reply of the outcome for the transaction `id`: `250 2.0.0 Ok <id>` for a stored or a discarded message.
    #[must_use]
    pub fn reply(&self, id: &str) -> Reply {
        match self {
            InboundOutcome::Stored { .. } | InboundOutcome::Discarded => codec::accepted(id),
            InboundOutcome::Rejected { reply, code, text } | InboundOutcome::Tempfail { reply, code, text } => {
                let fallback = if *reply >= 500 { [5, 7, 1] } else { [4, 7, 1] };
                Reply { code: *reply, status: status_of(code).unwrap_or(fallback), text: Cow::Owned(text.clone()) }
            }
            InboundOutcome::StorageFailed => codec::LOCAL_ERROR,
        }
    }

    /// The outcome of the reply `reply`: `Rejected` for a `5xx`, else `Tempfail`.
    fn refused(reply: &Reply) -> InboundOutcome {
        let [class, subject, detail] = reply.status;
        let (code, text) = (format!("{class}.{subject}.{detail}"), reply.text.to_string());
        if reply.code >= 500 {
            InboundOutcome::Rejected { reply: reply.code, code, text }
        } else {
            InboundOutcome::Tempfail { reply: reply.code, code, text }
        }
    }
}

/// The three numbers of an enhanced status code (`5.7.1`).
fn status_of(code: &str) -> Option<[u8; 3]> {
    let mut numbers = code.split('.').map(|number| number.parse::<u8>().ok());
    let status = [numbers.next()??, numbers.next()??, numbers.next()??];
    numbers.next().is_none().then_some(status)
}

/// Trace block, auth, filters, one blob, one copy for each mailbox (spec 7.2 steps 4-5, 12.5, 15.2). `raw` is the
/// received bytes (the spool bytes, or the webhook body of mail-5): ruling 28 strips and parses them in memory. The
/// checks of the end of the data of the session apply first: above `maxMessageBytes` is `552 5.3.4`, no bytes left
/// after the strip `554 5.6.0`, too many `Received` fields `554 5.4.6`, and on port 25 a header section that is too large
/// `552 5.3.4` (the webhook path stores that message as `junk`).
pub async fn receive(inst: &Arc<MailInstance>, envelope: Envelope, raw: Bytes, path: InboundPath) -> InboundOutcome {
    let Ok(id) = ClockIds::new(inst.cx.clock()).new_id() else {
        tracing::warn!(event = "mail_inbound_failed", code = "id", "no transaction id was made");
        return InboundOutcome::StorageFailed;
    };
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > inst.settings.max_message_bytes {
        return InboundOutcome::refused(&codec::TOO_BIG);
    }
    let prepared = match prepare(inst, raw.to_vec()).await {
        Ok(prepared) => prepared,
        Err(RawError::Malformed) => return InboundOutcome::refused(&codec::EMPTY_MESSAGE),
        Err(_) => {
            tracing::warn!(event = "mail_inbound_failed", id = id.as_str(), code = "parse", "the parse of a message did not end");
            return InboundOutcome::StorageFailed;
        }
    };
    if prepared.received > SessionLimits::of(&inst.settings).max_received {
        return InboundOutcome::refused(&codec::MAIL_LOOP);
    }
    // Owner answer Q4 (fix round 1, I2): port 25 refuses a header block that is too large; the provider of the webhook
    // path accepted the message already, so that path stores it as `junk` with the reason `header_too_large`.
    let header = if prepared.header_bytes > MAX_HEADER_BLOCK_BYTES { HeaderBlock::TooLarge } else { HeaderBlock::InLimit };
    if header == HeaderBlock::TooLarge && path == InboundPath::Smtp {
        return InboundOutcome::refused(&codec::HEADER_TOO_BIG);
    }
    deliver(inst, &id, envelope, prepared, (path, header)).await
}

/// The size of the header block of a message that [`deliver`] gets, against `MAX_HEADER_BLOCK_BYTES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderBlock {
    /// At or below the limit.
    InLimit,
    /// Above the limit: only the webhook path delivers it, and the verdict goes up to `junk` (owner answer Q4).
    TooLarge,
}

/// The delivery of a message that passed the checks of the end of the data ([`receive`] after its checks; the session of
/// port 25 after its own). `id` is the transaction id: the `Received` field names it. With [`HeaderBlock::TooLarge`]
/// the verdict goes up to `junk` with the reason `header_too_large`.
pub(crate) async fn deliver(
    inst: &Arc<MailInstance>,
    id: &str,
    mut envelope: Envelope,
    prepared: Prepared,
    (path, header): (InboundPath, HeaderBlock),
) -> InboundOutcome {
    // Ruling 17, carry 4: the webhook path has no DNSBL listing (the client is the provider).
    if path == InboundPath::Webhook {
        envelope.dnsbl = crate::dnsbl::DnsblResult::default();
    }
    let (Some(data), Some(files)) = (inst.cx.system(), inst.cx.files()) else {
        tracing::warn!(event = "mail_inbound_failed", id, code = "no_data", "the data or the files service is missing");
        return InboundOutcome::StorageFailed;
    };
    let (auth, dkim_b) = AuthResults::check_signed(inst, &envelope, &prepared.stripped, &prepared.parsed).await;
    let reader = data.clone();
    let Some(domains) = blocking(id, "domains", move || our_domains(&reader)).await else {
        return InboundOutcome::StorageFailed;
    };
    let input = FilterInput {
        id,
        envelope: &envelope,
        raw: &prepared.stripped,
        parsed: &prepared.parsed,
        auth: &auth,
        dnsbl: &envelope.dnsbl,
        our_domains: &domains,
    };
    let mut chain = run_chain(inst, &input, path).await;
    if header == HeaderBlock::TooLarge {
        chain.header_too_large();
    }
    let filter = inst.filter_override(chain);
    match filter.verdict {
        Verdict::Reject => return refusal_of(&filter, (550, "5.7.1", "Message rejected"), true),
        Verdict::Tempfail => return refusal_of(&filter, (451, "4.7.1", "Try again later"), false),
        Verdict::Discard => {
            tracing::info!(event = "mail_discarded", id, "a filter discarded a message");
            return InboundOutcome::Discarded;
        }
        Verdict::Accept | Verdict::Junk | Verdict::Virus => {}
    }
    store(inst, Message { id, envelope: &envelope, prepared: &prepared, filter, dkim_b }, (data, files)).await
}

/// The outcome of a `reject` or a `tempfail` verdict: the reply of the filter result (carry 3), else `fallback` (the
/// code, the enhanced status code and the text).
fn refusal_of(filter: &FilterResult, fallback: (u16, &str, &str), permanent: bool) -> InboundOutcome {
    let reply = filter.smtp_reply.unwrap_or(fallback.0);
    let code = filter.smtp_code.clone().unwrap_or_else(|| fallback.1.to_string());
    let text = filter.smtp_text.clone().unwrap_or_else(|| fallback.2.to_string());
    if permanent { InboundOutcome::Rejected { reply, code, text } } else { InboundOutcome::Tempfail { reply, code, text } }
}

/// The names of the domains of the app (`domains` rows).
fn our_domains(data: &PackageData) -> Result<Vec<String>, String> {
    let rows = find_all(data, DOMAINS, every_row()).map_err(|error| error.code().to_string())?;
    Ok(rows.iter().filter_map(|row| text(row, "name")).map(str::to_string).collect())
}

/// The code of a failed put (a log value: no path, no detail).
fn put_code(error: &PutError) -> &'static str {
    match error {
        PutError::TooLarge { .. } => "too_large",
        PutError::Cut => "cut",
        PutError::Invalid(_) => "invalid",
        PutError::NoSpace => "no_space",
        PutError::Storage(_) => "storage",
        PutError::ReadOnly => "read_only",
    }
}

/// Runs `work` on a blocking thread; an error (its code) or a failed task writes one `warn` line with `step` and gives
/// `None`.
async fn blocking<T: Send + 'static>(id: &str, step: &'static str, work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Option<T> {
    match ferrobase_spawn::spawn_blocking(work).await {
        Ok(Ok(value)) => Some(value),
        Ok(Err(code)) => {
            tracing::warn!(event = "mail_inbound_failed", id, step, code = code.as_str(), "a step of a delivery failed");
            None
        }
        Err(_) => {
            tracing::warn!(event = "mail_inbound_failed", id, step, code = "task_failed", "a step of a delivery failed");
            None
        }
    }
}

/// The message of [`store`]: the transaction id, the envelope, the prepared bytes, the filter result and the signature
/// key of the dedupe.
struct Message<'a> {
    id: &'a str,
    envelope: &'a Envelope,
    prepared: &'a Prepared,
    filter: FilterResult,
    dkim_b: Option<String>,
}

/// The targets of a delivery after the room read: the copies, and the recipients that were left out.
type Planned = (Vec<CopyTarget>, Vec<(String, RcptRefusal)>);

/// The store of a message whose verdict keeps it: the targets, one blob, one transaction.
async fn store(inst: &Arc<MailInstance>, message: Message<'_>, (data, files): (PackageData, PackageFiles)) -> InboundOutcome {
    let Message { id, envelope, prepared, filter, dkim_b } = message;
    let now = inst.cx.clock().now_ms();
    let auth_header = filter.auth.header(&inst.settings.hostname);
    let trace = trace_block(&TraceInput {
        mail_from: &envelope.mail_from,
        helo: &envelope.helo,
        ptr: filter.auth.iprev.name.as_deref(),
        client: envelope.client,
        hostname: &inst.settings.hostname,
        protocol: envelope.protocol(),
        tls: envelope.tls.as_ref(),
        id,
        date_ms: now,
        auth_results: &auth_header,
    });
    let trace_len = u64::try_from(trace.len()).unwrap_or(u64::MAX);
    let size = trace_len.saturating_add(u64::try_from(prepared.stripped.len()).unwrap_or(u64::MAX));

    let Some((targets, refused)) = plan_targets(inst, id, envelope, filter.verdict, size, &data).await else {
        return InboundOutcome::StorageFailed;
    };
    if targets.is_empty() {
        // No mailbox is left: the reply of the first recipient that was left out (one reply for the whole message). With
        // no refusal, the admins of a role address have no personal mailbox now: `550 5.1.1`, as at RCPT (ruling 10).
        if refused.is_empty() {
            tracing::info!(event = "mail_copy_skipped_no_admin", id, "no admin of a role address has a mailbox at the end of the data");
        }
        let refusal = refused.first().map_or(RcptRefusal::Unknown, |(_, refusal)| refusal.clone());
        return InboundOutcome::refused(&refusal.as_reply());
    }

    let mut bytes = trace;
    bytes.extend_from_slice(&prepared.stripped);
    // Pre-flight F11: the limit is the message limit and the trace block, so a message at the limit is stored.
    let limit = inst.settings.max_message_bytes.saturating_add(trace_len);
    let first = match put_raw(&files, None, RawSource::Bytes(Bytes::from(bytes)), limit).await {
        Ok(record) => record,
        Err(error) => {
            tracing::warn!(
                event = "mail_inbound_failed",
                id,
                step = "put",
                code = put_code(&error),
                "the blob of a message was not stored"
            );
            return InboundOutcome::StorageFailed;
        }
    };
    let parsed = Arc::new(ParsedMessage::clone(&prepared.parsed).with_prefix(trace_len));
    let meta = CopyMeta {
        id: String::new(),
        direction: Direction::In,
        verdict: filter.verdict,
        score: filter.score,
        reasons: filter.reasons.iter().map(|reason| reason.as_str().to_string()).collect(),
        auth: Some(filter.auth.to_json()),
        envelope_from: (!envelope.mail_from.is_empty()).then(|| envelope.mail_from.clone()),
        sent_by: None,
        received_at: now,
        quota: QuotaMode::Grace,
    };
    let job = CopiesJob {
        inst: Arc::clone(inst),
        data: data.clone(),
        files,
        parsed: Arc::clone(&parsed),
        first,
        targets,
        meta,
        dkim_b,
        now,
        auth: filter.auth.clone(),
    };
    let Some(copies) = blocking(id, "store", move || job.run()).await else {
        return InboundOutcome::StorageFailed;
    };
    // The rows of the work after the commit are committed: the runner runs them in its own task, so the reply does
    // not wait for them (ruling 24).
    if copies.iter().any(|(_, copy)| matches!(copy, CopyOutcome::Stored { .. })) {
        inst.after_commit.wake();
    }
    let stored = stored_copies(id, &data, &copies, &parsed, &filter).await;
    for copy in &stored {
        if inst.extract_queue.try_send(copy.message.clone()).is_err() {
            tracing::debug!(event = "mail_extract_queue_full", id = copy.message.as_str(), "the start scan finds the message");
        }
    }
    InboundOutcome::Stored { copies, refused, stored }
}

/// The copies of a delivery (spec 11.2) after the room read of each (ruling 10): the admins are read again for an
/// `Admins` recipient, and an empty list leaves it out (pre-flight F18); a mailbox whose read shows `Full` is left out.
/// `None` when a read fails: then nothing is stored.
async fn plan_targets(
    inst: &Arc<MailInstance>,
    id: &str,
    envelope: &Envelope,
    verdict: Verdict,
    size: u64,
    data: &PackageData,
) -> Option<Planned> {
    let mut refused = Vec::new();
    let mut rcpts = envelope.rcpts.clone();
    let mut admins = Vec::new();
    if rcpts.iter().any(|(_, recipient)| *recipient == Recipient::Admins) {
        let Some(users) = inst.cx.users() else {
            tracing::warn!(event = "mail_inbound_failed", id, step = "admins", code = "no_users", "the admins cannot be read");
            return None;
        };
        admins = match users.admins().await {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(event = "mail_inbound_failed", id, step = "admins", code = error.code, "the admins cannot be read");
                return None;
            }
        };
        if admins.is_empty() {
            tracing::info!(event = "mail_copy_skipped_no_admin", id, "a role address has no admin at the end of the data");
            for (address, _) in rcpts.iter().filter(|(_, recipient)| *recipient == Recipient::Admins) {
                refused.push((address.clone(), RcptRefusal::Unknown));
            }
            rcpts.retain(|(_, recipient)| *recipient != Recipient::Admins);
        }
    }
    let (inst, data, transaction) = (Arc::clone(inst), data.clone(), id.to_string());
    blocking(id, "targets", move || {
        let copies = targets(&data, &admins, &rcpts, verdict).map_err(|_| "lookup".to_string())?;
        let mut kept = Vec::with_capacity(copies.len());
        for copy in copies {
            if inst.quota_fault(&copy.mailbox) {
                return Err("quota_fault".to_string());
            }
            match room(&data, &inst.settings, &copy.mailbox, size).map_err(|error| error.code().to_string())? {
                QuotaRoom::Full => {
                    tracing::info!(
                        event = "mail_copy_skipped_full",
                        id = transaction.as_str(),
                        mailbox = copy.mailbox.as_str(),
                        "a full mailbox is left out at the end of the data"
                    );
                    refused.push((recipient_of(&rcpts, &copy), RcptRefusal::Full));
                }
                QuotaRoom::Fits | QuotaRoom::OverAfter => kept.push(copy),
            }
        }
        Ok((kept, refused))
    })
    .await
}

/// The recipient (as the client wrote it) that reached the copy `copy`: the recipient of its `delivered_to` row, or the
/// first role address for an admin's copy.
fn recipient_of(rcpts: &[(String, Recipient)], copy: &CopyTarget) -> String {
    let found = rcpts.iter().find(|(_, recipient)| match (recipient, copy.delivered_to.as_deref()) {
        (Recipient::Mailbox { address, .. } | Recipient::Group { address, .. }, Some(delivered)) => address == delivered,
        (Recipient::Admins, None) => true,
        _ => false,
    });
    found.map_or_default(|(address, _)| address.clone())
}

/// The blocking part of the store: a files row for each other copy, then [`store_copies`].
struct CopiesJob {
    inst: Arc<MailInstance>,
    data: PackageData,
    files: PackageFiles,
    parsed: Arc<ParsedMessage>,
    first: FileRecord,
    targets: Vec<CopyTarget>,
    meta: CopyMeta,
    dkim_b: Option<String>,
    now: i64,
    /// The auth results of the message, for the `wants` check of the hooks.
    auth: AuthResults,
}

impl CopiesJob {
    /// Blocking. The files rows, the metas and the one transaction of every copy.
    fn run(self) -> Result<Vec<(String, CopyOutcome)>, String> {
        let ids = ClockIds::new(self.inst.cx.clock());
        let mut blobs = Vec::with_capacity(self.targets.len());
        let mut metas = Vec::with_capacity(self.targets.len());
        for n in 0..self.targets.len() {
            // Each copy has its own files row of the one blob, so the delete of one copy frees only its own row.
            let blob =
                if n == 0 { self.first.clone() } else { self.files.duplicate(&self.first).map_err(|error| error.code.to_string())? };
            blobs.push(blob);
            metas.push(CopyMeta { id: ids.new_id().map_err(|error| error.code().to_string())?, ..self.meta.clone() });
        }
        let mut plans: Vec<CopyPlan<'_>> = Vec::with_capacity(self.targets.len());
        for (target, (blob, meta)) in self.targets.iter().zip(blobs.iter().zip(&metas)) {
            let mut extra: Vec<PrivateWrite> = self.inst.store_fault_write(&target.mailbox).into_iter().collect();
            // Ruling 24, carry 1: the after-commit rows of the copy commit in the one transaction of the copies, so a
            // rolled-back delivery writes none and a crash after the commit loses none. A duplicate writes none of them.
            let (users, push_users) = copy_users(&self.data, &target.mailbox).map_err(|error| error.code().to_string())?;
            let copy = PendingCopy {
                mailbox: &target.mailbox,
                users: &users,
                verdict: meta.verdict,
                parsed: &self.parsed,
                auth: Some(&self.auth),
            };
            extra.extend(pending_rows(&ids, &self.inst, &meta.id, &copy, &push_users, self.now).map_err(|error| error.code().to_string())?);
            plans.push(CopyPlan { blob, target, meta, extra });
        }
        let store = Store { data: &self.data, files: &self.files, settings: &self.inst.settings, ids: &ids };
        let signed = Signed { dkim_b: self.dkim_b.as_deref(), since_ms: self.now.saturating_sub(DEDUPE_WINDOW_MS) };
        // delivery: the package's routing chose the mailbox from `mailproto/addresses`; no user acts here, so the audit
        // actor is `system` (spec ruling 12). `self.data` is the `system()` handle of the context: it skips the rules
        // of the collections, which is safe because no user chose the targets or the fields.
        store_copies(store, &self.parsed, &plans, signed).map_err(|error| match error {
            StoreError::Data(data) => data.code().to_string(),
            other => other.to_string(),
        })
    }
}

/// The [`StoredCopy`] of each stored copy, with the member users of its mailbox (a failed read: no users and one `warn`
/// line; the copies are committed).
async fn stored_copies(
    id: &str,
    data: &PackageData,
    copies: &[(String, CopyOutcome)],
    parsed: &ParsedMessage,
    filter: &FilterResult,
) -> Vec<StoredCopy> {
    let stored: Vec<(String, String, String)> = copies
        .iter()
        .filter_map(|(mailbox, copy)| match copy {
            CopyOutcome::Stored { message, thread } => Some((mailbox.clone(), message.clone(), thread.clone().unwrap_or_default())),
            CopyOutcome::Duplicate { .. } => None,
        })
        .collect();
    let mailboxes: Vec<String> = stored.iter().map(|(mailbox, _, _)| mailbox.clone()).collect();
    let reader = data.clone();
    let users = blocking(id, "members", move || {
        let users_of =
            |mailbox: &String| mailbox_users(&reader, mailbox).map(|users| users.into_iter().map(|(user, _)| user).collect::<Vec<_>>());
        mailboxes.iter().map(users_of).collect::<Result<Vec<_>, _>>().map_err(|error| error.code().to_string())
    })
    .await
    .unwrap_or_else(|| vec![Vec::new(); stored.len()]);
    let auth = Arc::new(filter.auth.clone());
    stored
        .into_iter()
        .zip(users)
        .map(|((mailbox, message, thread), users)| StoredCopy {
            message,
            mailbox,
            thread,
            users,
            verdict: filter.verdict,
            from_address: parsed.from_address.clone(),
            subject: parsed.subject.clone(),
            parts: parsed.parts.clone(),
            calendar: parsed.calendar.clone(),
            auth: Some(Arc::clone(&auth)),
        })
        .collect()
}
