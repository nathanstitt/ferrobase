//! The copies of one message (spec 15.2, 15.4): the target of each copy, and the store of a copy in one transaction.
//!
//! A copy is one `PackageData::batch_also` of `system()` (ruling 39): the index row, the mailbox counters with the
//! `_version` that was read, the one state row of the message (the state of a mailbox is shared), the thread row, the
//! `thread_states` row of the thread, and the private statements `extra` of the caller (ruling 40). A draft is shared by
//! the members of its mailbox as each other copy; until it is sent it has no thread and no summary, so its state row has
//! a null `thread` (the draft marker of a state row), and each other state row has a thread. The duplicate check, the
//! thread lookup and the mailbox read are inside the retry loop (ruling 13): a `Stale` answer reads all of them again, so
//! two copies at one time never make two threads, two rows of one message or a wrong count.
//!
//! What is a draft is decided from `messages.direction` and `states.thread`, never from the `states.draft` flag: a client
//! writes that flag (IMAP `\Draft`).

use ferrobase_data::files::FileRecord;
use ferrobase_data::{Direction as Order, Expr, Nulls, OrderTerm, Row, Scalar, Value, WriteError};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData, PackageFiles};

use crate::folders::{SpecialIds, ensure_special};
use crate::ids::RowIds;
use crate::model::{Direction, SpecialFolder, Verdict};
use crate::quota::quota_of;
use crate::rows::{MAILBOXES, MESSAGES, STATES, THREADS, eq, field, find_all, int, text};
use crate::settings::MailSettings;
use crate::store::parse::{ParsedMessage, cut_chars, thread_key};
use crate::store::pending::PrivateWrite;
use crate::threads::summary_of;
use crate::threads::{Summary, thread_state_again, thread_state_op};

/// One copy of a message: the mailbox that gets it, the address that it came to, and its one state row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyTarget {
    /// The id of the mailbox.
    pub mailbox: String,
    /// The id of the `addresses` row of the first recipient in RCPT order that reached the mailbox; `None` for a copy to
    /// an admin's mailbox for `postmaster@` or `abuse@` with no row (ruling 30).
    pub delivered_to: Option<String>,
    /// The state row of the copy, shared by the members of the mailbox (a draft's row too).
    pub state: StateTarget,
}

/// The state row of one copy. Its `thread` is not given: the store sets it (none for a draft, else the thread of the
/// copy), so the invariant "`thread` is null exactly for a draft" holds on each path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateTarget {
    /// The special folder of the row: `Drafts` for a draft, and only for a draft.
    pub folder: SpecialFolder,
    /// The `seen` flag of the row.
    pub seen: bool,
    /// The `flagged` flag of the row.
    pub flagged: bool,
}

/// What a copy does at the quota of its mailbox (spec 10.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaMode {
    /// The copy is stored also when it puts the mailbox above its quota (inbound SMTP: the RCPT step checked the quota,
    /// and a DATA reply never differs between recipients).
    Grace,
    /// A copy that puts the mailbox above its quota is refused (IMAP APPEND, a Sent copy, a draft).
    Strict,
}

/// The fields of a copy that do not come from the parse.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyMeta {
    /// The id of the new message (the caller makes it, so that `extra` can name it).
    pub id: String,
    /// Received, sent or a draft.
    pub direction: Direction,
    /// The filter result.
    pub verdict: Verdict,
    /// The filter score.
    pub score: f64,
    /// The reason codes of the filters (spec 14).
    pub reasons: Vec<String>,
    /// The auth results (spec 12.4); `None` for `out` and `draft`.
    pub auth: Option<serde_json::Value>,
    /// The MAIL FROM of an inbound message.
    pub envelope_from: Option<String>,
    /// The user who sent an `out` message or wrote a `draft`.
    pub sent_by: Option<String>,
    /// The time of the receipt, in milliseconds (`received_at`; also the `date` of a message with no good `Date`).
    pub received_at: i64,
    /// What the copy does at the quota.
    pub quota: QuotaMode,
}

/// The result of a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyOutcome {
    /// A new index row.
    Stored {
        /// The id of the message (`CopyMeta::id`).
        message: String,
        /// The id of its thread; `None` for a draft (a draft gets a thread when it is sent).
        thread: Option<String>,
    },
    /// A row of the mailbox has the same `message_id` and the same blob hash (a retry): nothing was written.
    Duplicate {
        /// The id of the row that exists.
        message: String,
    },
}

/// Why a copy, a delete or a state change was not written.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The copy puts the mailbox above its quota (`QuotaMode::Strict`).
    #[error("over_quota")]
    OverQuota,
    /// A read or the write failed; `Stale` after the last retry.
    #[error("data")]
    Data(DataError),
    /// The files service failed.
    #[error("files")]
    Files(String),
    /// A state row would hold more than [`crate::store::states::MAX_KEYWORDS`] keywords, or a keyword that is not a name.
    #[error("keywords")]
    Keywords,
    /// `CopyMeta::reasons` has more than [`MAX_REASONS`] codes, or a code that is not 1 to [`MAX_REASON_CHARS`] characters
    /// of `[a-z0-9_]`. Nothing is written.
    #[error("reasons")]
    Reasons,
    /// A draft with no author (`sent_by`), a draft that is not in Drafts, or a copy that is not a draft in Drafts.
    /// Nothing is written.
    #[error("draft")]
    Draft,
}

impl From<DataError> for StoreError {
    fn from(error: DataError) -> StoreError {
        StoreError::Data(error)
    }
}

/// The handles of a store: the data handle (`system()`), the files service, the settings and the source of new row ids.
#[derive(Clone, Copy)]
pub struct Store<'a> {
    /// A `system()` handle: the delivery decided the targets itself (spec 15.1, ruling 12 of the spec).
    pub data: &'a PackageData,
    /// The files service: the hash of the blob of each duplicate candidate.
    pub files: &'a PackageFiles,
    /// The settings: the default quota and the thread window.
    pub settings: &'a MailSettings,
    /// The ids of the new thread, state, folder and `thread_states` rows.
    pub ids: &'a dyn RowIds,
}

impl std::fmt::Debug for Store<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

/// The most retries of a copy after a `Stale` answer (ruling 13); then `Data(Stale)` (`451 4.3.0` upstream).
pub const MAX_RETRIES: usize = 32;

/// The most rows of one `message_id` whose blob hash the duplicate check reads, the newest first (ruling 14).
pub const MAX_DUPLICATE_CANDIDATES: usize = 64;

/// The most reason codes of one message (spec 14).
pub const MAX_REASONS: usize = 16;

/// The most characters of one reason code.
pub const MAX_REASON_CHARS: usize = 64;

/// The `reasons` text of `reasons`: the codes with one space between.
///
/// # Errors
/// `Reasons` for more than [`MAX_REASONS`] codes, and for a code that is not 1 to [`MAX_REASON_CHARS`] characters of
/// `[a-z0-9_]`.
pub fn reasons_text(reasons: &[String]) -> Result<String, StoreError> {
    let good = |code: &String| {
        (1..=MAX_REASON_CHARS).contains(&code.len())
            && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    };
    if reasons.len() > MAX_REASONS || !reasons.iter().all(good) {
        return Err(StoreError::Reasons);
    }
    Ok(reasons.join(" "))
}

/// The most addresses of `threads.participants`, and the most entries of `threads.senders`.
const MAX_PARTICIPANTS: usize = 10;

/// The most characters of the `name` of an entry of `threads.senders` (ruling 17): more than a list row shows, so the
/// cut never shows, and it bounds the row. The stored JSON of the senders is at most about 26 KB: 10 entries, each
/// with an address of at most 998 bytes that JSON can escape to 2 bytes a byte (`"`), a name of at most 100 chars
/// that JSON can escape to 6 bytes a char (control characters as `\u00XX`), and about 25 bytes of keys and quotes.
pub(crate) const MAX_SENDER_NAME_CHARS: usize = 100;

/// The milliseconds of one day.
const DAY_MS: i64 = 86_400_000;

/// The `_version` of a row that a read gave, as the version check of its write. A row with no `_version` is an error:
/// a write with no version check could undo another writer's change (ruling 13), so it is never sent.
///
/// # Errors
/// `Storage` when the row has no integer `_version`.
pub(crate) fn version_of(row: &Row) -> Result<Option<i64>, DataError> {
    match int(row, "_version") {
        Some(version) => Ok(Some(version)),
        None => Err(DataError::Storage("a row that a read gave has no _version".to_string())),
    }
}

/// A text value; `None` is null.
fn opt_text(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |value| Value::Text(value.to_string()))
}

/// A row of `fields`.
pub(crate) fn row_of(fields: Vec<(&str, Value)>) -> Row {
    fields.into_iter().map(|(key, value)| (key.to_string(), value)).collect()
}

/// The order by `name`, the newest first, then by id.
pub(crate) fn newest_first(name: &str) -> [OrderTerm; 2] {
    [
        OrderTerm { field: name.to_string(), direction: Order::Desc, nulls: Nulls::Last },
        OrderTerm { field: "id".to_string(), direction: Order::Desc, nulls: Nulls::Last },
    ]
}

/// The field `name` is at least `value`.
pub(crate) fn at_least(name: &str, value: i64) -> Expr {
    Expr::Gte(field(name), Box::new(Expr::Value(Scalar::Int(value))))
}

/// The filter of the rows that are not drafts.
fn not_draft() -> Expr {
    Expr::Not(Box::new(eq("direction", Direction::Draft.as_str())))
}

/// The filter of the duplicate candidates of a copy: a draft is a duplicate only of a draft (of any author: the drafts
/// of a mailbox are shared), and a copy that is not a draft only of a row that is not a draft. So a draft never hides a
/// received message, and a received copy never answers with the id of a draft.
fn same_kind(draft: bool) -> Expr {
    if draft { eq("direction", Direction::Draft.as_str()) } else { not_draft() }
}

/// The newest message of `mailbox` that is not a draft, with the `message_id` `id`.
fn message_with_id(data: &PackageData, mailbox: &str, id: &str) -> Result<Option<Row>, DataError> {
    let filter = Expr::And(vec![eq("mailbox", mailbox), eq("message_id", id), not_draft()]);
    Ok(data.find(MESSAGES, Some(&filter), &newest_first("received_at"), Some(1))?.into_iter().next())
}

/// The duplicate check (spec 15.2 step 1, ruling 14): a row of the mailbox of the same kind (`kind`, see
/// [`same_kind`]) with the same `message_id` whose blob has the hash of `blob`. It reads at most
/// [`MAX_DUPLICATE_CANDIDATES`] rows, the newest first.
fn duplicate_of(
    store: Store<'_>,
    (mailbox, kind): (&str, Expr),
    message_id: Option<&str>,
    blob: &FileRecord,
) -> Result<Option<String>, StoreError> {
    let Some(message_id) = message_id else { return Ok(None) };
    let filter = Expr::And(vec![eq("mailbox", mailbox), eq("message_id", message_id), kind]);
    let candidates = store.data.find(MESSAGES, Some(&filter), &newest_first("received_at"), Some(MAX_DUPLICATE_CANDIDATES))?;
    for candidate in &candidates {
        let Some(raw) = text(candidate, "raw") else { continue };
        let record = store.files.get(raw).map_err(|error| StoreError::Files(error.code.to_string()))?;
        if record.is_some_and(|record| record.hash == blob.hash) {
            return Ok(text(candidate, "id").map(str::to_string));
        }
    }
    Ok(None)
}

/// Whether `subject` has a reply or forward prefix or a list tag at its front: its thread key is not the whole subject.
pub(crate) fn has_prefix(subject: &str) -> bool {
    let whole = subject.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    thread_key(subject) != whole
}

/// The thread of a new copy (spec 15.2 step 2, ruling 15): the thread of the message of `In-Reply-To`, else of the
/// newest known id of `References`, else (for a subject with a prefix and a key that is not empty) the newest thread of
/// the mailbox with the same key and a `latest_at` in the window; else `None`, a new thread.
fn thread_of(store: Store<'_>, mailbox: &str, parsed: &ParsedMessage, now_ms: i64) -> Result<Option<Row>, DataError> {
    let ids = parsed.in_reply_to.iter().chain(parsed.references.iter().rev());
    for id in ids {
        if let Some(thread) = message_with_id(store.data, mailbox, id)?.as_ref().and_then(|row| text(row, "thread")) {
            return store.data.get(THREADS, thread);
        }
    }
    if parsed.thread_key.is_empty() || !has_prefix(&parsed.subject) {
        return Ok(None);
    }
    let days = i64::try_from(store.settings.thread_subject_days).unwrap_or(i64::MAX);
    let since = now_ms.saturating_sub(days.saturating_mul(DAY_MS));
    let filter = Expr::And(vec![eq("mailbox", mailbox), eq("subject", &parsed.thread_key), at_least("latest_at", since)]);
    Ok(store.data.find(THREADS, Some(&filter), &newest_first("latest_at"), Some(1))?.into_iter().next())
}

/// The participants of a thread: the addresses of `old` (comma separated) and `added`, each one time, at most
/// [`MAX_PARTICIPANTS`].
fn participants<'a>(old: &'a str, added: impl IntoIterator<Item = &'a str>) -> String {
    let mut list: Vec<&str> = Vec::new();
    for address in old.split(", ").chain(added).filter(|address| !address.is_empty()) {
        if list.len() < MAX_PARTICIPANTS && !list.contains(&address) {
            list.push(address);
        }
    }
    list.join(", ")
}

/// The senders of the thread `thread` (ruling 17): the entries of `old` (the stored value: `Value::Json`, or the stored
/// JSON text of a read row; `None` or `Null` is empty), then one entry for each new non-empty address of `added`
/// (address, name), at most [`MAX_PARTICIPANTS`], so the addresses are those of `participants` in the same order. The
/// name of an entry is the first non-empty name that the thread gives for the address, cut to
/// [`MAX_SENDER_NAME_CHARS`]: the first name wins, so a copy never changes a name that a list shows, and a later
/// display name of a sender does not replace it. `""` means that the thread has no name (the client shows the address).
///
/// Only the server writes the field, so a stored value that is not an array of `{address, name}` objects is a bug: the
/// list starts from empty, the event `mail_thread_senders_bad` is logged, and the write still commits (the new value
/// replaces the bad one).
fn senders<'a>(thread: &str, old: Option<&Value>, added: impl IntoIterator<Item = (&'a str, &'a str)>) -> Value {
    let mut list = stored_senders(old).unwrap_or_else(|| {
        tracing::warn!(event = "mail_thread_senders_bad", id = thread, "a stored senders value was not valid; it is written again");
        Vec::new()
    });
    for (address, name) in added {
        add_sender(&mut list, address, name);
    }
    let entries = list.into_iter().map(|(address, name)| serde_json::json!({"address": address, "name": name})).collect();
    Value::Json(serde_json::Value::Array(entries))
}

/// The entries (address, name) of a stored `senders` value, each through [`add_sender`]; `None` when the value is not
/// an array of objects with a text `address` and a text `name`.
fn stored_senders(old: Option<&Value>) -> Option<Vec<(String, String)>> {
    let json = match old {
        None | Some(Value::Null) => return Some(Vec::new()),
        Some(Value::Json(json)) => json.clone(),
        Some(Value::StoredJson(stored)) => stored.value().ok()?,
        Some(_) => return None,
    };
    let mut list = Vec::new();
    for entry in json.as_array()? {
        let address = entry.get("address")?.as_str()?;
        let name = entry.get("name")?.as_str()?;
        add_sender(&mut list, address, name);
    }
    Some(list)
}

/// Adds the sender `address` with `name` to `list`: a new non-empty address while the list has room, or the first
/// non-empty name of an entry that has none.
fn add_sender(list: &mut Vec<(String, String)>, address: &str, name: &str) {
    if address.is_empty() {
        return;
    }
    if let Some((_, known)) = list.iter_mut().find(|(known, _)| known == address) {
        if known.is_empty() {
            *known = cut_chars(name, MAX_SENDER_NAME_CHARS);
        }
    } else if list.len() < MAX_PARTICIPANTS {
        list.push((address.to_string(), cut_chars(name, MAX_SENDER_NAME_CHARS)));
    }
}

/// The id of the special folder `special` of `ids`.
pub(crate) fn special_id(ids: &SpecialIds, special: SpecialFolder) -> &str {
    match special {
        SpecialFolder::Inbox => &ids.inbox,
        SpecialFolder::Sent => &ids.sent,
        SpecialFolder::Drafts => &ids.drafts,
        SpecialFolder::Archive => &ids.archive,
        SpecialFolder::Junk => &ids.junk,
        SpecialFolder::Trash => &ids.trash,
    }
}

/// A JSON value as an SQLite value: a bool is 0 or 1, an array or an object is its JSON text.
fn sql_value(value: &serde_json::Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as Sql;
    match value {
        serde_json::Value::Null => Sql::Null,
        serde_json::Value::Bool(flag) => Sql::Integer(i64::from(*flag)),
        serde_json::Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(int), _) => Sql::Integer(int),
            (None, Some(real)) => Sql::Real(real),
            (None, None) => Sql::Text(number.to_string()),
        },
        serde_json::Value::String(text) => Sql::Text(text.clone()),
        other => Sql::Text(other.to_string()),
    }
}

/// Runs each statement of `extra` in the transaction of the write. Its text is a constant of the caller; each value is
/// bound.
fn run_extra(tx: &rusqlite::Transaction<'_>, extra: &[PrivateWrite]) -> Result<(), WriteError> {
    for write in extra {
        let values: Vec<rusqlite::types::Value> = write.values.iter().map(sql_value).collect();
        tx.execute(write.sql, rusqlite::params_from_iter(values)).map_err(|error| WriteError::Storage(error.to_string()))?;
    }
    Ok(())
}

/// The index row of a copy (spec 9.4).
pub(crate) fn message_row(
    blob: &FileRecord,
    parsed: &ParsedMessage,
    target: &CopyTarget,
    meta: &CopyMeta,
    thread: Option<&str>,
) -> Result<Row, DataError> {
    let parts = serde_json::to_value(&parsed.parts).map_err(|error| DataError::Storage(error.to_string()))?;
    let score = if meta.score.is_finite() { Value::Real(meta.score) } else { Value::Null };
    Ok(row_of(vec![
        ("id", Value::Text(meta.id.clone())),
        ("mailbox", Value::Text(target.mailbox.clone())),
        ("thread", opt_text(thread)),
        ("raw", Value::Text(blob.id.clone())),
        ("size", Value::Int(size_of(blob))),
        ("direction", Value::Text(meta.direction.as_str().to_string())),
        ("message_id", opt_text(parsed.message_id.as_deref())),
        ("in_reply_to", opt_text(parsed.in_reply_to.as_deref())),
        ("reference_ids", Value::Text(parsed.references.join(" "))),
        ("subject", Value::Text(parsed.subject.clone())),
        ("from_name", Value::Text(parsed.from_name.clone())),
        ("from_address", Value::Text(parsed.from_address.clone())),
        ("reply_to", Value::Text(parsed.reply_to.clone())),
        ("to_text", Value::Text(parsed.to_text.clone())),
        ("cc_text", Value::Text(parsed.cc_text.clone())),
        ("date", Value::Int(parsed.date.unwrap_or(meta.received_at))),
        ("received_at", Value::Int(meta.received_at)),
        ("snippet", Value::Text(parsed.snippet.clone())),
        ("has_attachments", Value::Bool(parsed.has_attachments)),
        ("parts", Value::Json(parts)),
        ("auth", meta.auth.clone().map_or(Value::Null, Value::Json)),
        ("verdict", Value::Text(meta.verdict.as_str().to_string())),
        ("score", score),
        // `store_copy` checked the codes before the first try.
        ("reasons", Value::Text(meta.reasons.join(" "))),
        ("envelope_from", opt_text(meta.envelope_from.as_deref())),
        ("delivered_to", opt_text(target.delivered_to.as_deref())),
        ("sent_by", opt_text(meta.sent_by.as_deref())),
        ("body_text", Value::Text(parsed.body_text.clone())),
    ]))
}

/// The size of a blob as a row value (a blob is far below `i64::MAX` bytes).
pub(crate) fn size_of(blob: &FileRecord) -> i64 {
    i64::try_from(blob.size).unwrap_or(i64::MAX)
}

/// The ops of the thread of a copy: an update of `thread` with the version that was read, or the insert of a new
/// thread. Gives the id of the thread.
fn thread_ops(
    store: Store<'_>,
    thread: Option<&Row>,
    parsed: &ParsedMessage,
    target: &CopyTarget,
    meta: &CopyMeta,
) -> Result<(String, DataOp), DataError> {
    let Some(row) = thread else {
        let thread_id = store.ids.new_id()?;
        let row = new_thread_row(&thread_id, &target.mailbox, parsed, meta.received_at);
        return Ok((thread_id, DataOp::Insert { collection: THREADS.to_string(), row }));
    };
    let thread_id = text(row, "id").unwrap_or_default().to_string();
    let set = thread_update(row, parsed, meta.received_at);
    Ok((thread_id.clone(), DataOp::Update { collection: THREADS.to_string(), id: thread_id, set, version: version_of(row)? }))
}

/// The row `id` of a new thread in `mailbox` whose first message is `parsed`, received at `received_at`. The seed makes
/// it too.
pub(crate) fn new_thread_row(id: &str, mailbox: &str, parsed: &ParsedMessage, received_at: i64) -> Row {
    row_of(vec![
        ("id", Value::Text(id.to_string())),
        ("mailbox", Value::Text(mailbox.to_string())),
        ("subject", Value::Text(parsed.thread_key.clone())),
        ("snippet", Value::Text(parsed.snippet.clone())),
        ("latest_at", Value::Int(received_at)),
        ("message_count", Value::Int(1)),
        ("has_attachments", Value::Bool(parsed.has_attachments)),
        ("participants", Value::Text(participants("", [parsed.from_address.as_str()]))),
        ("latest_subject", Value::Text(parsed.subject.clone())),
        ("senders", senders(id, None, [(parsed.from_address.as_str(), parsed.from_name.as_str())])),
    ])
}

/// The fields of the thread row `row` that change when the message `parsed`, received at `received_at`, joins it. The
/// seed uses it too.
pub(crate) fn thread_update(row: &Row, parsed: &ParsedMessage, received_at: i64) -> Row {
    let attachments = parsed.has_attachments || row.get("has_attachments") == Some(&Value::Bool(true));
    let mut set = row_of(vec![
        ("message_count", Value::Int(int(row, "message_count").unwrap_or(0).saturating_add(1))),
        ("has_attachments", Value::Bool(attachments)),
        ("participants", Value::Text(participants(text(row, "participants").unwrap_or_default(), [parsed.from_address.as_str()]))),
        (
            "senders",
            senders(text(row, "id").unwrap_or_default(), row.get("senders"), [(parsed.from_address.as_str(), parsed.from_name.as_str())]),
        ),
    ]);
    // The newest message (ruling 18) sets the snippet and the subject of the list row together.
    if int(row, "latest_at").is_none_or(|latest| received_at >= latest) {
        set.extend(row_of(vec![
            ("latest_at", Value::Int(received_at)),
            ("snippet", Value::Text(parsed.snippet.clone())),
            ("latest_subject", Value::Text(parsed.subject.clone())),
        ]));
    }
    set
}

/// The fields of the one state row of a copy.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StateFields<'a> {
    /// The id of the state row.
    pub(crate) id: &'a str,
    /// The id of the message.
    pub(crate) message: &'a str,
    /// The id of the mailbox of the copy.
    pub(crate) mailbox: &'a str,
    /// The id of the thread of the copy; `None` for a draft, and only for a draft (the draft marker of the row).
    pub(crate) thread: Option<&'a str>,
    /// The id of the folder of the row.
    pub(crate) folder: &'a str,
    /// The time of the receipt.
    pub(crate) received_at: i64,
}

/// The state row of `state` for the copy of `fields`: its `draft` flag is set for a draft (a row with no thread). The
/// seed makes it too.
pub(crate) fn state_row(fields: StateFields<'_>, state: &StateTarget) -> Row {
    row_of(vec![
        ("id", Value::Text(fields.id.to_string())),
        ("message", Value::Text(fields.message.to_string())),
        ("mailbox", Value::Text(fields.mailbox.to_string())),
        ("thread", opt_text(fields.thread)),
        ("folder", Value::Text(fields.folder.to_string())),
        ("seen", Value::Bool(state.seen)),
        ("flagged", Value::Bool(state.flagged)),
        ("draft", Value::Bool(fields.thread.is_none())),
        ("received_at", Value::Int(fields.received_at)),
    ])
}

/// Whether a copy is a draft, after the check that a draft has its author (`sent_by`: who wrote it) and is in Drafts.
///
/// # Errors
/// `Draft` for a draft with no `sent_by`, for a draft that is not in Drafts, and for a copy in Drafts that is not a draft.
fn draft_of(target: &CopyTarget, meta: &CopyMeta) -> Result<bool, StoreError> {
    let draft = meta.direction == Direction::Draft;
    if draft != (target.state.folder == SpecialFolder::Drafts) || (draft && meta.sent_by.is_none()) {
        return Err(StoreError::Draft);
    }
    Ok(draft)
}

/// The answer of one try of a copy or a delete: `None` when the write was `Stale`.
type Tried<T> = Result<Option<T>, StoreError>;

/// The one write of a try: `None` for a `Stale` answer.
fn write_once(data: &PackageData, ops: Vec<DataOp>, extra: &[PrivateWrite]) -> Tried<()> {
    let extra = extra.to_vec();
    match data.batch_also(ops, move |tx| run_extra(tx, &extra).map(Ok::<(), ()>)) {
        Ok(_) => Ok(Some(())),
        Err(DataError::Stale) => Ok(None),
        Err(error) => Err(StoreError::Data(error)),
    }
}

/// The duplicate check of a copy.
#[derive(Debug, Clone, Copy)]
enum Dedupe<'a> {
    /// [`duplicate_of`]: the same `message_id` and the same blob hash (a retry of the same bytes).
    Blob,
    /// [`signed_duplicate_of`]: the dedupe of the inbound path (R-MAIL-2).
    Signed(Signed<'a>),
}

/// The signature of an inbound message for the dedupe of the inbound path (Task 11 carry 2, R-MAIL-2).
#[derive(Debug, Clone, Copy)]
pub struct Signed<'a> {
    /// The signature key ([`crate::auth_results::AuthResults::check_signed`]): the `b=` (base64) of the verified DKIM
    /// signature aligned with the From domain, then `:`, then the SHA-256 (lower-case hex) of the header block. `None`
    /// when the message has none, and then no copy is a duplicate.
    pub dkim_b: Option<&'a str>,
    /// The oldest `received_at` of a row that counts, in milliseconds (7 days before the receipt).
    pub since_ms: i64,
}

/// The dedupe of the inbound path (R-MAIL-2): an inbound row of the mailbox, received at `signed.since_ms` or later,
/// with the same `message_id` and the same `dkim_b`. A message with no `Message-ID` or no signature key has none.
fn signed_duplicate_of(
    data: &PackageData,
    mailbox: &str,
    message_id: Option<&str>,
    signed: Signed<'_>,
) -> Result<Option<String>, DataError> {
    let (Some(message_id), Some(dkim_b)) = (message_id, signed.dkim_b) else { return Ok(None) };
    let filter = Expr::And(vec![
        eq("mailbox", mailbox),
        eq("message_id", message_id),
        eq("direction", Direction::In.as_str()),
        eq("dkim_b", dkim_b),
        at_least("received_at", signed.since_ms),
    ]);
    let found = data.find(MESSAGES, Some(&filter), &newest_first("received_at"), Some(1))?;
    Ok(found.first().and_then(|row| text(row, "id")).map(str::to_string))
}

/// Blocking. The duplicate of each mailbox of `mailboxes` (the dedupe of the inbound path, `signed_duplicate_of`),
/// when each mailbox has one; `None` when a mailbox has none. The inbound path reads it before it stores the blob, so a
/// retry whose copies are all duplicates writes no blob (M1 of the final review). [`store_copies`] reads the dedupe
/// again in its transaction, so a copy stored between the two reads is still found.
///
/// # Errors
/// The read errors of `data`.
pub fn all_duplicates(
    data: &PackageData,
    mailboxes: &[String],
    message_id: Option<&str>,
    signed: Signed<'_>,
) -> Result<Option<Vec<(String, CopyOutcome)>>, DataError> {
    let mut outcomes = Vec::with_capacity(mailboxes.len());
    for mailbox in mailboxes {
        let Some(message) = signed_duplicate_of(data, mailbox, message_id, signed)? else { return Ok(None) };
        outcomes.push((mailbox.clone(), CopyOutcome::Duplicate { message }));
    }
    Ok(Some(outcomes))
}

/// What one copy of a try writes: nothing (a duplicate), or its ops.
enum Planned {
    /// A row exists: nothing is written.
    Duplicate(String),
    /// The ops of the copy, and its outcome after the commit.
    Write(Vec<DataOp>, CopyOutcome),
}

/// One try of a copy: the reads, then the one write.
fn try_copy(
    store: Store<'_>,
    (blob, parsed): (&FileRecord, &ParsedMessage),
    target: &CopyTarget,
    meta: &CopyMeta,
    extra: &[PrivateWrite],
    (folders, draft): (&SpecialIds, bool),
    seam: Seam,
) -> Tried<CopyOutcome> {
    match plan_copy(store, (blob, parsed), target, meta, (folders, draft), seam, Dedupe::Blob)? {
        Planned::Duplicate(message) => Ok(Some(CopyOutcome::Duplicate { message })),
        Planned::Write(ops, outcome) => Ok(write_once(store.data, ops, extra)?.map(|()| outcome)),
    }
}

/// The reads of one copy and the ops of its write (see [`try_copy`]).
fn plan_copy(
    store: Store<'_>,
    (blob, parsed): (&FileRecord, &ParsedMessage),
    target: &CopyTarget,
    meta: &CopyMeta,
    (folders, draft): (&SpecialIds, bool),
    seam: Seam,
    dedupe: Dedupe<'_>,
) -> Result<Planned, StoreError> {
    let mailbox = store.data.get(MAILBOXES, &target.mailbox)?.ok_or(DataError::NotFound)?;
    let message_id = parsed.message_id.as_deref();
    let duplicate = match dedupe {
        Dedupe::Blob => duplicate_of(store, (&target.mailbox, same_kind(draft)), message_id, blob)?,
        Dedupe::Signed(signed) => signed_duplicate_of(store.data, &target.mailbox, message_id, signed)?,
    };
    if let Some(message) = duplicate {
        return Ok(Planned::Duplicate(message));
    }
    let size = size_of(blob);
    let used = int(&mailbox, "used_bytes").unwrap_or(0);
    if meta.quota == QuotaMode::Strict
        && let Some(quota) = quota_of(store.settings, int(&mailbox, "quota_bytes"))
        && u64::try_from(used.saturating_add(size)).unwrap_or(0) > quota
    {
        return Err(StoreError::OverQuota);
    }
    let mut ops = vec![DataOp::Update {
        collection: MAILBOXES.to_string(),
        id: target.mailbox.clone(),
        set: row_of(vec![
            ("used_bytes", Value::Int(used.saturating_add(size))),
            ("message_count", Value::Int(int(&mailbox, "message_count").unwrap_or(0).saturating_add(1))),
        ]),
        version: seam.version(version_of(&mailbox)?),
    }];
    // A draft has no thread until it is sent, so it joins none and is in no summary.
    let thread_id = if draft {
        None
    } else {
        let thread = thread_of(store, &target.mailbox, parsed, meta.received_at)?;
        let (thread_id, thread_op) = thread_ops(store, thread.as_ref(), parsed, target, meta)?;
        ops.push(thread_op);
        Some((thread_id, thread.is_some()))
    };
    let thread = thread_id.as_ref().map(|(id, _)| id.as_str());
    let mut row = message_row(blob, parsed, target, meta, thread)?;
    if let Dedupe::Signed(Signed { dkim_b: Some(dkim_b), .. }) = dedupe {
        row.insert("dkim_b".to_string(), Value::Text(dkim_b.to_string()));
    }
    ops.push(DataOp::Insert { collection: MESSAGES.to_string(), row });
    let state = &target.state;
    let folder = special_id(folders, state.folder);
    let id = store.ids.new_id()?;
    let fields = StateFields { id: &id, message: &meta.id, mailbox: &target.mailbox, thread, folder, received_at: meta.received_at };
    ops.push(DataOp::Insert { collection: STATES.to_string(), row: state_row(fields, state) });
    if let Some((thread, joined)) = &thread_id {
        let mut summary = if *joined { summary_of(store.data, thread, None)? } else { Summary::default() };
        summary.add(state.seen, state.flagged, Some(meta.received_at), folder);
        ops.extend(thread_state_op(store.data, Some(store.ids), (thread, &target.mailbox), &summary)?);
    }
    let thread = thread_id.map(|(id, _)| id);
    Ok(Planned::Write(ops, CopyOutcome::Stored { message: meta.id.clone(), thread }))
}

/// One copy of [`store_copies`]: its blob (its own files row), its target, its fields and its private statements.
#[derive(Debug, Clone)]
pub struct CopyPlan<'a> {
    /// The blob of the copy: the first copy has the record of the put, each other copy a `duplicate` of it.
    pub blob: &'a FileRecord,
    /// The mailbox, the address and the state row.
    pub target: &'a CopyTarget,
    /// The fields that do not come from the parse.
    pub meta: &'a CopyMeta,
    /// The private statements of the copy, run in the same transaction.
    pub extra: Vec<PrivateWrite>,
}

/// Blocking. Stores each copy of one inbound message in ONE `PackageData::batch_also` (Task 11 carry 1): the ops and
/// the private statements of every copy commit together or not at all, so a failed write leaves no copy, and a retry of
/// the same bytes after a `451` stores each copy one time with no dedupe. The duplicate check of each copy is the dedupe
/// of the inbound path (`signed`, R-MAIL-2), not the blob hash. The reads (the mailbox, the dedupe, the thread) are
/// before the write; a `Stale` answer reads all of them again, at most [`MAX_RETRIES`] times. A copy that is a
/// duplicate writes nothing; when each copy is a duplicate there is no write. The special folders of each mailbox are
/// made first when they do not exist (each in its own write: a folder is the same on a retry). The outcomes are in the
/// order of `plans`, by mailbox id.
///
/// `store.data` is a `system()` handle (see [`store_copy`]).
///
/// # Errors
/// As [`store_copy`]; a failure of one copy fails all of them, and none is written.
pub fn store_copies(
    store: Store<'_>,
    parsed: &ParsedMessage,
    plans: &[CopyPlan<'_>],
    signed: Signed<'_>,
) -> Result<Vec<(String, CopyOutcome)>, StoreError> {
    let mut checked = Vec::with_capacity(plans.len());
    for plan in plans {
        reasons_text(&plan.meta.reasons)?;
        let draft = draft_of(plan.target, plan.meta)?;
        checked.push((ensure_special(store.data, store.ids, &plan.target.mailbox)?, draft));
    }
    for _ in 0..=MAX_RETRIES {
        let mut ops = Vec::new();
        let mut extra = Vec::new();
        let mut outcomes = Vec::with_capacity(plans.len());
        for (plan, (folders, draft)) in plans.iter().zip(&checked) {
            let blob_parsed = (plan.blob, parsed);
            let outcome =
                match plan_copy(store, blob_parsed, plan.target, plan.meta, (folders, *draft), Seam::default(), Dedupe::Signed(signed))? {
                    Planned::Duplicate(message) => CopyOutcome::Duplicate { message },
                    Planned::Write(copy_ops, outcome) => {
                        ops.extend(copy_ops);
                        extra.extend(plan.extra.iter().cloned());
                        outcome
                    }
                };
            outcomes.push((plan.target.mailbox.clone(), outcome));
        }
        if ops.is_empty() {
            return Ok(outcomes);
        }
        if write_once(store.data, ops, &extra)?.is_some() {
            return Ok(outcomes);
        }
    }
    tracing::warn!(event = "mail_store_stale", "the copies of a delivery lost each retry to other writers of their mailboxes");
    Err(StoreError::Data(DataError::Stale))
}

/// Blocking. Stores one copy of a message in one `batch_also` (ruling 39); the duplicate check (at most 64 candidates,
/// ruling 14), the thread lookup and the mailbox read are inside the retry loop (at most 32 retries, ruling 13). `extra`
/// commits in the same transaction (ruling 40). A `Duplicate` writes none of them. A `Stored` copy has the id `meta.id`;
/// a `Duplicate` gives the id of the row that exists. The first copy uses `blob`; each other copy of the same bytes
/// calls `duplicate(blob)` first (the caller does). The special folders of the mailbox are made first when they do not
/// exist. A blob whose copy did not commit stays unattached, and the files trim removes it.
///
/// `store.data` is a `system()` handle: the routing of the package decided the targets from the addresses table, so no
/// user rule applies to the delivery (spec 15.1, ruling 12 of the spec).
///
/// # Errors
/// `OverQuota` for a `Strict` copy above the quota (nothing is written); `Data(Stale)` after the last retry; `Data` for
/// each other read or write error (`NotFound` for no mailbox); `Files` when the files service fails; `Reasons` for bad
/// reason codes (nothing is written).
pub fn store_copy(
    store: Store<'_>,
    blob: &FileRecord,
    parsed: &ParsedMessage,
    target: &CopyTarget,
    meta: &CopyMeta,
    extra: &[PrivateWrite],
) -> Result<CopyOutcome, StoreError> {
    copy_with_tries(store, (blob, parsed), target, meta, extra, |_| Ok(Seam::default()))
}

/// The test seam of one try (feature `test-support`). Without the feature it has no field and changes nothing, so a
/// release build has no seam.
#[derive(Debug, Clone, Copy, Default)]
struct Seam {
    /// The write of the try uses a `_version` that no row has, so the database answers `Stale`.
    #[cfg(feature = "test-support")]
    stale: bool,
}

impl Seam {
    /// The version of the mailbox write of the try.
    #[cfg(feature = "test-support")]
    fn version(self, version: Option<i64>) -> Option<i64> {
        version.map(|version| if self.stale { version.saturating_add(1_000_000) } else { version })
    }

    /// The version of the mailbox write of the try: the version that was read.
    #[cfg(not(feature = "test-support"))]
    fn version(self, version: Option<i64>) -> Option<i64> {
        let Seam {} = self;
        version
    }
}

/// The retry loop of [`store_copy`]: `seam` gives the seam of each try, by its number (0 for the first), before the reads
/// of the try.
fn copy_with_tries(
    store: Store<'_>,
    (blob, parsed): (&FileRecord, &ParsedMessage),
    target: &CopyTarget,
    meta: &CopyMeta,
    extra: &[PrivateWrite],
    mut seam: impl FnMut(usize) -> Result<Seam, StoreError>,
) -> Result<CopyOutcome, StoreError> {
    reasons_text(&meta.reasons)?;
    let draft = draft_of(target, meta)?;
    let folders = ensure_special(store.data, store.ids, &target.mailbox)?;
    for number in 0..=MAX_RETRIES {
        let seam = seam(number)?;
        if let Some(outcome) = try_copy(store, (blob, parsed), target, meta, extra, (&folders, draft), seam)? {
            return Ok(outcome);
        }
    }
    tracing::warn!(event = "mail_store_stale", id = meta.id.as_str(), "a copy lost each retry to other writers of its mailbox");
    Err(StoreError::Data(DataError::Stale))
}

/// [`store_copy`] with a test seam on each try (feature `test-support`): `hook` gets the number of the try (0 for the
/// first) before the reads of that try, so it can write rows that the try then reads. `Ok(true)` makes the `_version` of
/// the mailbox in that try's write wrong, so the database answers `Stale`; `Ok(false)` changes nothing; an error ends the
/// copy with that error.
///
/// # Errors
/// As [`store_copy`], and each error of `hook`.
#[cfg(feature = "test-support")]
pub fn store_copy_with_hook(
    store: Store<'_>,
    (blob, parsed): (&FileRecord, &ParsedMessage),
    target: &CopyTarget,
    meta: &CopyMeta,
    extra: &[PrivateWrite],
    hook: &mut dyn FnMut(usize) -> Result<bool, StoreError>,
) -> Result<CopyOutcome, StoreError> {
    copy_with_tries(store, (blob, parsed), target, meta, extra, |number| Ok(Seam { stale: hook(number)? }))
}

/// One try of a delete: the reads, then `between` (the test seam; production gives a no-op), then the one write. The
/// delete op carries the `_version` of the read, so a change after the read gives `Stale`. It gives the thread that the
/// delete keeps (a thread with other messages), or `None` (a draft, or the last message of its thread).
fn try_delete(data: &PackageData, message: &str, between: &mut dyn FnMut() -> Result<(), StoreError>) -> Tried<Option<String>> {
    let row = data.get(MESSAGES, message)?.ok_or(DataError::NotFound)?;
    let mailbox_id = text(&row, "mailbox").unwrap_or_default().to_string();
    let mailbox = data.get(MAILBOXES, &mailbox_id)?.ok_or(DataError::NotFound)?;
    let size = int(&row, "size").unwrap_or(0);
    let mut ops = vec![
        DataOp::Delete { collection: MESSAGES.to_string(), id: message.to_string(), version: version_of(&row)? },
        DataOp::Update {
            collection: MAILBOXES.to_string(),
            id: mailbox_id.clone(),
            set: row_of(vec![
                ("used_bytes", Value::Int(int(&mailbox, "used_bytes").unwrap_or(0).saturating_sub(size).max(0))),
                ("message_count", Value::Int(int(&mailbox, "message_count").unwrap_or(0).saturating_sub(1).max(0))),
            ]),
            version: version_of(&mailbox)?,
        },
    ];
    // A draft has no thread and no summary: the row and the counters are all.
    let kept = match text(&row, "thread") {
        Some(thread_id) => thread_ops_of_delete(data, message, (thread_id, &mailbox_id), &mut ops)?,
        None => None,
    };
    between()?;
    Ok(write_once(data, ops, &[])?.map(|()| kept))
}

/// The writes of a delete of `message` for its thread `thread_id` in `mailbox_id`, added to `ops`: the update of the
/// thread and of its `thread_states` row, or the delete of the thread when `message` is its last message. It gives the
/// thread when the delete keeps it.
fn thread_ops_of_delete(
    data: &PackageData,
    message: &str,
    (thread_id, mailbox_id): (&str, &str),
    ops: &mut Vec<DataOp>,
) -> Result<Option<String>, StoreError> {
    let thread_id = thread_id.to_string();
    let thread = data.get(THREADS, &thread_id)?.ok_or(DataError::NotFound)?;
    // A delete can remove the newest message, so `latest_at`, `snippet`, `latest_subject`, `has_attachments`,
    // `participants` and `senders` cannot go down step by step as the counts do: they are computed again from the
    // messages that stay. Those are sorted by (`received_at`, `id`) ascending, so the newest is the last one and both
    // lists of senders have the order of receipt (lane mail-gaps, ruling 18). This reads the whole thread (with
    // `body_text`); a very large thread costs more, which is accepted (Task 7 fix round 1).
    let mut rest = find_all(data, MESSAGES, eq("thread", &thread_id))?;
    rest.retain(|other| text(other, "id") != Some(message));
    rest.sort_by(|a, b| (int(a, "received_at"), text(a, "id")).cmp(&(int(b, "received_at"), text(b, "id"))));
    // The last message of a thread deletes the thread; its `thread_states` rows go with it (cascade).
    let Some(newest) = rest.last() else {
        ops.push(DataOp::Delete { collection: THREADS.to_string(), id: thread_id, version: version_of(&thread)? });
        return Ok(None);
    };
    let sent_by = rest.iter().filter_map(|other| Some((text(other, "from_address")?, text(other, "from_name").unwrap_or_default())));
    ops.push(DataOp::Update {
        collection: THREADS.to_string(),
        id: thread_id.clone(),
        set: row_of(vec![
            ("message_count", Value::Int(i64::try_from(rest.len()).unwrap_or(i64::MAX))),
            ("latest_at", int(newest, "received_at").map_or(Value::Null, Value::Int)),
            ("snippet", opt_text(text(newest, "snippet"))),
            ("latest_subject", opt_text(text(newest, "subject"))),
            ("has_attachments", Value::Bool(rest.iter().any(|other| other.get("has_attachments") == Some(&Value::Bool(true))))),
            ("participants", Value::Text(participants("", rest.iter().filter_map(|other| text(other, "from_address"))))),
            ("senders", senders(&thread_id, None, sent_by)),
        ]),
        version: version_of(&thread)?,
    });
    let summary = summary_of(data, &thread_id, Some(message))?;
    ops.extend(thread_state_op(data, None, (&thread_id, mailbox_id), &summary)?);
    Ok(Some(thread_id))
}

/// Blocking. Deletes the index row `message` for each member of its mailbox (the state is shared); in the same batch its
/// state row goes (cascade), the counters of its mailbox and its thread go down (each with the `_version` that was read),
/// so the quota is free at once, and the one `thread_states` row of its thread is computed again. The last message of a
/// thread deletes the thread. A draft has no thread: only the row and the counters change. Every state delete computes
/// its summary in the same transaction: the thread task of the follower ignores a state delete, so the summary write here
/// is the only one. After the commit, the summary of a thread that stays is computed again from the committed state
/// rows, so a state change that committed during the delete is not lost. The blob is not deleted: the delete frees the `raw` and `html` files,
/// and the files trim removes a blob that no row names (ruling 31). A `Stale` answer reads again, at most
/// [`MAX_RETRIES`] times.
///
/// `data` is a `system()` handle: only the server deletes a message (spec 9.1). Each caller is a user's action (an
/// expunge, a draft replace), so `actor` is the id of that user: each write of the delete records it in the audit log
/// (`with_actor`), never `system`, and keeps the authority of `data`. The caller must check, before the call, that the
/// user is a writer of the mailbox of the message (`writer(mailbox)`; a draft is shared by the members of its mailbox,
/// so its author is not a term) (S5-S7 review, item 1).
///
/// # Errors
/// `Data(NotFound)` for no row; `Data(Stale)` after the last retry; `Data(UnknownActor)` when `actor` is not an enabled
/// user (nothing is deleted); `Data` for each other read or write error.
pub fn delete_message(data: &PackageData, message: &str, actor: &str) -> Result<(), StoreError> {
    delete_checked(&data.with_actor(actor), message, &mut |_| Ok(()))
}

/// [`delete_message`] with a test seam (feature `test-support`): `hook` gets the number of the try (0 for the first)
/// after the reads of that try and before its write, so it can change rows that the try read.
///
/// # Errors
/// As [`delete_message`], and each error of `hook`.
#[cfg(feature = "test-support")]
pub fn delete_message_with_hook(
    data: &PackageData,
    message: &str,
    actor: &str,
    hook: &mut dyn FnMut(usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    delete_checked(&data.with_actor(actor), message, hook)
}

/// [`delete_message`]: `between` is the test seam of each try, by its number.
fn delete_checked(data: &PackageData, message: &str, between: &mut dyn FnMut(usize) -> Result<(), StoreError>) -> Result<(), StoreError> {
    for number in 0..=MAX_RETRIES {
        let Some(kept) = try_delete(data, message, &mut || between(number))? else { continue };
        // The core gives the write no read of a collection in its transaction (the `also` step reaches private tables
        // only), so the summary of the write can miss a state change that committed after its reads. The thread task of
        // the follower also handles that change: when it writes the summary before the delete commits, the delete gets
        // `Stale` and reads again; when it reads after the commit, it reads the committed rows; after a stop or a
        // `Lagged` batch, it resumes or does a full pass. This compute from the committed rows is a second guard: it
        // closes the window while the thread task is behind.
        if let Some(thread) = kept
            && let Err(error) = thread_state_again(data, &thread)
        {
            // The delete has committed: the error does not undo it. The summary stays as the delete wrote it until the
            // next change of a state row of the thread.
            tracing::warn!(event = "mail_delete_summary_failed", code = %error, id = thread.as_str(), "the summary after a delete was not computed again");
        }
        return Ok(());
    }
    tracing::warn!(event = "mail_delete_stale", id = message, "a delete lost each retry to other writers of its mailbox");
    Err(StoreError::Data(DataError::Stale))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read row with no `_version` gives an error, never a write with no version check; the twin with a version gives it.
    #[test]
    fn a_row_with_no_version_is_an_error() {
        let no_version = row_of(vec![("id", Value::Text("x".into()))]);
        assert!(matches!(version_of(&no_version), Err(DataError::Storage(_))));
        let text_version = row_of(vec![("_version", Value::Text("3".into()))]);
        assert!(matches!(version_of(&text_version), Err(DataError::Storage(_))), "a version that is not an integer");
        let with_version = row_of(vec![("_version", Value::Int(3))]);
        assert_eq!(version_of(&with_version), Ok(Some(3)));
    }
}
