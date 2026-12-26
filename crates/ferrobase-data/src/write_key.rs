//! Write keys: the client's name for one write, so that a write sent again applies once (spec section 9).
use sha2::{Digest, Sha256};

use crate::{
    authority::Authority,
    database::Op,
    jobs::NewJob,
    kv::KvOp,
    raw_sql::SqlValue,
    scalar::{Row, User, Value},
};

/// The fewest bytes of a write key.
const MIN_LENGTH: usize = 16;

/// The most bytes of a write key.
const MAX_LENGTH: usize = 64;

/// A write key: 16 to 64 characters of `[A-Za-z0-9_-]`. The client makes it, one for each write.
/// Its `Debug` text shows no part of it, because a key must not reach a log.
#[derive(Clone, PartialEq, Eq)]
pub struct WriteKey(String);

impl std::fmt::Debug for WriteKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WriteKey(..)")
    }
}

/// Why a text is not a write key. Neither case holds the text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum WriteKeyError {
    /// The key has fewer than 16 or more than 64 bytes.
    #[error("a write key has 16 to 64 characters, not {length}")]
    Length {
        /// The length of the text, in bytes.
        length: usize,
    },
    /// A character is not one of `[A-Za-z0-9_-]`.
    #[error("a write key has only the characters A-Z, a-z, 0-9, \"_\" and \"-\"; the character at position {position} is another one")]
    Character {
        /// The index of the first character that does not fit, counted in characters from 0.
        position: usize,
    },
}

impl WriteKey {
    /// Checks the text: first its length, then its characters.
    ///
    /// # Errors
    ///
    /// `WriteKeyError::Length` for a text of fewer than 16 or more than 64 bytes;
    /// `WriteKeyError::Character` for a character outside `[A-Za-z0-9_-]`.
    pub fn parse(text: &str) -> Result<WriteKey, WriteKeyError> {
        if !(MIN_LENGTH..=MAX_LENGTH).contains(&text.len()) {
            return Err(WriteKeyError::Length { length: text.len() });
        }
        if let Some(position) = text.chars().position(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
            return Err(WriteKeyError::Character { position });
        }
        Ok(WriteKey(text.to_owned()))
    }

    /// The text of the key.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The key of one write of a job run (spec sections 10.4 and 11.4): the job id and the write's order number in the
/// run, or a key that the job gave. A run again of the job gets the stored answer of each write that committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobWriteKey {
    /// The write with the order number `number` of a run of the job `job`.
    Order {
        /// The id of the job (`_jobs.id`).
        job: String,
        /// The order number of the write in the run, from 0.
        number: u32,
    },
    /// A write with a key that the job gave.
    Own {
        /// The id of the job (`_jobs.id`).
        job: String,
        /// The key that the job gave.
        key: WriteKey,
    },
    /// The write with the order number `number` that replaces the key stored there, in its own commit: the write of a
    /// divergence (spec 11.4), so that the key matches the last run that committed. `written` is the hash that the new
    /// key stores for a record write or an event write (a transaction computes its own).
    Replace {
        /// The id of the job (`_jobs.id`).
        job: String,
        /// The order number of the write in the run, from 0.
        number: u32,
        /// The hash of what the code sent.
        written: PayloadHash,
        /// The `(collection, id)` of each create of the write whose id the server made, in order: the key stores them,
        /// and a run again takes them at this place (`Database::stored_job_ids`).
        ids: Vec<(String, String)>,
        /// In a diverged run: the commit also removes the stale keys of the job above the place of the divergence.
        cut: Option<Cut>,
    },
}

/// The stale keys that a commit of a diverged run removes (spec 11.4): the keys of the job at the places above `place`
/// that an earlier run stored, which are those with no number above `since`. Their `created` moves into the key of the
/// commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    /// The place of the divergence.
    pub place: u32,
    /// The number of the last commit before the run wrote at a place.
    pub since: u64,
}

/// The stored key of the place `number` of the job `job`. It is text in the order of the numbers, not a hash, so that the
/// keys of the places of a job are one range. An own key is a hash, so it is not in a range.
pub(crate) fn place_key(job: &str, number: u32) -> WriteKey {
    WriteKey(format!("j{job}-{number:010}"))
}

impl JobWriteKey {
    /// The key that replaces this one with a record write of `ops` with `authority`, as the code sent them.
    #[must_use]
    pub fn replacing_write(&self, authority: &Authority, ops: &[Op]) -> JobWriteKey {
        self.replacing(job_write_hash(authority, ops))
    }

    /// The key that replaces this one with an event write of `events`.
    #[must_use]
    pub fn replacing_events(&self, events: &[crate::audit::AuditEvent]) -> JobWriteKey {
        self.replacing(job_events_hash(events))
    }

    /// The key that replaces what the place of this one holds, before its write is known: a transaction computes its
    /// own hash, and a record or event write gets one (`replacing_write`, `replacing_events`).
    #[must_use]
    pub fn replacing_place(&self) -> JobWriteKey {
        self.replacing(PayloadHash::default())
    }

    /// This key with the ids of a replaced key (`Replace::ids`); each other key stores none.
    #[must_use]
    pub fn with_ids(mut self, made: Vec<(String, String)>) -> JobWriteKey {
        if let JobWriteKey::Replace { ids, .. } = &mut self {
            *ids = made;
        }
        self
    }

    /// This key with the stale keys that a replacing commit removes (`Replace::cut`); each other key removes none.
    #[must_use]
    pub fn with_cut(mut self, stale: Option<Cut>) -> JobWriteKey {
        if let JobWriteKey::Replace { cut, .. } = &mut self {
            *cut = stale;
        }
        self
    }

    /// An own key is checked by the key only, so it stays as it is.
    fn replacing(&self, written: PayloadHash) -> JobWriteKey {
        match self {
            JobWriteKey::Own { .. } => self.clone(),
            JobWriteKey::Order { job, number } | JobWriteKey::Replace { job, number, .. } => {
                JobWriteKey::Replace { job: job.clone(), number: *number, written, ids: Vec::new(), cut: None }
            }
        }
    }

    /// The order number of the write; `None` for an own key.
    #[must_use]
    pub fn number(&self) -> Option<u32> {
        match self {
            JobWriteKey::Own { .. } => None,
            JobWriteKey::Order { number, .. } | JobWriteKey::Replace { number, .. } => Some(*number),
        }
    }

    /// The key that `_writes.key` stores: the SHA-256 of the text `j<job id>-<number>` or `j<job id>-k-<key>`, written
    /// as a `WriteKey` (the 32 bytes in base64url with no padding: 43 characters of `[A-Za-z0-9_-]`). The text can be
    /// longer than a write key (94 bytes); a hash keeps one key type for the key lookup, the stored refusal and the
    /// trim. The user column of a job key is the empty text, which no user id can be, so a job key is never a client key.
    #[must_use]
    pub fn stored(&self) -> WriteKey {
        let text = match self {
            JobWriteKey::Order { job, number } | JobWriteKey::Replace { job, number, .. } => return place_key(job, *number),
            JobWriteKey::Own { job, key } => format!("j{job}-k-{}", key.as_str()),
        };
        let hash: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        WriteKey(base64url(&hash))
    }
}

/// `bytes` in base64url (RFC 4648, section 5) with no padding.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let letter = |index: u32| char::from(ALPHABET[(index & 63) as usize]);
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk.iter().enumerate().fold(0_u32, |group, (place, byte)| group | (u32::from(*byte) << (16 - 8 * place)));
        // A chunk of n bytes gives n + 1 letters.
        for place in 0..=chunk.len() {
            text.push(letter(group >> (18 - 6 * place)));
        }
    }
    text
}

/// The SHA-256 of a canonical encoding of the ops of a write: what a repeated key must match.
pub(crate) type PayloadHash = [u8; 32];

/// The hash of the parsed ops, not of the frame's text: the ops are encoded again in one fixed form,
/// so the key order and the white space of the frame do not matter. A row is a sorted map. The
/// members of an object inside a `json` value are sorted by key. Each text and each list has its
/// length first, so that no two different ops give the same bytes. A number inside a `json` value
/// keeps its text (`1` and `1.0` differ).
pub(crate) fn payload_hash(ops: &[Op]) -> PayloadHash {
    let mut hasher = Sha256::new();
    put_len(&mut hasher, ops.len());
    for op in ops {
        match op {
            Op::Insert { collection, row } => {
                hasher.update(b"i");
                put_text(&mut hasher, &collection.to_string());
                put_row(&mut hasher, row);
            }
            Op::Update { collection, id, set } => {
                hasher.update(b"u");
                put_text(&mut hasher, &collection.to_string());
                put_text(&mut hasher, id.as_str());
                put_row(&mut hasher, set);
            }
            Op::Delete { collection, id } => {
                hasher.update(b"d");
                put_text(&mut hasher, &collection.to_string());
                put_text(&mut hasher, id.as_str());
            }
        }
    }
    hasher.finalize().into()
}

/// The hash of a record write of a job run at an order number: its authority (full, or the user's id and role) and
/// its ops (`payload_hash`). A run again that writes the same ops with another authority makes another write.
pub(crate) fn job_write_hash(authority: &Authority, ops: &[Op]) -> PayloadHash {
    let mut hasher = Sha256::new();
    put_authority(&mut hasher, authority);
    hasher.update(payload_hash(ops));
    hasher.finalize().into()
}

/// Full authority, or the user's id and role.
pub(crate) fn put_authority(hasher: &mut Sha256, authority: &Authority) {
    match authority {
        Authority::Full => hasher.update(b"F"),
        Authority::User(user) => put_user(hasher, user),
    }
}

/// The user's id and role, as a user authority.
pub(crate) fn put_user(hasher: &mut Sha256, user: &User) {
    hasher.update(b"U");
    put_text(hasher, user.id.as_str());
    put_text(hasher, &user.role);
}

/// The hash of a raw statement and its values.
pub(crate) fn sql_hash(text: &str, params: &[SqlValue]) -> PayloadHash {
    let mut hasher = Sha256::new();
    hasher.update(b"ferrobase job sql");
    put_text(&mut hasher, text);
    put_len(&mut hasher, params.len());
    for param in params {
        match param {
            SqlValue::Null => hasher.update(b"n"),
            SqlValue::Bool(flag) => hasher.update([b'b', u8::from(*flag)]),
            SqlValue::Int(int) => {
                hasher.update(b"i");
                hasher.update(int.to_le_bytes());
            }
            SqlValue::Real(real) => {
                hasher.update(b"r");
                hasher.update(real.to_bits().to_le_bytes());
            }
            SqlValue::Text(text) => {
                hasher.update(b"t");
                put_text(&mut hasher, text);
            }
        }
    }
    hasher.finalize().into()
}

/// The hash of an enqueue: the job, its payload, its dedupe key and its delay.
pub(crate) fn enqueue_hash(job: &NewJob) -> PayloadHash {
    let mut hasher = Sha256::new();
    hasher.update(b"ferrobase job enqueue");
    put_text(&mut hasher, &job.package);
    put_text(&mut hasher, &job.name);
    put_text(&mut hasher, &job.payload);
    put_option(&mut hasher, job.key.as_deref());
    hasher.update(job.delay_ms.to_le_bytes());
    hasher.finalize().into()
}

/// The hash of a KV operation that writes. A read has no hash of its own (`None`).
pub(crate) fn kv_hash(op: &KvOp) -> Option<PayloadHash> {
    let mut hasher = Sha256::new();
    hasher.update(b"ferrobase job kv");
    match op {
        KvOp::Set { package, key, value, ttl_ms, if_absent } => {
            hasher.update(b"s");
            put_text(&mut hasher, package);
            put_text(&mut hasher, key);
            put_text(&mut hasher, value);
            put_option(&mut hasher, ttl_ms.map(|ttl| ttl.to_string()).as_deref());
            hasher.update([u8::from(*if_absent)]);
        }
        KvOp::Delete { package, key } => {
            hasher.update(b"d");
            put_text(&mut hasher, package);
            put_text(&mut hasher, key);
        }
        KvOp::Limit { package, key, max, window_ms, cost } => {
            hasher.update(b"l");
            put_text(&mut hasher, package);
            put_text(&mut hasher, key);
            for number in [max, window_ms, cost] {
                hasher.update(number.to_le_bytes());
            }
        }
        KvOp::Get { .. } | KvOp::List { .. } => return None,
    }
    Some(hasher.finalize().into())
}

fn put_option(hasher: &mut Sha256, text: Option<&str>) {
    match text {
        Some(text) => {
            hasher.update(b"+");
            put_text(hasher, text);
        }
        None => hasher.update(b"-"),
    }
}

/// The hash of the events of a job run at an order number (`Database::write_job_events`): each event's package, kind,
/// collection, record and detail, so that a run again with another event at that place diverges. A fixed tag first, so
/// that an event write is never the same payload as a record write or a transaction.
pub(crate) fn job_events_hash(events: &[crate::audit::AuditEvent]) -> PayloadHash {
    let mut hasher = Sha256::new();
    hasher.update(b"ferrobase job events");
    put_len(&mut hasher, events.len());
    for event in events {
        put_text(&mut hasher, event.package().as_str());
        put_text(&mut hasher, event.kind());
        put_text(&mut hasher, &event.collection().map_or_else(String::new, ToString::to_string));
        put_text(&mut hasher, event.record().unwrap_or_default());
        put_json(&mut hasher, event.detail());
    }
    hasher.finalize().into()
}

/// The hash that a job's own key stores: a fixed value. An own key is checked by the key only (spec 11.4): a write with
/// the key that is stored gets the stored answer, whatever its values are.
pub(crate) fn own_key_hash() -> PayloadHash {
    Sha256::digest(b"ferrobase job own key").into()
}

fn put_len(hasher: &mut Sha256, length: usize) {
    hasher.update((length as u64).to_le_bytes());
}

fn put_text(hasher: &mut Sha256, text: &str) {
    put_len(hasher, text.len());
    hasher.update(text.as_bytes());
}

fn put_row(hasher: &mut Sha256, row: &Row) {
    put_len(hasher, row.len());
    for (field, value) in row {
        put_text(hasher, field);
        put_value(hasher, value);
    }
}

fn put_value(hasher: &mut Sha256, value: &Value) {
    match value {
        Value::Null => hasher.update(b"n"),
        Value::Bool(flag) => hasher.update([b'b', u8::from(*flag)]),
        Value::Int(int) => {
            hasher.update(b"i");
            hasher.update(int.to_le_bytes());
        }
        Value::Real(real) => {
            hasher.update(b"r");
            hasher.update(real.to_bits().to_le_bytes());
        }
        Value::Text(text) => {
            hasher.update(b"t");
            put_text(hasher, text);
        }
        Value::Json(json) => {
            hasher.update(b"j");
            put_json(hasher, json);
        }
        // A value that a Rust caller read and put into an op: it hashes as its parsed value, as when a read gave a
        // parsed value. Its text passed that parse when it was read, so the text arm is never taken in practice; it
        // keeps the hash defined with no panic.
        Value::StoredJson(stored) => match stored.value() {
            Ok(json) => {
                hasher.update(b"j");
                put_json(hasher, &json);
            }
            Err(_) => {
                hasher.update(b"s");
                put_text(hasher, stored.text());
            }
        },
    }
}

fn put_json(hasher: &mut Sha256, json: &serde_json::Value) {
    match json {
        serde_json::Value::Null => hasher.update(b"n"),
        serde_json::Value::Bool(flag) => hasher.update([b'b', u8::from(*flag)]),
        serde_json::Value::Number(number) => {
            hasher.update(b"N");
            put_text(hasher, &number.to_string());
        }
        serde_json::Value::String(text) => {
            hasher.update(b"t");
            put_text(hasher, text);
        }
        serde_json::Value::Array(items) => {
            hasher.update(b"a");
            put_len(hasher, items.len());
            for item in items {
                put_json(hasher, item);
            }
        }
        serde_json::Value::Object(members) => {
            hasher.update(b"o");
            put_len(hasher, members.len());
            let mut sorted: Vec<_> = members.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            for (key, member) in sorted {
                put_text(hasher, key);
                put_json(hasher, member);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::CollectionName;

    /// The vectors of RFC 4648, section 10, with the letters of base64url and no padding.
    #[test]
    fn base64url_gives_the_vectors_of_the_rfc() {
        let cases =
            [("", ""), ("f", "Zg"), ("fo", "Zm8"), ("foo", "Zm9v"), ("foob", "Zm9vYg"), ("fooba", "Zm9vYmE"), ("foobar", "Zm9vYmFy")];
        for (bytes, text) in cases {
            assert_eq!(base64url(bytes.as_bytes()), text);
        }
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    /// A job key is a write key: the text of the place for an order number, a hash of 43 characters for an own key.
    #[test]
    fn a_job_key_is_a_write_key_of_a_hash() {
        let job = || "01JKJOB".to_string();
        let order = |number| JobWriteKey::Order { job: job(), number }.stored();
        let own = JobWriteKey::Own { job: job(), key: WriteKey::parse("chance-write-0001").unwrap() }.stored();
        for key in [order(0), order(1), own.clone()] {
            assert_eq!(WriteKey::parse(key.as_str()), Ok(key.clone()));
        }
        assert_ne!(order(0), order(1));
        assert_ne!(order(0), own);
        assert_eq!(order(7).as_str(), "j01JKJOB-0000000007");
        let expected: [u8; 32] = Sha256::digest(b"j01JKJOB-k-chance-write-0001").into();
        assert_eq!(own.as_str(), base64url(&expected));
    }

    fn insert(row: &[(&str, Value)]) -> Op {
        Op::Insert {
            collection: CollectionName::parse("demo/docs").unwrap(),
            row: row.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect(),
        }
    }

    fn json(text: &str) -> Value {
        Value::Json(serde_json::from_str(text).unwrap())
    }

    #[test]
    fn a_key_has_16_to_64_characters_of_the_set() {
        assert!(WriteKey::parse("0123456789abcdef").is_ok());
        assert!(WriteKey::parse(&"a".repeat(64)).is_ok());
        assert!(WriteKey::parse("ABC_def-0123456789").is_ok());
        assert_eq!(WriteKey::parse("0123456789abcde"), Err(WriteKeyError::Length { length: 15 }));
        assert_eq!(WriteKey::parse(&"a".repeat(65)), Err(WriteKeyError::Length { length: 65 }));
        assert_eq!(WriteKey::parse(""), Err(WriteKeyError::Length { length: 0 }));
        assert_eq!(WriteKey::parse("0123456789abcd ef"), Err(WriteKeyError::Character { position: 14 }));
        assert_eq!(WriteKey::parse("0123456789abcdé!"), Err(WriteKeyError::Character { position: 14 }));
        assert_eq!(WriteKey::parse("0123456789abcdef").unwrap().as_str(), "0123456789abcdef");
        assert!(!format!("{:?}", WriteKey::parse("0123456789abcdef").unwrap()).contains("0123"));
    }

    #[test]
    fn the_hash_ignores_the_member_order_of_a_json_value_and_sees_any_other_change() {
        let a =
            payload_hash(&[insert(&[("id", Value::Text(crate::test_id("d1"))), ("data", json(r#"{"a":1,"b":{"x":[1,2],"y":null}}"#))])]);
        let reordered = payload_hash(&[insert(&[
            ("data", json(r#"{ "b" : {"y":null,"x":[1,2]}, "a" : 1 }"#)),
            ("id", Value::Text(crate::test_id("d1"))),
        ])]);
        assert_eq!(a, reordered);
        let other_value =
            payload_hash(&[insert(&[("id", Value::Text(crate::test_id("d1"))), ("data", json(r#"{"a":2,"b":{"x":[1,2],"y":null}}"#))])]);
        let other_array_order =
            payload_hash(&[insert(&[("id", Value::Text(crate::test_id("d1"))), ("data", json(r#"{"a":1,"b":{"x":[2,1],"y":null}}"#))])]);
        assert_ne!(a, other_value);
        assert_ne!(a, other_array_order);
    }

    #[test]
    fn the_hash_keeps_the_order_of_ops_and_the_borders_of_texts() {
        let one = insert(&[("id", Value::Text(crate::test_id("a")))]);
        let two = insert(&[("id", Value::Text(crate::test_id("b")))]);
        assert_ne!(payload_hash(&[one.clone(), two.clone()]), payload_hash(&[two, one.clone()]));
        assert_ne!(payload_hash(std::slice::from_ref(&one)), payload_hash(&[one.clone(), one]));
        let split_a = insert(&[("ab", Value::Text("c".into()))]);
        let split_b = insert(&[("a", Value::Text("bc".into()))]);
        assert_ne!(payload_hash(&[split_a]), payload_hash(&[split_b]));
        assert_ne!(payload_hash(&[insert(&[("n", Value::Int(1))])]), payload_hash(&[insert(&[("n", Value::Text("1".into()))])]));
        assert_ne!(payload_hash(&[insert(&[("n", Value::Null)])]), payload_hash(&[insert(&[("n", Value::Bool(false))])]));
    }

    /// G118: a json value that a Rust caller read (stored text) hashes as its parsed value, so a run again of the same ops
    /// gives the same hash as before the text was kept.
    #[test]
    fn a_stored_json_value_hashes_as_its_parsed_value() {
        let text = r#"{ "b" : [1, 2], "a" : 1.50 }"#;
        let stored = Value::from_stored(&crate::FieldType::Json, rusqlite::types::ValueRef::Text(text.as_bytes())).unwrap();
        assert!(matches!(stored, Value::StoredJson(_)));
        let id = ("id", Value::Text(crate::test_id("d1")));
        assert_eq!(payload_hash(&[insert(&[id.clone(), ("data", stored)])]), payload_hash(&[insert(&[id, ("data", json(text))])]));
    }
}
