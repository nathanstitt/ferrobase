//! JSON messages of the WebSocket protocol. The TypeScript client is written from the same table.
use ferrobase_data::{CollectionName, Group, Json, Measure, NameError, Op, OrderTerm, Row, RowId, Scalar, SearchSpec, UserId, WriteError};
use serde::{Deserialize, Serialize};

use crate::auth::UserTag;

/// The newest protocol version that this server serves. A new message, a new field or a new meaning of a
/// field is a new version. A connection is answered in the version of its `hello`: `ready` names it.
/// Version 3 spells a filter in Hasura's form (`{"owner": {"_eq": "x"}}`). Version 4 adds key
/// subscriptions (a `sub` with `keys`, the `keys` message and its `keyed` answer), and a `sub` must have
/// exactly one of `where` and `keys`. Version 5 reads a filter with three values: a comparison with a
/// field that is null is unknown, `_is_null` is the only test for null, and a null literal is refused.
/// Version 6 holds the additions of four parts; no release speaks 6 yet, so none of them changes the number:
/// - 1d, full-text search (1d spec, sections 8 and 13): the `search` member of `sub`, the key `_snippets` of a
///   row, the member `ignored` of `snapshot`, the code `invalid_search` and the limit name `search` of
///   `too_many_rows`;
/// - 2c, offline writes: `ready.time`, the server's clock in milliseconds;
/// - 3a, the JS runtime: the error of a failed `writeResult` (`ErrorBody`) has two optional keys, `field` and
///   `reason`; the write codes `rejected` (with `reason`, the app's code), `server_error` and `server_busy` are new,
///   and the refusal code of the thin slice's hooks is gone;
/// - 1c, auth (1c spec section 9, ruling R-a): `hello.token`, `ready.user` and `ready.auth`, the `token` frame, and
///   the close codes 4002 to 4004.
///
/// Version 7 (4c, package operations): `hello.build` and `hello.platform` replace `hello.bundleId`, the server
/// checks `hello.schemaVersion` and the build, and the close code 4005 (`generation_changed`) tells a client that
/// its build or the schema of the server is not the current one.
///
/// Version 8: `call`, `callResult` (2d-1); `chsub`, … (2d-2). `ready.limits` has `callLimitMs` and `maxCallsInFlight`,
/// and the error of a `callResult` can have `seq`.
///
/// Version 9, change signals: the frames `watch`, `unwatch`, `watching` and `changed`. Yjs documents (2d-3): binary
/// frames (`crate::yjs_wire`), `hello.share` (a `hello` has exactly one of `token` and `share`), and the `ready.limits`
/// keys `maxDocuments`, `maxUpdateBytes`, `chunkBytes`, `chunkWindow`, `maxTransferBytes`, `yjsRatePerSecond` and
/// `yjsRateBurst`. It also has `ready.userTag`: no release speaks 9 yet, so these did not change the number.
pub const PROTOCOL_VERSION: u32 = 9;

/// The lowest protocol version that this server still serves. A `hello` below it, or above
/// `PROTOCOL_VERSION`, gets `unsupported_protocol`. Versions 1 and 2 spelled a filter in the old form,
/// which this server does not read; in version 3 a `sub` could leave out `where`. Version 4 used two
/// values for null. Version 5 has no search, no `field` or `reason` in the error of a write, and a client of
/// version 5 cannot read `ready.time`, which its write queue needs. Version 6 sends no `build` and no `platform`,
/// so the server could not tell it that its build is stale. Version 7 has no `call` and cannot read the call keys of
/// `ready.limits`. Version 8 has no `watch`.
pub const MIN_PROTOCOL_VERSION: u32 = 9;

/// The most collection names of one `watch`. A name given twice counts once.
pub const MAX_WATCH_NAMES: usize = 64;

/// The platform of a client, as its `hello` names it. The server uses it to choose how it checks the `build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientPlatform {
    /// A browser: `build` is the client build id of the web files.
    Web,
    /// An iOS app: `build` is the id of its OTA update.
    Ios,
    /// An Android app: `build` is the id of its OTA update.
    Android,
}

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
        /// The access token or the API token (1c spec section 9.2). A `hello` has exactly one of `token` and `share`
        /// (spec 2d section 7.1): both or neither is `invalid_message`. A null token or the removed `userId` fails the
        /// strict parse (`invalid_message`).
        #[serde(default, deserialize_with = "present_text")]
        token: Option<String>,
        /// A share token of a Yjs document (spec 2d section 14.5): the connection opens that one document and has no
        /// user. A null `share` fails the parse.
        #[serde(default, deserialize_with = "present_text")]
        share: Option<String>,
        /// The schema version that the client was built for. When it is given and it differs from the current one,
        /// the hello gets `generation_changed` and the close 4005.
        #[serde(default)]
        schema_version: Option<String>,
        /// The build of the client: the client build id of the web files, or the id of the OTA update of a native
        /// app. It is checked by `platform`.
        #[serde(default)]
        build: Option<String>,
        /// The platform of the client. Another value than `web`, `ios` and `android` fails the parse
        /// (`invalid_message`).
        #[serde(default)]
        platform: Option<ClientPlatform>,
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
        /// A filter on the rows in its JSON form (`{"title": {"_eq": "a"}}`), or null for all that the
        /// read rule allows. The frame keeps it as `Json` (a duplicate key too) and the server reads it with
        /// `read_condition`, so that a filter that cannot be read (a duplicate key, `_exists`, an unknown
        /// operator) gets `invalid_expression`, as one that `Expr::check` refuses does. The outer `Option`
        /// tells whether the key is there: a `sub` has exactly one of `where` and `keys`.
        #[serde(default, deserialize_with = "present_nullable")]
        r#where: Option<Option<Json>>,
        /// The set of a key subscription (protocol 4, spec section 9): the rows whose `field` is one of
        /// `values`. It cannot come with `where`, `orderBy`, `limit` or `until`. An explicit null is refused.
        #[serde(default, deserialize_with = "present")]
        keys: Option<KeySpec>,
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
        /// can, else with a `snapshot` (spec section 8). A connection that is not resumed ignores it, unless it
        /// is at or above the `seq` of the connection's `ready` (spec 2b section 12). An explicit null is
        /// refused: leave the key out.
        #[serde(default, deserialize_with = "present")]
        since: Option<u64>,
        /// The relation paths whose related rows the server prefetches (spec 2b, section 10): 1 to 16 paths,
        /// such as `author` or `comments_via_note.author`. The `snapshot`, the `delta` and each `keyed` then
        /// have `expanded`, and so has a `change` when the server computes one. A `sub` with `keys` can have it
        /// too. An explicit null is refused: leave the key out.
        #[serde(default, deserialize_with = "present")]
        expand: Option<Vec<String>>,
        /// A full-text search (protocol 6, 1d spec section 8.1), joined to `where` with "and". A `sub` with it needs
        /// `orderBy` and `limit`, and has no `keys`, `expand` or `until`; its `since` is ignored. An unknown key of it,
        /// and an explicit null, make the frame `invalid_message`.
        #[serde(default, deserialize_with = "present")]
        search: Option<SearchSpec>,
    },
    /// Changes the set of a key subscription (protocol 4, spec section 9.4). `remove` takes effect at
    /// once and has no answer; `add` is answered with `keyed`.
    #[serde(rename_all = "camelCase")]
    Keys {
        /// The id of the key subscription.
        sub: String,
        /// A number that the client chooses, larger for each `keys` of the subscription; `keyed` names it.
        n: u64,
        /// The values to add. An explicit null is refused: leave the key out.
        #[serde(default, deserialize_with = "present")]
        add: Option<Vec<String>>,
        /// The values to remove. An explicit null is refused: leave the key out.
        #[serde(default, deserialize_with = "present")]
        remove: Option<Vec<String>>,
        /// The last sequence number that the client applied for the values of `add`: the `keyed` is then a
        /// delta when the conditions of spec section 12 hold. It needs `add`.
        #[serde(default, deserialize_with = "present")]
        since: Option<u64>,
    },
    /// Starts a live aggregate of one collection. The server answers with an `aggSnapshot`,
    /// or an `error` with the `id`. It shares the id space of `sub`.
    #[serde(rename_all = "camelCase")]
    Agg {
        /// The client's id for the aggregate. A live `sub` or `agg` of the connection cannot have it.
        id: String,
        /// The collection's address; see `Sub`.
        collection: String,
        /// A filter on the rows, as for `Sub`. The key is required; its value may be null (no filter).
        #[serde(deserialize_with = "nullable")]
        r#where: Option<Json>,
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
    /// Asks for a new access token of the connection's session (1c spec section 9.2, D11). The server answers with a
    /// `token` frame, or an `error` with the id. It takes a token of the message rate.
    Token {
        /// The client's id for the request.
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
    /// Calls a server function (`rpc.define`). The server answers with a `callResult`. A call id is its own
    /// space: it does not meet the ids of `sub`.
    Call {
        /// The client's id for the call. A call that has no answer yet cannot have it again.
        id: String,
        /// The full name of the function, such as `crm.mergeContacts`.
        name: String,
        /// The argument of the function. The key is required; a JSON null is a value.
        args: serde_json::Value,
    },
    /// Subscribes to a channel (2d-2). The server answers with `chready`, or an `error` with the id. A channel
    /// subscription id shares the id space of `sub` and `agg`.
    #[serde(rename = "chsub")]
    ChSub {
        /// The client's id for the subscription.
        id: String,
        /// The channel: `<package>.<name>` or `<package>.<name>:<key>`. The server parses it, so that a name that
        /// does not fit gets `unknown_channel`, not `invalid_message`.
        channel: String,
    },
    /// Ends a channel subscription. It has no answer and is free of the message rate, as `unsub`.
    #[serde(rename = "chunsub")]
    ChUnsub {
        /// The subscription's id.
        id: String,
    },
    /// Publishes a message to the channel of a live subscription. The server stamps the sender and the time.
    #[serde(rename = "chpub")]
    ChPub {
        /// The id of the channel subscription.
        id: String,
        /// The message: any JSON value, also null. The key is required.
        data: serde_json::Value,
    },
    /// Asks for a signal when a commit changes one of the collections. The server answers with `watching`, or an
    /// `error` with the id. A watch id shares the id space of `sub`, `agg` and `chsub`.
    Watch {
        /// The client's id for the watch.
        id: String,
        /// The collections, as `package/name`: 1 to `MAX_WATCH_NAMES`.
        collections: Vec<String>,
    },
    /// Ends a watch. It has no answer and is free of the message rate, as `unsub`.
    Unwatch {
        /// The watch's id.
        id: String,
    },
}

/// An optional key whose value, when the key is there, must be a `T`: `null` is refused as a `T` would
/// refuse it. With `#[serde(default)]`, a missing key is `None`.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// An optional key whose value may be null: `None` when the key is missing, `Some(None)` for null. With
/// `#[serde(default)]`.
fn present_nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

/// An optional text key that may not be null: `None` when the key is missing, and a parse failure for null or a value
/// that is not a string. With `#[serde(default)]`.
fn present_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

/// The set of a key subscription in a `sub`: the key field and its values.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeySpec {
    /// The key field: `id`, or an indexed `relation` field with no field read rule (spec section 9.2).
    pub field: String,
    /// The values: ULIDs, at least one. A value given twice counts once.
    pub values: Vec<String>,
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

/// The longest `id` of a `sub`, `agg`, `unsub` or `write`, and `sub` of a `keys`, in bytes. A frame with a longer id is `invalid_message`,
/// and no answer of the server echoes such an id: a refused frame must not make the server send back
/// what the client sent.
pub const MAX_ID_BYTES: usize = 128;

/// The answer to a frame that does not parse as a `ClientMessage`. A `write` with a string `id` gets
/// a `writeResult` with `invalid_message`, so that the client can settle that write; any other frame
/// gets an `error`, which carries the frame's `id` when it has a string one. The `t` and the `id` are
/// read by `frame_head`, which finds them in any frame, also one that is too deep or cut short.
pub fn parse_failure(text: &str, parse_error: &serde_json::Error) -> ServerMessage {
    let Answered { t, id, n } = frame_head(text).answered();
    let message = parse_error.to_string();
    match (t.as_deref(), id) {
        (Some("write"), Some(id)) => {
            ServerMessage::WriteResult { id, ok: false, seq: None, error: Some(ErrorBody::new("invalid_message", message)) }
        }
        (_, id) => ServerMessage::Error { code: "invalid_message".into(), message, id, n, supported: None, limit: None },
    }
}

/// Writes the value behind a shared `data` (the `data` of a `chmsg`) as the value itself.
fn shared_value<S: serde::Serializer>(value: &std::sync::Arc<serde_json::Value>, serializer: S) -> Result<S::Ok, S::Error> {
    value.as_ref().serialize(serializer)
}

/// The refusal of a frame that the connection's message rate does not allow: a `writeResult` with the code
/// `rate_limited` for a `write` with a string `id`, else an `error` with the frame's `id` when it has a
/// string one. The `t` and the `id` come from `frame_head`, so it also answers a frame that does not parse.
pub fn rate_limited(text: &str) -> ServerMessage {
    let Answered { t, id, n } = frame_head(text).answered();
    let message = "the connection sent more messages than its rate allows; send fewer".to_string();
    match (t.as_deref(), id) {
        (Some("write"), Some(id)) => {
            ServerMessage::WriteResult { id, ok: false, seq: None, error: Some(ErrorBody::new("rate_limited", message)) }
        }
        (_, id) => ServerMessage::Error { code: "rate_limited".into(), message, id, n, supported: None, limit: None },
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

/// The string values of the top-level keys `t`, `id` and `sub` of a frame, its `protocol`, and its `n` when
/// it is an unsigned integer. An `id` or a `sub` longer than `MAX_ID_BYTES` is not kept.
#[derive(Debug, Default)]
struct FrameHead {
    t: Option<String>,
    id: Option<String>,
    sub: Option<String>,
    n: Option<u64>,
    protocol: ProtocolValue,
}

/// What an answer to a frame that is refused before it parses carries: the frame's `t`, and its id and `n`.
#[derive(Debug, PartialEq, Eq)]
struct Answered {
    t: Option<String>,
    id: Option<String>,
    n: Option<u64>,
}

impl FrameHead {
    /// The `t`, the id that an answer to the frame carries (the `sub` of a `keys` frame, the id of its
    /// subscription; else the `id`), and the `n` of a `keys` frame.
    fn answered(self) -> Answered {
        let keys = self.t.as_deref() == Some("keys");
        let id = if keys { self.sub } else { self.id };
        Answered { t: self.t, id, n: self.n.filter(|_| keys) }
    }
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
                "sub" => self.0.sub = map.next_value::<TextOrSkipped>()?.0.filter(|sub| sub.len() <= MAX_ID_BYTES),
                "n" => {
                    self.0.n = match map.next_value::<ProtocolOrSkipped>()?.0 {
                        ProtocolValue::Number(number) => Some(number),
                        ProtocolValue::Absent | ProtocolValue::Other => None,
                    };
                }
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

/// The related rows of one node of an expand plan, in the `expanded` of a frame (spec section 10.4).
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

/// The error of a failed `writeResult` (spec section 14.2 of the JS runtime).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorBody {
    /// One of the error codes of the spec, such as `rule_denied`.
    pub code: String,
    /// A text for a developer; for `rejected`, the app's message.
    pub message: String,
    /// The field at fault, when one field is: of `invalid_row`, `rejected`, and `conflict` of a unique index on one field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The app's code of `rejected`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The sequence number of the last commit of a call that failed after it wrote. Only a `callResult` sets it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

impl ErrorBody {
    /// An error with a code and a message, and no field, no reason and no sequence number.
    #[must_use]
    pub fn new(code: &str, message: String) -> ErrorBody {
        ErrorBody { code: code.to_string(), message, field: None, reason: None, seq: None }
    }

    /// The error that a client sees for a failed write: its code, its message (the fixed text of `server_error`,
    /// `hook_timeout` and `server_busy`; the app's message for `rejected`), and its field and reason when it has them
    /// (the reason of `hook_timeout` is the name of the limit).
    #[must_use]
    pub fn of(error: &WriteError) -> ErrorBody {
        ErrorBody {
            code: error.code().to_string(),
            message: error.to_string(),
            field: error.field().map(str::to_string),
            reason: error.reason().map(str::to_string),
            seq: None,
        }
    }
}

/// The `user` of `ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadyUser {
    /// The user id.
    pub id: UserId,
    /// The role that `hello` read from `users`.
    pub role: String,
}

/// The `auth` of `ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadyAuth {
    /// `user`, `api_token`, `impersonation` or `package`; `share` for a share connection (2d spec section 14.5).
    pub kind: &'static str,
    /// True when the session used a second factor.
    pub mfa: bool,
    /// The scopes of an API token (`read`, `write`, `admin`); null for a session.
    pub scopes: Option<Vec<&'static str>>,
    /// The package that started a session of kind `package`; null for each other kind (the package-sessions design, R4).
    pub package: Option<String>,
    /// The reason that the package gave at the start; null for each other kind.
    pub reason: Option<String>,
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
        /// The server's clock in milliseconds since the Unix epoch, read after `seq`. A client measures the age of a write key with it.
        time: i64,
        /// The user of the connection and the role that `hello` read (1c spec section 9.2); null for a share connection,
        /// which has no user (2d spec section 14.5).
        user: Option<ReadyUser>,
        /// The tag of the user ([`UserTag`]); null for an impersonation session and for a share connection.
        user_tag: Option<UserTag>,
        /// The kind of the session, its MFA state and the scopes of an API token (1c spec section 9.2).
        auth: ReadyAuth,
        /// The limits of this server that a client can use.
        limits: WireLimits,
    },
    /// The answer to a `token` frame: a new access token of the connection's session (1c spec section 9.2).
    #[serde(rename_all = "camelCase")]
    Token {
        /// The id of the `token` frame.
        id: String,
        /// The access token.
        token: String,
        /// When it expires, in milliseconds since the Unix epoch.
        expires_at: i64,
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
        /// The related rows of `rows`, one entry for each node that is not left out, in breadth-first order,
        /// for a `sub` with `expand`; absent for a `sub` with no `expand`, and when `Limits::prefetch` is off.
        #[serde(skip_serializing_if = "Option::is_none")]
        expanded: Option<Vec<ExpandedNode>>,
        /// The terms of a search text that the analyzer ignores (1d spec 8.2, decision 30: with `trigram`, a term of
        /// 1 or 2 characters), in the order of the text; absent when there is none, and for a `sub` with no search.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        ignored: Vec<String>,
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
        /// The related rows of `rows`, as in a `snapshot`, for a `sub` with `expand`.
        #[serde(skip_serializing_if = "Option::is_none")]
        expanded: Option<Vec<ExpandedNode>>,
    },
    /// The answer to `agg`: the groups of the aggregate at one sequence number.
    AggSnapshot {
        /// The aggregate's id.
        agg: String,
        /// The sequence number of the read transaction that gave the groups.
        seq: u64,
        /// The groups, in key order.
        groups: Vec<Group>,
    },
    /// What changed in a live aggregate: the groups that are new or whose values changed, and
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
        /// What the change does to the subscription.
        event: Event,
        /// The row, for an insert or an update.
        #[serde(skip_serializing_if = "Option::is_none")]
        row: Option<Row>,
        /// The row's `id`, for a delete.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<RowId>,
        /// The related rows of the row (spec section 10.3), for a `sub` with `expand`: on an `insert`, every
        /// node; on an `update` that changed a forward link field of a path, the nodes under that field. Absent
        /// when the server computed none (any other change, more than `Limits::prefetch_rows` rows of the
        /// subscription in the commit, or no free permit of the change feed).
        #[serde(skip_serializing_if = "Option::is_none")]
        expanded: Option<Vec<ExpandedNode>>,
    },
    /// The answer to a `keys` with `add` (protocol 4, spec section 9.4).
    Keyed {
        /// The id of the key subscription.
        sub: String,
        /// The `n` of the `keys`.
        n: u64,
        /// The sequence number that the rows include: the new values are live for every later commit.
        seq: u64,
        /// The values of the `add` that were not in the set, in the order of the `add`.
        values: Vec<RowId>,
        /// With `full`, every row of the new values that the user may read; else the rows of the new values
        /// that changed after `since` and that the user may read. Projected for the user, in id order.
        rows: Vec<Row>,
        /// When `full` is false: the ids of the rows of the collection that changed after `since` and are not
        /// in `rows`, and of the rows deleted after `since`. Absent when `full` is true.
        #[serde(skip_serializing_if = "Option::is_none")]
        deletes: Option<Vec<RowId>>,
        /// True when `rows` are all the rows of the new values: the client replaces what it held for them.
        full: bool,
        /// The related rows of `rows`, as in a `snapshot`, for a key subscription with `expand`; absent for a
        /// `keyed` with no new value.
        #[serde(skip_serializing_if = "Option::is_none")]
        expanded: Option<Vec<ExpandedNode>>,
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
    /// The answer to `call`.
    #[serde(rename_all = "camelCase")]
    CallResult {
        /// The call's id.
        id: String,
        /// True when the function returned a value.
        ok: bool,
        /// The value that the function returned, when ok.
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<serde_json::Value>,
        /// The sequence number of the last commit of the call, when ok and the call wrote.
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        /// Why the call failed, when not ok.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<ErrorBody>,
    },
    /// The subscription to a channel is live (2d-2).
    #[serde(rename = "chready")]
    ChReady {
        /// The id of the `chsub`.
        id: String,
    },
    /// A message of a channel (2d-2).
    #[serde(rename = "chmsg")]
    ChMsg {
        /// The id of the subscription that gets the message.
        id: String,
        /// The message. Shared: one publish to many subscriptions makes no copy for each.
        #[serde(serialize_with = "shared_value")]
        data: std::sync::Arc<serde_json::Value>,
        /// The id of the user who published it; null for server code.
        from: Option<String>,
        /// The server's clock when it took the message, in milliseconds since the Unix epoch.
        at: i64,
    },
    /// Messages of a channel were dropped because the queue of the connection was full (2d-2). It comes before
    /// the next `chmsg`.
    #[serde(rename = "chgap")]
    ChGap {
        /// The id of the subscription.
        id: String,
        /// The number of messages that were dropped.
        dropped: u64,
    },
    /// The server ended a channel subscription (2d-2).
    #[serde(rename = "chclosed")]
    ChClosed {
        /// The id of the subscription.
        id: String,
        /// Why: an error code, such as `not_allowed`.
        code: String,
        /// A text for a developer.
        message: String,
    },
    /// The answer to `watch`: the watch is live for each name that `refused` does not have.
    Watching {
        /// The id of the watch.
        id: String,
        /// The names that are not watched.
        refused: Vec<RefusedName>,
    },
    /// A commit in the last window changed these collections of a watch. It says nothing of the rows.
    Changed {
        /// The id of the watch.
        id: String,
        /// The watched names with a commit, sorted.
        collections: Vec<String>,
    },
    /// A message that failed, other than a `write`.
    Error {
        /// One of the error codes of the spec.
        code: String,
        /// A text for a developer.
        message: String,
        /// The id of the message that failed, when it had one: for a `keys`, the id of its subscription.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The `n` of the `keys` that failed, for an error that answers a `keys` frame (when the frame has
        /// a number there). An error that refuses a `sub` or ends a subscription has none.
        #[serde(skip_serializing_if = "Option::is_none")]
        n: Option<u64>,
        /// The versions that the server serves, for `unsupported_protocol` only.
        #[serde(skip_serializing_if = "Option::is_none")]
        supported: Option<Supported>,
        /// The limit that refused the frame or ended the subscription: for `too_many_rows` always, and for
        /// `invalid_keys` when a limit (not a bad value) refused it. Other codes have none.
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<Limit>,
    },
}

/// The limit that a `too_many_rows` or an `invalid_keys` names (spec section 8). The client can cure only
/// some of them by sending fewer values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Limit {
    /// The rows of one answer (`Limits::snapshot_rows`, `maxSnapshotRows` of `ready`): fewer values in one frame can
    /// cure it.
    Answer,
    /// The rows that one subscription of a dependent collection, or one subscription with `search`, holds
    /// (`Limits::snapshot_rows`): only fewer values in the whole set can cure it.
    Subscription,
    /// A total of the connection: its rows (`MAX_CONNECTION_ROWS`) or the values of its key subscriptions
    /// (`connectionKeyValues`). Only an `unsub`, or a remove in another subscription, can cure it.
    Connection,
    /// A limit of one key set or one `keys` frame: its values (`keyValues`) or their bytes (`keySetBytes`).
    Set,
    /// The budget of a search (1d spec 8.7, `Limits::search_ops`): the search reads too many rows. Only another text
    /// can cure it; the client does not split or send again a `sub` refused with it.
    Search,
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
    /// The most values in the set of one key subscription; also the most entries of each list of a `keys`.
    pub key_values: usize,
    /// The most bytes of value text in the set of one key subscription.
    pub key_set_bytes: usize,
    /// The most key values of all key subscriptions of one connection.
    pub connection_key_values: usize,
    /// The longest time that a server function runs, in milliseconds: the wall backstop of the call limit
    /// (`serverCode.callWallLimitMs`; ruling 16 of g88).
    pub call_limit_ms: u64,
    /// The most calls of one connection that have no answer yet.
    pub max_calls_in_flight: usize,
    /// The most channel subscriptions of one connection.
    pub max_channels: usize,
    /// The largest message that a client can publish to a channel, in bytes.
    pub max_channel_bytes: usize,
    /// The most open Yjs documents of one connection (`yjs.maxDocumentsPerConnection`).
    pub max_documents: usize,
    /// The largest client update that is not the first diff after a `state_reply`, in bytes (`yjs.maxUpdateBytes`).
    pub max_update_bytes: usize,
    /// The most data bytes of one chunk (`yjs.chunkBytes`).
    pub chunk_bytes: usize,
    /// The chunks that a sender sends with no `chunk_ack` (`yjs.chunkWindow`).
    pub chunk_window: usize,
    /// The largest reassembled transfer, in bytes (`yjs.maxTransferBytes`).
    pub max_transfer_bytes: u64,
    /// The refill of the binary bucket of the connection, in frames a second (`yjs.ratePerSecond`).
    pub yjs_rate_per_second: u32,
    /// The size of the binary bucket of the connection, in frames (`yjs.rateBurst`).
    pub yjs_rate_burst: u32,
}

/// A name of a `watch` that the server does not watch, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefusedName {
    /// The name, as the client sent it.
    pub collection: String,
    /// `unknown_collection` or `not_allowed`.
    pub code: &'static str,
    /// A text for a developer.
    pub message: &'static str,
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
    use ferrobase_data::test_id;

    use super::*;

    #[test]
    fn client_messages_parse_from_the_documented_json() {
        let alice = test_id("alice");
        let user_id = serde_json::from_str::<ClientMessage>(&format!(r#"{{"t":"hello","protocol":7,"userId":"{alice}"}}"#));
        assert!(user_id.is_err(), "a hello with userId does not parse");
        let hello: ClientMessage = serde_json::from_str(r#"{"t":"hello","protocol":7,"token":"a.b.c"}"#).unwrap();
        assert!(matches!(hello, ClientMessage::Hello { protocol: 7, token: Some(token), share: None, .. } if token == "a.b.c"));
        let token: ClientMessage = serde_json::from_str(r#"{"t":"token","id":"t1"}"#).unwrap();
        assert!(matches!(token, ClientMessage::Token { id } if id == "t1"));
        let sub: ClientMessage = serde_json::from_str(r#"{"t":"sub","id":"s1","collection":"notes/notes","where":null}"#).unwrap();
        assert!(matches!(sub, ClientMessage::Sub { r#where: Some(None), keys: None, order_by: None, limit: None, until: None, .. }));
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
        let n1 = test_id("n1");
        let write: ClientMessage = serde_json::from_str(&format!(
            r#"{{"t":"write","id":"w1","key":"0123456789abcdef","ops":[{{"op":"insert","collection":"notes/notes","row":{{"id":"{n1}"}}}},{{"op":"update","collection":"notes/notes","id":"{n1}","set":{{"title":"x"}}}},{{"op":"delete","collection":"notes/notes","id":"{n1}"}}]}}"#,
        ))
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
            ignored: Vec::new(),
        };
        assert_eq!(serde_json::to_string(&snapshot).unwrap(), r#"{"t":"snapshot","sub":"s3","rows":[],"seq":57,"until":{"value":"e"}}"#);
        let open = ServerMessage::Snapshot { sub: "s1".into(), rows: Vec::new(), seq: 3, until: None, expanded: None, ignored: Vec::new() };
        assert_eq!(serde_json::to_string(&open).unwrap(), r#"{"t":"snapshot","sub":"s1","rows":[],"seq":3}"#);
        let null_end = ServerMessage::Snapshot {
            sub: "s1".into(),
            rows: Vec::new(),
            seq: 3,
            until: Some(UntilValue { value: Scalar::Null }),
            expanded: None,
            ignored: Vec::new(),
        };
        assert_eq!(serde_json::to_string(&null_end).unwrap(), r#"{"t":"snapshot","sub":"s1","rows":[],"seq":3,"until":{"value":null}}"#);
        let short = ServerMessage::Snapshot {
            sub: "s1".into(),
            rows: Vec::new(),
            seq: 3,
            until: None,
            expanded: None,
            ignored: vec!["ox".into(), "zz".into()],
        };
        assert_eq!(serde_json::to_string(&short).unwrap(), r#"{"t":"snapshot","sub":"s1","rows":[],"seq":3,"ignored":["ox","zz"]}"#);
        let commit = serde_json::to_string(&ServerMessage::Commit { seq: 7 }).unwrap();
        assert_eq!(commit, r#"{"t":"commit","seq":7}"#);
        let failed =
            ServerMessage::WriteResult { id: "w1".into(), ok: false, seq: None, error: Some(ErrorBody::new("rule_denied", "no".into())) };
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"t":"writeResult","id":"w1","ok":false,"error":{"code":"rule_denied","message":"no"}}"#
        );
        let n1 = test_id("n1");
        let delete = ServerMessage::Change {
            sub: "s1".into(),
            seq: 3,
            event: Event::Delete,
            row: None,
            id: Some(n1.clone().into()),
            expanded: None,
        };
        assert_eq!(serde_json::to_string(&delete).unwrap(), format!(r#"{{"t":"change","sub":"s1","seq":3,"event":"delete","id":"{n1}"}}"#));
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

    fn answered(t: &str, id: Option<&str>, n: Option<u64>) -> Answered {
        Answered { t: Some(t.into()), id: id.map(Into::into), n }
    }

    #[test]
    fn the_head_of_a_keys_frame_gives_its_sub_as_the_id_of_the_answer_and_its_n() {
        assert_eq!(frame_head(r#"{"sub":"k1","n":7,"t":"keys","id":"x"}"#).answered(), answered("keys", Some("k1"), Some(7)));
        assert_eq!(frame_head(r#"{"t":"sub","id":"s1","sub":"k1","n":7}"#).answered(), answered("sub", Some("s1"), None));
        let long = "k".repeat(MAX_ID_BYTES + 1);
        assert_eq!(frame_head(&format!(r#"{{"t":"keys","n":1,"sub":"{long}"}}"#)).answered(), answered("keys", None, Some(1)));
        for n in ["-1", "1.5", "\"1\"", "null", "[1]", "{\"a\":1}"] {
            assert_eq!(frame_head(&format!(r#"{{"t":"keys","sub":"k","n":{n}}}"#)).answered(), answered("keys", Some("k"), None), "{n}");
        }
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
        assert_eq!(head(&format!(r#"{{"t":"write","ops":{deep},"id":"w1"}}"#)), found("write", "w1"));
        assert_eq!(head(&format!(r#"{{"t":"write","id":{deep}}}"#)), (Some("write".into()), None));
        assert_eq!(head(&format!(r#"{{"t":"write","id":"w1","ops":{}"#, "[".repeat(100_000))), found("write", "w1"));
    }

    #[test]
    fn a_write_frame_too_deep_to_parse_gets_a_write_result_with_its_id() {
        let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
        let d1 = test_id("d1");
        let text =
            format!(r#"{{"t":"write","id":"w1","ops":[{{"op":"insert","collection":"notes/docs","row":{{"id":"{d1}","data":{deep}}}}}]}}"#);
        let error = serde_json::from_str::<ClientMessage>(&text).unwrap_err();
        let answer = serde_json::to_value(parse_failure(&text, &error)).unwrap();
        assert_eq!(answer["t"], "writeResult");
        assert_eq!(answer["id"], "w1");
        assert_eq!(answer["error"]["code"], "invalid_message");
    }

    #[test]
    fn a_call_frame_parses() {
        let call: ClientMessage = serde_json::from_str(r#"{"t":"call","id":"c7","name":"crm.mergeContacts","args":{"keep":"a"}}"#).unwrap();
        assert!(matches!(
            call,
            ClientMessage::Call { id, name, args } if id == "c7" && name == "crm.mergeContacts" && args == serde_json::json!({"keep": "a"})
        ));
        let null: ClientMessage = serde_json::from_str(r#"{"t":"call","id":"c8","name":"crm.ping","args":null}"#).unwrap();
        assert!(matches!(null, ClientMessage::Call { args: serde_json::Value::Null, .. }));
        let no_args = serde_json::from_str::<ClientMessage>(r#"{"t":"call","id":"c9","name":"crm.ping"}"#);
        assert!(no_args.is_err(), "a call with no args does not parse");
        let extra = serde_json::from_str::<ClientMessage>(r#"{"t":"call","id":"c9","name":"crm.ping","args":null,"other":1}"#);
        assert!(extra.is_err(), "a call with an extra key does not parse");
    }

    #[test]
    fn the_channel_frames_of_a_client_parse() {
        let sub: ClientMessage =
            serde_json::from_str(r#"{"t":"chsub","id":"h1","channel":"boards.cursors:01JF8Z5V7S3D2K0M4N6P8R1T9W"}"#).unwrap();
        assert!(
            matches!(sub, ClientMessage::ChSub { id, channel } if id == "h1" && channel == "boards.cursors:01JF8Z5V7S3D2K0M4N6P8R1T9W")
        );
        let unsub: ClientMessage = serde_json::from_str(r#"{"t":"chunsub","id":"h1"}"#).unwrap();
        assert!(matches!(unsub, ClientMessage::ChUnsub { id } if id == "h1"));
        let publish: ClientMessage = serde_json::from_str(r#"{"t":"chpub","id":"h1","data":{"x":120,"y":44}}"#).unwrap();
        assert!(matches!(publish, ClientMessage::ChPub { id, data } if id == "h1" && data == serde_json::json!({"x": 120, "y": 44})));
        let null: ClientMessage = serde_json::from_str(r#"{"t":"chpub","id":"h1","data":null}"#).unwrap();
        assert!(matches!(null, ClientMessage::ChPub { data: serde_json::Value::Null, .. }));
        for wrong in [
            r#"{"t":"chpub","id":"h1"}"#,
            r#"{"t":"chpub","id":"h1","data":1,"other":2}"#,
            r#"{"t":"chsub","id":"h1"}"#,
            r#"{"t":"chsub","id":"h1","channel":"a.b","other":2}"#,
            r#"{"t":"chunsub","id":"h1","channel":"a.b"}"#,
            r#"{"t":"chunsub"}"#,
            r#"{"t":"chSub","id":"h1","channel":"a.b"}"#,
        ] {
            assert!(serde_json::from_str::<ClientMessage>(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_channel_frames_of_a_server_serialize_as_documented() {
        let frames = [
            (ServerMessage::ChReady { id: "h1".into() }, r#"{"t":"chready","id":"h1"}"#),
            (
                ServerMessage::ChMsg {
                    id: "h1".into(),
                    data: serde_json::json!({"x": 120, "y": 44}).into(),
                    from: Some("01JF8YZ0A1B2C3D4E5F6G7H8J9".into()),
                    at: 1_797_465_600_000,
                },
                r#"{"t":"chmsg","id":"h1","data":{"x":120,"y":44},"from":"01JF8YZ0A1B2C3D4E5F6G7H8J9","at":1797465600000}"#,
            ),
            (
                ServerMessage::ChMsg { id: "h1".into(), data: serde_json::json!(null).into(), from: None, at: 5 },
                r#"{"t":"chmsg","id":"h1","data":null,"from":null,"at":5}"#,
            ),
            (ServerMessage::ChGap { id: "h1".into(), dropped: 12 }, r#"{"t":"chgap","id":"h1","dropped":12}"#),
            (
                ServerMessage::ChClosed {
                    id: "h1".into(),
                    code: "not_allowed".into(),
                    message: "the user can no longer read the board".into(),
                },
                r#"{"t":"chclosed","id":"h1","code":"not_allowed","message":"the user can no longer read the board"}"#,
            ),
        ];
        for (frame, text) in frames {
            assert_eq!(serde_json::to_string(&frame).unwrap(), text);
        }
    }

    #[test]
    fn a_call_result_serializes_as_documented() {
        let value = ServerMessage::CallResult {
            id: "c7".into(),
            ok: true,
            value: Some(serde_json::json!({"merged": 3})),
            seq: Some(4182),
            error: None,
        };
        assert_eq!(serde_json::to_string(&value).unwrap(), r#"{"t":"callResult","id":"c7","ok":true,"value":{"merged":3},"seq":4182}"#);
        let no_seq = ServerMessage::CallResult { id: "c7".into(), ok: true, value: Some(serde_json::json!(null)), seq: None, error: None };
        assert_eq!(serde_json::to_string(&no_seq).unwrap(), r#"{"t":"callResult","id":"c7","ok":true,"value":null}"#);
        let reason = ErrorBody {
            code: "rejected".into(),
            message: "the contact is locked".into(),
            field: None,
            reason: Some("locked".into()),
            seq: Some(4182),
        };
        let failed = ServerMessage::CallResult { id: "c8".into(), ok: false, value: None, seq: None, error: Some(reason) };
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"t":"callResult","id":"c8","ok":false,"error":{"code":"rejected","message":"the contact is locked","reason":"locked","seq":4182}}"#
        );
        let plain = ErrorBody::new("rule_denied", "no".into());
        assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"code":"rule_denied","message":"no"}"#);
    }
}
