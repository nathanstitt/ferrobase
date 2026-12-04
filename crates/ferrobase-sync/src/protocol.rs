//! JSON messages of the WebSocket protocol. The TypeScript client is written from the same table.
use ferrobase_data::{CollectionName, Group, Measure, NameError, Op, OrderTerm, Row, RowId, Scalar, UserId};
use serde::{Deserialize, Serialize};

/// The newest protocol version that this server serves. A new message, a new field or a new meaning of a
/// field is a new version. A connection is answered in the version of its `hello`: `ready` names it.
pub const PROTOCOL_VERSION: u32 = 3;

/// The lowest protocol version that this server still serves. A `hello` below it, or above
/// `PROTOCOL_VERSION`, gets `unsupported_protocol`.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// The first protocol version that has the `agg` message (and `aggSnapshot` and `aggChange`). An `agg` on
/// a connection of a lower version is `invalid_message`.
pub const AGGREGATE_PROTOCOL: u32 = 2;

/// The first protocol version that has `expand` in `sub` (and `expanded` in `snapshot`, `path` in `change`,
/// and the message `cap`). A `sub` with `expand` on a connection of a lower version is `invalid_message`, and
/// a connection of a lower version never gets one of these fields or messages.
pub const EXPAND_PROTOCOL: u32 = 3;

/// A frame from a client. A key that a message does not have makes the frame fail to parse (`invalid_message`):
/// a misspelt key must not pass as a missing one.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", deny_unknown_fields)]
pub enum ClientMessage {
    /// The first message: who the user is. The server answers with `ready`.
    #[serde(rename_all = "camelCase")]
    Hello {
        /// The protocol version of the client. A `hello` without it counts as version 0, which no server
        /// serves: the client of the thin slice gets `unsupported_protocol`.
        #[serde(default)]
        protocol: u32,
        /// The user id. The thin slice trusts it.
        user_id: UserId,
        /// The id of the client's bundle. The server only logs it.
        #[serde(default)]
        bundle_id: Option<String>,
        /// The schema version that the client was built for. The server only logs it.
        #[serde(default)]
        schema_version: Option<String>,
        /// The `session` of the client's last `ready`. When it equals the new `session`, `ready` has
        /// `resumed: true`.
        #[serde(default)]
        resume: Option<String>,
    },
    /// Starts a subscription. The server answers with a `snapshot`, then sends its changes. With
    /// `orderBy` it is an ordered subscription: a window of the rows from the start of the order through
    /// an end value of the first term, ties included (spec section 6).
    #[serde(rename_all = "camelCase")]
    Sub {
        /// The client's id for the subscription.
        id: String,
        /// The collection's address, such as `notes/notes`. It is parsed by the server, so that an
        /// address that does not parse gets `unknown_collection`, not `invalid_message`.
        collection: String,
        /// A filter on the rows (an `Expr` in its JSON form), or none for all that the read rule allows.
        /// It is read by the server, so that a filter that is not an `Expr` (one with `exists` or
        /// `other`) gets `invalid_expression`, as one that `Expr::check` refuses does.
        #[serde(default)]
        r#where: Option<serde_json::Value>,
        /// The order: 1 to 3 terms. Without it the subscription is not ordered.
        #[serde(default)]
        order_by: Option<Vec<OrderTerm>>,
        /// The window ends at the first-term value of the `limit`-th row (1 to 1000). It needs `orderBy`
        /// and cannot come with `until`. An explicit null is refused: leave the key out.
        #[serde(default, deserialize_with = "present")]
        limit: Option<usize>,
        /// The window ends at this value of the first term. It needs `orderBy` and cannot come with `limit`.
        /// An explicit null is refused: a null end is `{"value": null}`.
        #[serde(default, deserialize_with = "present")]
        until: Option<UntilValue>,
        /// The last sequence number that the client applied for this subscription, sent after a
        /// reconnect whose `ready` had `resumed: true`. The server answers with a `delta` from it when it
        /// can, else with a `snapshot` (spec section 8); a connection that is not resumed ignores it. An
        /// explicit null is refused: leave the key out.
        #[serde(default, deserialize_with = "present")]
        since: Option<u64>,
        /// The relation paths whose related rows come with the subscription (protocol 3): 1 to 16 paths,
        /// such as `author` or `comments_via_note.author` (spec section 6.2). The `snapshot` then has
        /// `expanded`, and the server ignores `since`. An explicit null is refused: leave the key out.
        #[serde(default, deserialize_with = "present")]
        expand: Option<Vec<String>>,
    },
    /// Starts a live aggregate of one collection (protocol 2). The server answers with an `aggSnapshot`,
    /// or an `error` with the `id`. It shares the id space of `sub`.
    #[serde(rename_all = "camelCase")]
    Agg {
        /// The client's id for the aggregate. A live `sub` or `agg` of the connection cannot have it.
        id: String,
        /// The collection's address; see `Sub`.
        collection: String,
        /// A filter on the rows, as for `Sub`. The key is required; its value may be null (no filter).
        #[serde(deserialize_with = "nullable")]
        r#where: Option<serde_json::Value>,
        /// The group fields: 0 to 2. An explicit null is refused: leave the key out.
        #[serde(default, deserialize_with = "present")]
        group_by: Option<Vec<String>>,
        /// The measures: 1 to 8. The data layer checks the number and each measure.
        measures: Vec<Measure>,
    },
    /// A keepalive: the server answers with `pong`. A browser cannot see the WebSocket ping of the server,
    /// so the client sends this when it has heard nothing for a while. It counts as a frame for the idle
    /// timeout and never against the message rate.
    Ping {},
    /// Ends a subscription.
    Unsub {
        /// The subscription's id.
        id: String,
    },
    /// Writes a batch in one transaction. The server answers with a `writeResult`.
    Write {
        /// The client's id for the write.
        id: String,
        /// The write key: 16 to 64 characters of `[A-Za-z0-9_-]`, scoped to the user. A write sent
        /// again with the same key and ops applies once. The server parses it (`WriteKey::parse`), so
        /// that a key that does not fit gets a `writeResult` with `invalid_message`.
        key: String,
        /// The operations, applied in order.
        ops: Vec<WriteOp>,
    },
}

/// An optional key whose value, when the key is there, must be a `T`: `null` is refused as a `T` would
/// refuse it. With `#[serde(default)]`, a missing key is `None`.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// A key that must be there, whose value may be null (`None`). Without `#[serde(default)]`, a missing key
/// is an error, which a bare `Option` field would not make.
fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

/// The end value of a window on the wire: `{"value": v}`, where `v` is a value of the first order term's
/// field (or null). A `snapshot` carries it; a `sub` can give it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UntilValue {
    /// The value of the first order term at the end of the window.
    pub value: Scalar,
}

/// One operation of a `write`, as `ferrobase_data::Op` on the wire.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum WriteOp {
    /// Adds a row.
    Insert {
        /// The collection's address; see `ClientMessage::Sub`.
        collection: String,
        /// The whole row, with its `id`. A value is any JSON value: the write path checks it against its
        /// field, and an array or an object fits only a `json` field (`invalid_row` for any other).
        row: Row,
    },
    /// Changes some fields of a row.
    Update {
        /// The collection's address; see `ClientMessage::Sub`.
        collection: String,
        /// The row's `id`.
        id: RowId,
        /// The fields to change, with values as in `Insert::row`.
        set: Row,
    },
    /// Removes a row.
    Delete {
        /// The collection's address; see `ClientMessage::Sub`.
        collection: String,
        /// The row's `id`.
        id: RowId,
    },
}

/// The longest `id` of a `sub`, `agg`, `unsub` or `write`, in bytes. A frame with a longer id is `invalid_message`,
/// and no answer of the server echoes such an id: a refused frame must not make the server send back
/// what the client sent.
pub const MAX_ID_BYTES: usize = 128;

/// The answer to a frame that does not parse as a `ClientMessage`. A `write` with a string `id` gets
/// a `writeResult` with `invalid_message`, so that the client can settle that write; any other frame
/// gets an `error`, which carries the frame's `id` when it has a string one. The `t` and the `id` are
/// read by `frame_head`, which finds them in any frame, also one that is too deep or cut short.
pub fn parse_failure(text: &str, parse_error: &serde_json::Error) -> ServerMessage {
    let FrameHead { t, id, .. } = frame_head(text);
    let message = parse_error.to_string();
    match (t.as_deref(), id) {
        (Some("write"), Some(id)) => {
            ServerMessage::WriteResult { id, ok: false, seq: None, error: Some(ErrorBody { code: "invalid_message".into(), message }) }
        }
        (_, id) => ServerMessage::Error { code: "invalid_message".into(), message, id, supported: None },
    }
}

/// The refusal of a frame that the connection's message rate does not allow: a `writeResult` with the code
/// `rate_limited` for a `write` with a string `id`, else an `error` with the frame's `id` when it has a
/// string one. The `t` and the `id` come from `frame_head`, so it also answers a frame that does not parse.
pub fn rate_limited(text: &str) -> ServerMessage {
    let FrameHead { t, id, .. } = frame_head(text);
    let message = "the connection sent more messages than its rate allows; send fewer".to_string();
    match (t.as_deref(), id) {
        (Some("write"), Some(id)) => {
            ServerMessage::WriteResult { id, ok: false, seq: None, error: Some(ErrorBody { code: "rate_limited".into(), message }) }
        }
        (_, id) => ServerMessage::Error { code: "rate_limited".into(), message, id, supported: None },
    }
}

/// The protocol version of a `hello`, read leniently, before the strict parse: a newer client's
/// `hello` can have fields that this version does not know, and must still get `unsupported_protocol`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelloProtocol {
    /// The version: the value of `protocol`, or 0 when the key is missing.
    Version(u32),
    /// `protocol` is not an unsigned integer in the range of a `u32` (a string, a negative or a
    /// fractional number, null, a larger number, an array or an object).
    Invalid,
}

/// The protocol version of the frame when its top-level `t` is `"hello"`, else `None`. It reads the
/// frame as `parse_failure` reads it: in order, with no recursion, keeping what it found before an error.
#[must_use]
pub fn hello_protocol(text: &str) -> Option<HelloProtocol> {
    let head = frame_head(text);
    if head.t.as_deref() != Some("hello") {
        return None;
    }
    Some(match head.protocol {
        ProtocolValue::Absent => HelloProtocol::Version(0),
        ProtocolValue::Number(number) => u32::try_from(number).map_or(HelloProtocol::Invalid, HelloProtocol::Version),
        ProtocolValue::Other => HelloProtocol::Invalid,
    })
}

/// The value of a frame's top-level `protocol` key.
#[derive(Debug, Default)]
enum ProtocolValue {
    /// The frame has no such key (or it came after the point where the frame stopped parsing).
    #[default]
    Absent,
    /// An unsigned integer.
    Number(u64),
    /// Any other value.
    Other,
}

/// The string values of the top-level keys `t` and `id` of a frame, and its `protocol`.
#[derive(Debug, Default)]
struct FrameHead {
    t: Option<String>,
    id: Option<String>,
    protocol: ProtocolValue,
}

/// Reads the top-level keys of a JSON object in order and keeps what it found before an error, so a
/// frame that is cut short or too deep still gives its `t` and `id`. Every other value is skipped as
/// `IgnoredAny`, which serde_json skips with a loop and a heap stack, not by recursion, and with no
/// depth limit (the tests of this module check it with 100 000 nested arrays).
fn frame_head(text: &str) -> FrameHead {
    let mut head = FrameHead::default();
    // The error is the frame's parse error, which the caller has already; what was read stays in `head`.
    let _ = serde::de::DeserializeSeed::deserialize(HeadSeed(&mut head), &mut serde_json::Deserializer::from_str(text));
    head
}

struct HeadSeed<'a>(&'a mut FrameHead);

impl<'de> serde::de::DeserializeSeed<'de> for HeadSeed<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for HeadSeed<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "t" => self.0.t = map.next_value::<TextOrSkipped>()?.0,
                "id" => self.0.id = map.next_value::<TextOrSkipped>()?.0.filter(|id| id.len() <= MAX_ID_BYTES),
                "protocol" => self.0.protocol = map.next_value::<ProtocolOrSkipped>()?.0,
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

/// A string, or `None` for any other value, which is skipped without recursion.
struct TextOrSkipped(Option<String>);

impl<'de> Deserialize<'de> for TextOrSkipped {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<TextOrSkipped, D::Error> {
        deserializer.deserialize_any(TextOrSkippedVisitor)
    }
}

struct TextOrSkippedVisitor;

impl<'de> serde::de::Visitor<'de> for TextOrSkippedVisitor {
    type Value = TextOrSkipped;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<TextOrSkipped, E> {
        Ok(TextOrSkipped(Some(value.to_string())))
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<TextOrSkipped, E> {
        Ok(TextOrSkipped(None))
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<TextOrSkipped, E> {
        Ok(TextOrSkipped(None))
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<TextOrSkipped, E> {
        Ok(TextOrSkipped(None))
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<TextOrSkipped, E> {
        Ok(TextOrSkipped(None))
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<TextOrSkipped, E> {
        Ok(TextOrSkipped(None))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<TextOrSkipped, A::Error> {
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(TextOrSkipped(None))
    }

    /// Also a number when serde_json's `arbitrary_precision` is on: it comes as a one-entry map.
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<TextOrSkipped, A::Error> {
        while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
        Ok(TextOrSkipped(None))
    }
}

/// An unsigned integer, or `ProtocolValue::Other` for any other value, which is skipped without recursion.
struct ProtocolOrSkipped(ProtocolValue);

impl<'de> Deserialize<'de> for ProtocolOrSkipped {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<ProtocolOrSkipped, D::Error> {
        // The text visitor skips every value in the same way; only an unsigned integer is kept here.
        deserializer.deserialize_any(ProtocolVisitor)
    }
}

struct ProtocolVisitor;

impl<'de> serde::de::Visitor<'de> for ProtocolVisitor {
    type Value = ProtocolOrSkipped;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<ProtocolOrSkipped, E> {
        Ok(ProtocolOrSkipped(ProtocolValue::Number(value)))
    }

    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<ProtocolOrSkipped, E> {
        Ok(ProtocolOrSkipped(u64::try_from(value).map_or(ProtocolValue::Other, ProtocolValue::Number)))
    }

    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<ProtocolOrSkipped, E> {
        Ok(ProtocolOrSkipped(ProtocolValue::Other))
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<ProtocolOrSkipped, E> {
        Ok(ProtocolOrSkipped(ProtocolValue::Other))
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<ProtocolOrSkipped, E> {
        Ok(ProtocolOrSkipped(ProtocolValue::Other))
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<ProtocolOrSkipped, E> {
        Ok(ProtocolOrSkipped(ProtocolValue::Other))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<ProtocolOrSkipped, A::Error> {
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(ProtocolOrSkipped(ProtocolValue::Other))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<ProtocolOrSkipped, A::Error> {
        while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
        Ok(ProtocolOrSkipped(ProtocolValue::Other))
    }
}

/// An address that does not parse names no collection: the server answers `unknown_collection`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown collection \"{address}\"")]
pub struct UnknownCollection {
    /// The address as the client sent it.
    pub address: String,
    /// Why it does not parse.
    #[source]
    pub source: NameError,
}

/// Parses the `collection` of a frame.
///
/// # Errors
///
/// `UnknownCollection` for an address that does not parse.
pub fn collection_name(address: &str) -> Result<CollectionName, UnknownCollection> {
    CollectionName::parse(address).map_err(|source| UnknownCollection { address: address.to_string(), source })
}

impl TryFrom<WriteOp> for Op {
    type Error = UnknownCollection;

    fn try_from(op: WriteOp) -> Result<Op, UnknownCollection> {
        Ok(match op {
            WriteOp::Insert { collection, row } => Op::Insert { collection: collection_name(&collection)?, row },
            WriteOp::Update { collection, id, set } => Op::Update { collection: collection_name(&collection)?, id, set },
            WriteOp::Delete { collection, id } => Op::Delete { collection: collection_name(&collection)?, id },
        })
    }
}

/// What a `change` does to a subscription's set of rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    /// The row became visible to the subscription: it is new, or it now matches.
    Insert,
    /// A visible row changed and stays visible.
    Update,
    /// The row is no longer visible: it is gone, or it no longer matches.
    Delete,
}

/// The related rows of one node of an expansion, in a `snapshot` (protocol 3).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpandedNode {
    /// The node's path: a prefix of a path of the `sub`, such as `comments_via_note.author`.
    pub path: String,
    /// The address of the node's collection, such as `notes/authors`.
    pub collection: String,
    /// The node's rows that the user may read, projected for the user, in id order.
    pub rows: Vec<Row>,
    /// For a back-relation node only: the parents that have more children than the cap, in id order (an
    /// empty list when none). Absent for a forward node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capped: Option<Vec<RowId>>,
}

/// The error of a failed `writeResult`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorBody {
    /// One of the error codes of the spec, such as `rule_denied`.
    pub code: String,
    /// A text for a developer.
    pub message: String,
}

/// A frame from the server.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ServerMessage {
    /// The answer to `hello`.
    #[serde(rename_all = "camelCase")]
    Ready {
        /// The protocol version of this connection.
        protocol: u32,
        /// The current sequence number. Every later `commit` has a higher one.
        seq: u64,
        /// The server's schema version: 32 hex characters, a hash of its compiled schemas and its migration ledger.
        schema_version: String,
        /// The session fingerprint: 32 hex characters, a hash of the database id, the schema version,
        /// the user id and the user's role. The client sends it back as `resume`.
        session: String,
        /// True when the `hello`'s `resume` equals `session`.
        resumed: bool,
        /// The limits of this server that a client can use.
        limits: WireLimits,
    },
    /// The answer to `ping`.
    Pong,
    /// The answer to `sub`: the rows at one sequence number.
    Snapshot {
        /// The subscription's id.
        sub: String,
        /// The rows: in the window's order for an ordered `sub`, else ordered by `id`.
        rows: Vec<Row>,
        /// The sequence number that the rows include.
        seq: u64,
        /// The end value of the window, for an ordered `sub` whose window has an end; absent for an
        /// open window and for a `sub` with no order.
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<UntilValue>,
        /// The related rows of each node, in breadth-first order, for a `sub` with `expand` only (protocol
        /// 3); absent for a `sub` with no `expand`.
        #[serde(skip_serializing_if = "Option::is_none")]
        expanded: Option<Vec<ExpandedNode>>,
    },
    /// The answer to a `sub` with `since`, when the server can give what changed after it: the client
    /// applies it to the rows that it holds for the subscription (upsert `rows`, remove `deletes`; a
    /// delete of a row that it does not hold does nothing). A `snapshot` in its place replaces the rows.
    Delta {
        /// The subscription's id.
        sub: String,
        /// The `since` of the `sub`.
        since: u64,
        /// The sequence number that the delta includes; the live feed continues after it.
        seq: u64,
        /// The rows that changed after `since` and match the subscription now, projected for the user,
        /// in id order.
        rows: Vec<Row>,
        /// The ids of the rows that changed after `since` and do not match now, and of the rows deleted
        /// after `since`. No id is also in `rows`.
        deletes: Vec<RowId>,
    },
    /// The answer to `agg`: the groups of the aggregate at one sequence number (protocol 2).
    AggSnapshot {
        /// The aggregate's id.
        agg: String,
        /// The sequence number of the read transaction that gave the groups.
        seq: u64,
        /// The groups, in key order.
        groups: Vec<Group>,
    },
    /// What changed in a live aggregate (protocol 2): the groups that are new or whose values changed, and
    /// the keys of the groups that are gone.
    AggChange {
        /// The aggregate's id.
        agg: String,
        /// The sequence number of the read transaction that gave the new groups.
        seq: u64,
        /// The new groups and the groups whose values changed.
        upserts: Vec<Group>,
        /// The keys of the groups that are gone.
        deletes: Vec<Vec<Scalar>>,
    },
    /// One row change for one subscription.
    Change {
        /// The subscription's id.
        sub: String,
        /// The sequence number of the commit.
        seq: u64,
        /// The path of the expanded node whose row this is (protocol 3); absent for a row of the
        /// subscription itself.
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// What the change does to the subscription (or, with `path`, to the node).
        event: Event,
        /// The row, for an insert or an update.
        #[serde(skip_serializing_if = "Option::is_none")]
        row: Option<Row>,
        /// The row's `id`, for a delete.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<RowId>,
    },
    /// A parent of a back-relation node became capped (it has more children than the cap) or complete
    /// (protocol 3).
    Cap {
        /// The subscription's id.
        sub: String,
        /// The sequence number of the commit.
        seq: u64,
        /// The path of the back-relation node.
        path: String,
        /// The parent's id.
        parent: RowId,
        /// True when the parent became capped, false when it became complete.
        capped: bool,
    },
    /// The end of one commit, sent to each connection, also one with no change from it.
    Commit {
        /// The sequence number of the commit.
        seq: u64,
    },
    /// The answer to `write`.
    WriteResult {
        /// The write's id.
        id: String,
        /// True when the batch committed.
        ok: bool,
        /// The commit's sequence number, when ok.
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        /// Why the batch failed, when not ok.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<ErrorBody>,
    },
    /// A message that failed, other than a `write`.
    Error {
        /// One of the error codes of the spec.
        code: String,
        /// A text for a developer.
        message: String,
        /// The id of the message that failed, when it had one.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The versions that the server serves, for `unsupported_protocol` only.
        #[serde(skip_serializing_if = "Option::is_none")]
        supported: Option<Supported>,
    },
}

/// The limits that `ready` tells the client, so that it can keep within them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WireLimits {
    /// The largest text frame that the server takes, in bytes. A larger one closes the socket with 1009.
    pub max_frame_bytes: usize,
    /// The largest `limit` of an ordered `sub`.
    pub max_limit: usize,
    /// The most rows of one snapshot.
    pub max_snapshot_rows: usize,
    /// The most live subscriptions of one connection.
    pub max_subscriptions: usize,
    /// How long the server keeps a write key, in seconds. A write must not be sent again after this time.
    pub write_key_retention_seconds: u64,
    /// The messages per second that the connection may send in the long run. A client paces its `sub` and
    /// `write` frames by it and by `rate_burst`, so that the server refuses none with `rate_limited`.
    pub rate_per_second: u32,
    /// The messages that the connection may send in a burst; `hello` takes one.
    pub rate_burst: u32,
}

/// The range of protocol versions that a server serves, in an `unsupported_protocol` error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Supported {
    /// The lowest version.
    pub min: u32,
    /// The highest version.
    pub max: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_messages_parse_from_the_documented_json() {
        let hello: ClientMessage = serde_json::from_str(r#"{"t":"hello","protocol":1,"userId":"alice"}"#).unwrap();
        assert!(matches!(hello, ClientMessage::Hello { protocol: 1, user_id, .. } if user_id == "alice"));
        let sub: ClientMessage = serde_json::from_str(r#"{"t":"sub","id":"s1","collection":"notes/notes","where":null}"#).unwrap();
        assert!(matches!(sub, ClientMessage::Sub { r#where: None, order_by: None, limit: None, until: None, .. }));
        let ordered: ClientMessage = serde_json::from_str(
            r#"{"t":"sub","id":"s3","collection":"notes/notes","where":null,"orderBy":[{"field":"title","direction":"asc","nulls":"first"}],"limit":5}"#,
        )
        .unwrap();
        assert!(matches!(ordered, ClientMessage::Sub { order_by: Some(terms), limit: Some(5), until: None, .. } if terms.len() == 1));
        let until: ClientMessage = serde_json::from_str(
            r#"{"t":"sub","id":"s9","collection":"notes/notes","where":null,"orderBy":[{"field":"title","direction":"asc","nulls":"first"}],"until":{"value":"e"}}"#,
        )
        .unwrap();
        assert!(matches!(until, ClientMessage::Sub { until: Some(UntilValue { value: Scalar::Text(v) }), .. } if v == "e"));
        for bad in [r#"{"value":"e","x":1}"#, "{}", r#"{"value":[1]}"#] {
            let text = format!(r#"{{"t":"sub","id":"s","collection":"notes/notes","orderBy":[],"until":{bad}}}"#);
            assert!(serde_json::from_str::<ClientMessage>(&text).is_err(), "{bad}");
        }
        assert!(matches!(serde_json::from_str::<ClientMessage>(r#"{"t":"ping"}"#).unwrap(), ClientMessage::Ping {}));
        assert!(serde_json::from_str::<ClientMessage>(r#"{"t":"ping","id":"x"}"#).is_err(), "a ping has no key");
        let write: ClientMessage = serde_json::from_str(
            r#"{"t":"write","id":"w1","key":"0123456789abcdef","ops":[{"op":"insert","collection":"notes/notes","row":{"id":"n1"}},{"op":"update","collection":"notes/notes","id":"n1","set":{"title":"x"}},{"op":"delete","collection":"notes/notes","id":"n1"}]}"#,
        )
        .unwrap();
        assert!(matches!(write, ClientMessage::Write { ops, .. } if ops.len() == 3));
    }

    #[test]
    fn server_messages_serialize_to_the_documented_json() {
        let snapshot = ServerMessage::Snapshot {
            sub: "s3".into(),
            rows: Vec::new(),
            seq: 57,
            until: Some(UntilValue { value: Scalar::Text("e".into()) }),
            expanded: None,
        };
        assert_eq!(serde_json::to_string(&snapshot).unwrap(), r#"{"t":"snapshot","sub":"s3","rows":[],"seq":57,"until":{"value":"e"}}"#);
        let open = ServerMessage::Snapshot { sub: "s1".into(), rows: Vec::new(), seq: 3, until: None, expanded: None };
        assert_eq!(serde_json::to_string(&open).unwrap(), r#"{"t":"snapshot","sub":"s1","rows":[],"seq":3}"#);
        let null_end = ServerMessage::Snapshot {
            sub: "s1".into(),
            rows: Vec::new(),
            seq: 3,
            until: Some(UntilValue { value: Scalar::Null }),
            expanded: None,
        };
        assert_eq!(serde_json::to_string(&null_end).unwrap(), r#"{"t":"snapshot","sub":"s1","rows":[],"seq":3,"until":{"value":null}}"#);
        let commit = serde_json::to_string(&ServerMessage::Commit { seq: 7 }).unwrap();
        assert_eq!(commit, r#"{"t":"commit","seq":7}"#);
        let failed = ServerMessage::WriteResult {
            id: "w1".into(),
            ok: false,
            seq: None,
            error: Some(ErrorBody { code: "rule_denied".into(), message: "no".into() }),
        };
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"t":"writeResult","id":"w1","ok":false,"error":{"code":"rule_denied","message":"no"}}"#
        );
        let delete = ServerMessage::Change { sub: "s1".into(), seq: 3, path: None, event: Event::Delete, row: None, id: Some("n1".into()) };
        assert_eq!(serde_json::to_string(&delete).unwrap(), r#"{"t":"change","sub":"s1","seq":3,"event":"delete","id":"n1"}"#);
    }

    #[test]
    fn a_refusal_for_the_rate_is_a_write_result_for_a_write_and_an_error_with_the_id_for_the_rest() {
        let answer = |text: &str| serde_json::to_value(rate_limited(text)).unwrap();
        let write = answer(r#"{"t":"write","id":"w1","key":"k","ops":[]}"#);
        assert_eq!(
            (write["t"].clone(), write["id"].clone(), write["ok"].clone(), write["error"]["code"].clone()),
            ("writeResult".into(), "w1".into(), false.into(), "rate_limited".into())
        );
        let sub = answer(r#"{"t":"sub","id":"s1","collection":"a/b"}"#);
        assert_eq!((sub["t"].clone(), sub["id"].clone(), sub["code"].clone()), ("error".into(), "s1".into(), "rate_limited".into()));
        let other = answer("not json");
        assert_eq!((other["t"].clone(), other["code"].clone(), other.get("id").cloned()), ("error".into(), "rate_limited".into(), None));
    }

    fn head(text: &str) -> (Option<String>, Option<String>) {
        let head = frame_head(text);
        (head.t, head.id)
    }

    fn found(t: &str, id: &str) -> (Option<String>, Option<String>) {
        (Some(t.into()), Some(id.into()))
    }

    #[test]
    fn the_head_of_a_frame_is_read_past_strings_with_escapes_and_braces_and_nested_values() {
        assert_eq!(head(r#"{"x":"}{\"]\\","t":"write","id":"w\"1"}"#), found("write", "w\"1"));
        assert_eq!(head(r#"{"x":[[{"a":{"t":"no","id":"no"}}]],"t":"write","id":"w1"}"#), found("write", "w1"));
        assert_eq!(head(r#"{"t":5,"id":{"a":[1]}}"#), (None, None));
        assert_eq!(head("[1, 2]"), (None, None));
        assert_eq!(head("not json"), (None, None));
    }

    #[test]
    fn the_head_of_a_truncated_frame_keeps_what_came_before_the_end() {
        assert_eq!(head(r#"{"t":"write","id":"w1","ops":[[[{"op":"#), found("write", "w1"));
        assert_eq!(head(r#"{"t":"write","ops":[],"id":"w1""#), found("write", "w1"));
    }

    #[test]
    fn the_head_of_a_large_frame_is_read() {
        let text = format!(r#"{{"t":"write","ops":"{}","id":"w1"}}"#, "x".repeat(1 << 20));
        assert_eq!(head(&text), found("write", "w1"));
        let items = vec!["[1,{\"a\":\"b\"}]"; 100_000].join(",");
        assert_eq!(head(&format!(r#"{{"ops":[{items}],"t":"write","id":"w1"}}"#)), found("write", "w1"));
    }

    #[test]
    fn the_head_of_a_frame_with_100000_nested_arrays_is_read_without_a_stack_overflow() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        let started = std::time::Instant::now();
        assert_eq!(head(&format!(r#"{{"t":"write","ops":{deep},"id":"w1"}}"#)), found("write", "w1"));
        assert_eq!(head(&format!(r#"{{"t":"write","id":{deep}}}"#)), (Some("write".into()), None));
        assert_eq!(head(&format!(r#"{{"t":"write","id":"w1","ops":{}"#, "[".repeat(100_000))), found("write", "w1"));
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
    }

    #[test]
    fn a_write_frame_too_deep_to_parse_gets_a_write_result_with_its_id() {
        let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
        let text =
            format!(r#"{{"t":"write","id":"w1","ops":[{{"op":"insert","collection":"notes/docs","row":{{"id":"d1","data":{deep}}}}}]}}"#);
        let error = serde_json::from_str::<ClientMessage>(&text).unwrap_err();
        let answer = serde_json::to_value(parse_failure(&text, &error)).unwrap();
        assert_eq!(answer["t"], "writeResult");
        assert_eq!(answer["id"], "w1");
        assert_eq!(answer["error"]["code"], "invalid_message");
    }
}
