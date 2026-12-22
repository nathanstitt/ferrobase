//! The copies of one message (spec 15.2, 15.4): the target of each copy, and the store of a copy in one transaction.
//!
//! A copy is one `PackageData::batch_also` of `system()` (ruling 39): the index row, the mailbox counters with the
//! `_version` that was read, the state rows, the thread row, the `thread_states` rows of the touched users, and the
//! private statements `extra` of the caller (ruling 40). The duplicate check, the thread lookup and the mailbox read are
//! inside the retry loop (ruling 13): a `Stale` answer reads all of them again, so two copies at one time never make two
//! threads, two rows of one message or a wrong count.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::files::FileRecord;
use ferrobase_data::{Direction as Order, Expr, Nulls, OrderTerm, Row, Scalar, Value, WriteError};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData, PackageFiles};

use crate::folders::{SpecialIds, ensure_special};
use crate::ids::RowIds;
use crate::model::{Direction, SpecialFolder, Verdict};
use crate::quota::quota_of;
use crate::rows::{FOLDERS, MAILBOXES, MESSAGES, STATES, THREAD_STATES, THREADS, eq, field, find_all, find_in, int, text};
use crate::settings::MailSettings;
use crate::store::parse::{ParsedMessage, thread_key};
use crate::store::pending::PrivateWrite;

/// One copy of a message: the mailbox that gets it, the address that it came to, and the state row of each member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyTarget {
    /// The id of the mailbox.
    pub mailbox: String,
    /// The id of the `addresses` row of the first recipient in RCPT order that reached the mailbox; `None` for a copy to
    /// an admin's mailbox for `postmaster@` or `abuse@` with no row (ruling 30).
    pub delivered_to: Option<String>,
    /// The state row of each user of the mailbox, one for each user.
    pub users: Vec<StateTarget>,
}

/// The state row of one user for one copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateTarget {
    /// The id of the user.
    pub user: String,
    /// The special folder of the row.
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
        /// The id of its thread.
        thread: String,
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
fn reasons_text(reasons: &[String]) -> Result<String, StoreError> {
    let good = |code: &String| {
        (1..=MAX_REASON_CHARS).contains(&code.len())
            && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    };
    if reasons.len() > MAX_REASONS || !reasons.iter().all(good) {
        return Err(StoreError::Reasons);
    }
    Ok(reasons.join(" "))
}

/// The most addresses of `threads.participants`.
const MAX_PARTICIPANTS: usize = 10;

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

/// The newest message of `mailbox` with the `message_id` `id`.
fn message_with_id(data: &PackageData, mailbox: &str, id: &str) -> Result<Option<Row>, DataError> {
    let filter = Expr::And(vec![eq("mailbox", mailbox), eq("message_id", id)]);
    Ok(data.find(MESSAGES, Some(&filter), &newest_first("received_at"), Some(1))?.into_iter().next())
}

/// The duplicate check (spec 15.2 step 1, ruling 14): a row of the mailbox with the same `message_id` whose blob has the
/// hash of `blob`. It reads at most [`MAX_DUPLICATE_CANDIDATES`] rows, the newest first.
fn duplicate_of(store: Store<'_>, mailbox: &str, message_id: Option<&str>, blob: &FileRecord) -> Result<Option<String>, StoreError> {
    let Some(message_id) = message_id else { return Ok(None) };
    let filter = Expr::And(vec![eq("mailbox", mailbox), eq("message_id", message_id)]);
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
fn has_prefix(subject: &str) -> bool {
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

/// The summary of the state rows of one user in one thread (spec 15.4).
#[derive(Debug, Default)]
struct Summary {
    unread: i64,
    total: i64,
    flagged: i64,
    latest_at: Option<i64>,
    /// The ids of the folders that hold the rows.
    folders: BTreeSet<String>,
}

impl Summary {
    /// Adds one state row: its flags, its time and the id of its folder.
    fn add(&mut self, seen: bool, flagged: bool, received_at: Option<i64>, folder: &str) {
        self.total += 1;
        self.unread += i64::from(!seen);
        self.flagged += i64::from(flagged);
        self.latest_at = self.latest_at.max(received_at);
        self.folders.insert(folder.to_string());
    }

    /// Adds a stored state row.
    fn add_row(&mut self, state: &Row) {
        let flag = |name: &str| state.get(name) == Some(&Value::Bool(true));
        self.add(flag("seen"), flag("flagged"), int(state, "received_at"), text(state, "folder").unwrap_or_default());
    }

    /// The fields of the `thread_states` row: `folders` names the special folders that hold the rows, in the order of
    /// the spec; a folder that is not special adds no name.
    fn fields(&self, specials: &BTreeMap<String, SpecialFolder>) -> Row {
        let held: BTreeSet<&str> = self.folders.iter().filter_map(|id| specials.get(id)).map(|special| special.as_str()).collect();
        let folders: Vec<&str> = SpecialFolder::ALL.iter().map(|special| special.as_str()).filter(|name| held.contains(name)).collect();
        row_of(vec![
            ("unread", Value::Int(self.unread)),
            ("total", Value::Int(self.total)),
            ("flagged", Value::Int(self.flagged)),
            ("latest_at", self.latest_at.map_or(Value::Null, Value::Int)),
            ("folders", Value::Text(folders.join(" "))),
        ])
    }
}

/// The special of each folder of `ids` that is special.
fn specials_of(data: &PackageData, ids: &BTreeSet<String>) -> Result<BTreeMap<String, SpecialFolder>, DataError> {
    let ids: Vec<String> = ids.iter().cloned().collect();
    Ok(find_in(data, FOLDERS, "id", &ids)?
        .iter()
        .filter_map(|row| Some((text(row, "id")?.to_string(), text(row, "special").and_then(SpecialFolder::parse)?)))
        .collect())
}

/// The write of the `thread_states` row of `user` in `thread`: an update with the version that was read, an insert of a
/// new row with an id of `ids`, or (with no state row left) a delete. With no `ids` no row is inserted.
fn thread_state_op(
    data: &PackageData,
    ids: Option<&dyn RowIds>,
    (thread, user, mailbox): (&str, &str, &str),
    summary: &Summary,
) -> Result<Option<DataOp>, DataError> {
    let stored = find_all(data, THREAD_STATES, Expr::And(vec![eq("thread", thread), eq("user", user)]))?.into_iter().next();
    let specials = specials_of(data, &summary.folders)?;
    let collection = THREAD_STATES.to_string();
    Ok(match (stored, summary.total, ids) {
        (Some(row), 0, _) => {
            Some(DataOp::Delete { collection, id: text(&row, "id").unwrap_or_default().to_string(), version: version_of(&row)? })
        }
        (Some(row), _, _) => Some(DataOp::Update {
            collection,
            id: text(&row, "id").unwrap_or_default().to_string(),
            set: summary.fields(&specials),
            version: version_of(&row)?,
        }),
        (None, 0, _) | (None, _, None) => None,
        (None, _, Some(ids)) => {
            let mut row = summary.fields(&specials);
            row.extend(row_of(vec![
                ("id", Value::Text(ids.new_id()?)),
                ("thread", Value::Text(thread.to_string())),
                ("user", Value::Text(user.to_string())),
                ("mailbox", Value::Text(mailbox.to_string())),
            ]));
            Some(DataOp::Insert { collection, row })
        }
    })
}

/// The id of the special folder `special` of `ids`.
fn special_id(ids: &SpecialIds, special: SpecialFolder) -> &str {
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
fn message_row(blob: &FileRecord, parsed: &ParsedMessage, target: &CopyTarget, meta: &CopyMeta, thread: &str) -> Result<Row, DataError> {
    let parts = serde_json::to_value(&parsed.parts).map_err(|error| DataError::Storage(error.to_string()))?;
    let score = if meta.score.is_finite() { Value::Real(meta.score) } else { Value::Null };
    Ok(row_of(vec![
        ("id", Value::Text(meta.id.clone())),
        ("mailbox", Value::Text(target.mailbox.clone())),
        ("thread", Value::Text(thread.to_string())),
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
fn size_of(blob: &FileRecord) -> i64 {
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
        let row = row_of(vec![
            ("id", Value::Text(thread_id.clone())),
            ("mailbox", Value::Text(target.mailbox.clone())),
            ("subject", Value::Text(parsed.thread_key.clone())),
            ("snippet", Value::Text(parsed.snippet.clone())),
            ("latest_at", Value::Int(meta.received_at)),
            ("message_count", Value::Int(1)),
            ("has_attachments", Value::Bool(parsed.has_attachments)),
            ("participants", Value::Text(participants("", [parsed.from_address.as_str()]))),
        ]);
        return Ok((thread_id, DataOp::Insert { collection: THREADS.to_string(), row }));
    };
    let thread_id = text(row, "id").unwrap_or_default().to_string();
    let attachments = parsed.has_attachments || row.get("has_attachments") == Some(&Value::Bool(true));
    let mut set = row_of(vec![
        ("message_count", Value::Int(int(row, "message_count").unwrap_or(0).saturating_add(1))),
        ("has_attachments", Value::Bool(attachments)),
        ("participants", Value::Text(participants(text(row, "participants").unwrap_or_default(), [parsed.from_address.as_str()]))),
    ]);
    if int(row, "latest_at").is_none_or(|latest| meta.received_at >= latest) {
        set.extend(row_of(vec![("latest_at", Value::Int(meta.received_at)), ("snippet", Value::Text(parsed.snippet.clone()))]));
    }
    Ok((thread_id.clone(), DataOp::Update { collection: THREADS.to_string(), id: thread_id, set, version: version_of(row)? }))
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

/// One try of a copy: the reads, then the one write.
fn try_copy(
    store: Store<'_>,
    (blob, parsed): (&FileRecord, &ParsedMessage),
    target: &CopyTarget,
    meta: &CopyMeta,
    extra: &[PrivateWrite],
    folders: &BTreeMap<String, SpecialIds>,
    seam: Seam,
) -> Tried<CopyOutcome> {
    let mailbox = store.data.get(MAILBOXES, &target.mailbox)?.ok_or(DataError::NotFound)?;
    if let Some(message) = duplicate_of(store, &target.mailbox, parsed.message_id.as_deref(), blob)? {
        return Ok(Some(CopyOutcome::Duplicate { message }));
    }
    let size = size_of(blob);
    let used = int(&mailbox, "used_bytes").unwrap_or(0);
    if meta.quota == QuotaMode::Strict
        && let Some(quota) = quota_of(store.settings, int(&mailbox, "quota_bytes"))
        && u64::try_from(used.saturating_add(size)).unwrap_or(0) > quota
    {
        return Err(StoreError::OverQuota);
    }
    let thread = thread_of(store, &target.mailbox, parsed, meta.received_at)?;
    let mut ops = vec![DataOp::Update {
        collection: MAILBOXES.to_string(),
        id: target.mailbox.clone(),
        set: row_of(vec![
            ("used_bytes", Value::Int(used.saturating_add(size))),
            ("message_count", Value::Int(int(&mailbox, "message_count").unwrap_or(0).saturating_add(1))),
        ]),
        version: seam.version(version_of(&mailbox)?),
    }];
    let (thread_id, thread_op) = thread_ops(store, thread.as_ref(), parsed, target, meta)?;
    ops.push(thread_op);
    ops.push(DataOp::Insert { collection: MESSAGES.to_string(), row: message_row(blob, parsed, target, meta, &thread_id)? });
    for state in &target.users {
        let Some(ids) = folders.get(&state.user) else { continue };
        let folder = special_id(ids, state.folder);
        ops.push(DataOp::Insert {
            collection: STATES.to_string(),
            row: row_of(vec![
                ("id", Value::Text(store.ids.new_id()?)),
                ("message", Value::Text(meta.id.clone())),
                ("user", Value::Text(state.user.clone())),
                ("mailbox", Value::Text(target.mailbox.clone())),
                ("thread", Value::Text(thread_id.clone())),
                ("folder", Value::Text(folder.to_string())),
                ("user_mailbox", Value::Text(format!("{}:{}", state.user, target.mailbox))),
                ("seen", Value::Bool(state.seen)),
                ("flagged", Value::Bool(state.flagged)),
                ("received_at", Value::Int(meta.received_at)),
            ]),
        });
        let mut summary = Summary::default();
        if thread.is_some() {
            for stored in find_all(store.data, STATES, Expr::And(vec![eq("user", &state.user), eq("thread", &thread_id)]))? {
                summary.add_row(&stored);
            }
        }
        summary.add(state.seen, state.flagged, Some(meta.received_at), folder);
        ops.extend(thread_state_op(store.data, Some(store.ids), (&thread_id, &state.user, &target.mailbox), &summary)?);
    }
    Ok(write_once(store.data, ops, extra)?.map(|()| CopyOutcome::Stored { message: meta.id.clone(), thread: thread_id }))
}

/// Blocking. Stores one copy of a message in one `batch_also` (ruling 39); the duplicate check (at most 64 candidates,
/// ruling 14), the thread lookup and the mailbox read are inside the retry loop (at most 32 retries, ruling 13). `extra`
/// commits in the same transaction (ruling 40). A `Duplicate` writes none of them. A `Stored` copy has the id `meta.id`;
/// a `Duplicate` gives the id of the row that exists. The first copy uses `blob`; each other copy of the same bytes
/// calls `duplicate(blob)` first (the caller does). The special folders of each user are made first when they do not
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
    let mut folders = BTreeMap::new();
    for state in &target.users {
        folders.insert(state.user.clone(), ensure_special(store.data, store.ids, &state.user, &target.mailbox)?);
    }
    for number in 0..=MAX_RETRIES {
        let seam = seam(number)?;
        if let Some(outcome) = try_copy(store, (blob, parsed), target, meta, extra, &folders, seam)? {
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

/// One try of a delete: the reads, then the one write.
fn try_delete(data: &PackageData, message: &str) -> Tried<()> {
    let row = data.get(MESSAGES, message)?.ok_or(DataError::NotFound)?;
    let mailbox_id = text(&row, "mailbox").unwrap_or_default().to_string();
    let thread_id = text(&row, "thread").unwrap_or_default().to_string();
    let mailbox = data.get(MAILBOXES, &mailbox_id)?.ok_or(DataError::NotFound)?;
    let thread = data.get(THREADS, &thread_id)?.ok_or(DataError::NotFound)?;
    let users: BTreeSet<String> =
        find_all(data, STATES, eq("message", message))?.iter().filter_map(|state| text(state, "user")).map(str::to_string).collect();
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
    // A delete can remove the newest message, so `latest_at`, `snippet`, `has_attachments` and `participants` cannot go
    // down step by step as the counts do: they are computed again from the messages that stay. This reads the whole
    // thread (with `body_text`); a very large thread costs more, which is accepted (Task 7 fix round 1).
    let mut rest = find_all(data, MESSAGES, eq("thread", &thread_id))?;
    rest.retain(|other| text(other, "id") != Some(message));
    // The last message of a thread deletes the thread; its `thread_states` rows go with it (cascade).
    let Some(newest) = rest.iter().max_by_key(|other| (int(other, "received_at"), text(other, "id").map(str::to_string))) else {
        ops.push(DataOp::Delete { collection: THREADS.to_string(), id: thread_id, version: version_of(&thread)? });
        return write_once(data, ops, &[]);
    };
    ops.push(DataOp::Update {
        collection: THREADS.to_string(),
        id: thread_id.clone(),
        set: row_of(vec![
            ("message_count", Value::Int(i64::try_from(rest.len()).unwrap_or(i64::MAX))),
            ("latest_at", int(newest, "received_at").map_or(Value::Null, Value::Int)),
            ("snippet", opt_text(text(newest, "snippet"))),
            ("has_attachments", Value::Bool(rest.iter().any(|other| other.get("has_attachments") == Some(&Value::Bool(true))))),
            ("participants", Value::Text(participants("", rest.iter().filter_map(|other| text(other, "from_address"))))),
        ]),
        version: version_of(&thread)?,
    });
    for user in &users {
        let mut summary = Summary::default();
        for state in find_all(data, STATES, Expr::And(vec![eq("user", user), eq("thread", &thread_id)]))? {
            if text(&state, "message") != Some(message) {
                summary.add_row(&state);
            }
        }
        ops.extend(thread_state_op(data, None, (&thread_id, user, &mailbox_id), &summary)?);
    }
    write_once(data, ops, &[])
}

/// Blocking. Deletes the index row `message`; in the same batch its states go (cascade), the counters of its mailbox and
/// its thread go down (each with the `_version` that was read), and the `thread_states` of its users are computed again.
/// The last message of a thread deletes the thread. The blob is not deleted: the delete frees the `raw` and `html` files,
/// and the files trim removes a blob that no row names (ruling 31). A `Stale` answer reads again, at most
/// [`MAX_RETRIES`] times.
///
/// `data` is a `system()` handle: only the server deletes a message (spec 9.1); the caller checked the user's right to
/// the delete (an expunge, a draft replace) before the call.
///
/// # Errors
/// `Data(NotFound)` for no row; `Data(Stale)` after the last retry; `Data` for each other read or write error.
pub fn delete_message(data: &PackageData, message: &str) -> Result<(), StoreError> {
    for _ in 0..=MAX_RETRIES {
        if try_delete(data, message)?.is_some() {
            return Ok(());
        }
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
