// Wire types of the sync protocol. The Rust side is crates/ferrobase-sync/src/protocol.rs.

import type { Condition } from './wire.ts'

/**
 * The protocol version that this client speaks. The client sends exactly this one and never tries a
 * lower one: a server that does not serve it answers `unsupported_protocol`. Version 2 added aggregates
 * (`agg`, `aggSnapshot`, `aggChange`). Version 3 writes the `where` of `sub` and `agg` in the JSON form of
 * spec section 5 (`{"owner": {"_eq": "x"}}`); the server reads no other form. Version 3 also has expand
 * (the `expand` of `sub`). Version 4 adds key subscriptions (a `sub` with `keys`, the `keys` message and its
 * `keyed` answer, the `n` of an error that answers a `keys`), puts `expanded` on `delta`, `change` and `keyed`,
 * and removes `cap` and the `path` of `change` (2b spec section 8). Version 5 reads a `where` with three
 * values: a comparison with a field that is null is unknown, and `_is_null` is the only test for null.
 * Version 6 holds the additions of four parts (no release spoke 6 before them):
 * - 1d, full-text search (1d spec sections 8 and 13): the `search` of `sub`, the key `_snippets` of a row, the
 *   `ignored` of `snapshot`, the code `invalid_search` and the limit `search` of `too_many_rows`;
 * - 2c, offline writes: `ready.time`, the server's clock in milliseconds;
 * - 3a, the JS runtime (server code): the error of a failed `writeResult` has the optional keys `field` and `reason`;
 *   the write codes `rejected` (with `reason`), `server_error` and `server_busy` are new; the refusal code of the thin
 *   slice's hooks is gone;
 * - 1c, auth (1c spec section 9): `hello.token`, `ready.user` and `ready.auth`, the `token` frame, and the close codes
 *   4002 to 4004.
 * Version 7 adds the generation: `hello.schemaVersion`, `hello.build` and `hello.platform` (they replace `bundleId`), the
 * error `generation_changed` and the close code 4005, with which the server closes a socket whose schema version or
 * build is not the one that it serves now.
 * Version 8: `call` and `callResult` (2d-1); `ready.limits` has `callLimitMs` and `maxCallsInFlight`, and the error of a
 * `callResult` can have `seq`. Channels (2d-2): `chsub`, `chunsub`, `chpub`, `chready`, `chmsg`, `chgap` and `chclosed`;
 * `ready.limits` has `maxChannels` and `maxChannelBytes`.
 * Version 9: change signals: `watch`, `unwatch`, `watching` and `changed`. Yjs documents (2d-3): `hello.share` (a `hello`
 * has exactly one of `token` and `share`), and `ready.limits` has `maxDocuments`, `maxUpdateBytes`, `chunkBytes`,
 * `chunkWindow`, `maxTransferBytes`, `yjsRatePerSecond` and `yjsRateBurst`.
 */
export const PROTOCOL_VERSION = 9

/** The platform that a client names in `hello`. The server checks a `web` build against the web build id, and a native one against its update store. */
export type ClientPlatform = 'web' | 'ios' | 'android'

export type Scalar = string | number | boolean | null
/** The value of a `json` field: any value that JSON can carry. */
export type JsonValue = Scalar | JsonValue[] | { [key: string]: JsonValue }
/** A row on the wire. A value is a scalar, or for a `json` field any JSON value. */
export type Row = Record<string, JsonValue>

/**
 * The client's tree of a filter. It stays inside the client: the adapter, the window ranges and the cursors
 * work on it, and `toWire` (wire.ts) writes its JSON form (`Condition`) only into a frame that leaves the client.
 */
export type Expr =
    | { field: string }
    | { user: string }
    | { value: Scalar }
    | { eq: [Expr, Expr] }
    | { ne: [Expr, Expr] }
    | { lt: [Expr, Expr] }
    | { lte: [Expr, Expr] }
    | { gt: [Expr, Expr] }
    | { gte: [Expr, Expr] }
    | { in: [Expr, Expr[]] }
    | { and: Expr[] }
    | { or: Expr[] }
    | { not: Expr }
    /** The operand is null: true or false, never unknown. */
    | { isNull: Expr }

/**
 * One term of the order of an ordered `sub`: a field (`id` or a field of the collection), its
 * direction, and where nulls go. The server orders text by the bytes of its UTF-8 form.
 */
export interface OrderTerm {
    field: string
    direction: 'asc' | 'desc'
    nulls: 'first' | 'last'
}

/**
 * The end of a window: the value of the first order term of its last row (spec section 6, "The
 * window"). Every matching row from the start of the order through this value, ties included, is in
 * the window. `value` is null when the end row has null there.
 */
export interface UntilValue {
    value: Scalar
}

/** The function of an aggregate measure. */
export type AggregateFn = 'count' | 'sum' | 'avg' | 'min' | 'max'

/**
 * One measure of an aggregate: `fn` over `field` (`count` may leave it out and then counts rows), named `as`
 * in the group's `values`. The server checks it (spec section 8.2).
 */
export interface Measure {
    fn: AggregateFn
    field?: string
    as: string
}

/**
 * One group of an aggregate on the wire: `key` holds the values of the `groupBy` fields in their order (an
 * empty list when there is no `groupBy`), and `values` holds each measure under its `as` name.
 */
export interface AggregateGroup {
    key: Scalar[]
    values: Record<string, Scalar>
}

/**
 * One expanded node of a frame (2b spec sections 8 and 10): the related rows of one path of the `sub`'s `expand`,
 * for the rows of that frame. `collection` is the address of the collection that the rows belong to. `capped`
 * (only for a back-relation node) lists the parents that have more children than the server sends (1000); an
 * empty list when there are none.
 */
export interface ExpandedNode {
    path: string
    collection: string
    rows: Row[]
    capped?: string[]
}

export type WriteOp =
    | { op: 'insert'; collection: string; row: Row }
    | { op: 'update'; collection: string; id: string; set: Row }
    | { op: 'delete'; collection: string; id: string }

/** One snippet of a search: a field of the search index and the most tokens of the snippet (1 to 64). */
export interface SnippetSpec {
    field: string
    tokens: number
}

/**
 * The `search` of a `sub` (protocol 6, 1d spec section 8.1). `text`: at most 256 bytes of UTF-8, no NUL, at most
 * 16 pieces; every such text is valid. `prefix`: the last term is a prefix. `fields`: 1 or more fields of the index,
 * each one time (leave it out to search every field). `snippets`: at most 2. A row of the answer then has
 * `_snippets`: for each asked field whose value is not null, a list of strings where the strings at the odd places
 * are hits.
 */
export interface SearchSpec {
    text: string
    prefix?: boolean
    fields?: string[]
    snippets?: SnippetSpec[]
}

/** The credential of a `hello`: exactly one of a token and a share token (2d spec section 7.1). */
export type HelloCredential =
    /** An access token or an API token (1c spec section 9.2). */
    | { token: string; share?: never }
    /** The share token of one Yjs document (2d spec section 14.5): the connection has no user. */
    | { share: string; token?: never }

export type ClientMessage =
    | (HelloCredential & {
          t: 'hello'
          protocol: number
          /** The schema version of the build (the define `__FERROBASE_SCHEMA_VERSION__`); null when the build has none. */
          schemaVersion: string | null
          /** The web build id (the meta tag `ferrobase-build`), or the native update id; null when none is known. */
          build: string | null
          /** Null: the server checks neither the build nor the update id (a script). */
          platform: ClientPlatform | null
          /** The `session` of the last `ready`: the server then says whether it is the same session. */
          resume?: string
      })
    /**
     * `orderBy` (1 to 3 terms) makes the sub ordered: its rows are a window. `limit` (1 to 1000) sets the
     * window's end to the first-term value of the limit-th row; `until` gives that end, after the
     * first snapshot. Both need `orderBy`, and a sub has at most one of them. With neither, an ordered
     * sub is an open window: every matching row. `since` (only after a `ready` with `resumed: true`) is
     * the last sequence number that the client applied for the subscription: the server answers with a
     * `delta` from it, or with a `snapshot`. A sub with `since` sends `until` (or neither), never `limit`.
     * `expand` (1 to 16 paths) asks for the related rows of each path: the answers carry `expanded`.
     * A sub has exactly one of `where` and `keys`. With `keys` it is a key subscription (2b spec section 9): the
     * rows whose `field` is one of `values`; it has no order and no window.
     * `search` (protocol 6) is joined to `where` with "and"; a sub with it has `orderBy` and `limit`, no `keys`,
     * `expand` or `until`, and the server ignores its `since` (the answer is a `snapshot`).
     */
    | {
          t: 'sub'
          id: string
          collection: string
          where?: Condition | null
          keys?: { field: string; values: string[] }
          orderBy?: OrderTerm[]
          limit?: number
          until?: UntilValue
          since?: number
          expand?: string[]
          search?: SearchSpec
      }
    /**
     * Changes the set of the key subscription `sub` (2b spec section 9.4). `n` is larger for each `keys` of the
     * subscription. `remove` leaves the set at once and has no answer; `add` gets `keyed` (or an `error` with
     * this `n`). `since` applies to `add`.
     */
    | { t: 'keys'; sub: string; n: number; add?: string[]; remove?: string[]; since?: number }
    | { t: 'unsub'; id: string }
    /**
     * A live aggregate (added in protocol 2; spec section 8). `where` is required, in the JSON form of protocol 3,
     * and may be null. `groupBy` (0 to 2 fields) is left out when empty. The server answers with `aggSnapshot`, later `aggChange`, or `error`
     * with this `id`. `unsub` with the same `id` ends it.
     */
    | { t: 'agg'; id: string; collection: string; where: Condition | null; groupBy?: string[]; measures: Measure[] }
    /** A keepalive: the server answers with `pong`. Sent when no frame came for a while (spec section 10). */
    | { t: 'ping' }
    /** `key`: the write key (16 to 64 of `[A-Za-z0-9_-]`); a write that is sent again with its key applies once. */
    | { t: 'write'; id: string; key: string; ops: WriteOp[] }
    /** Asks for a new access token of the connection's session (1c spec section 9.2); it takes a token of the rate. */
    | { t: 'token'; id: string }
    /** Calls the server function `name` (protocol 8). `args` is any JSON value, also null. */
    | { t: 'call'; id: string; name: string; args: unknown }
    /** Subscribes to a channel (protocol 8): `<package>.<name>` or `<package>.<name>:<key>`. The id shares the space of `sub`. */
    | { t: 'chsub'; id: string; channel: string }
    /** Ends a channel subscription. It has no answer and takes no token of the rate. */
    | { t: 'chunsub'; id: string }
    /** Publishes `data` (any JSON value, also null) to the channel of the live subscription `id`. */
    | { t: 'chpub'; id: string; data: unknown }
    /** Watches 1 to 64 collections for commits (protocol 9). The id shares the space of `sub`. */
    | { t: 'watch'; id: string; collections: string[] }
    /** Ends a watch. It has no answer and takes no token of the rate. */
    | { t: 'unwatch'; id: string }

/** The user of a connection, from `ready` (1c spec section 9.2). */
export interface ReadyUser {
    id: string
    role: string
}

/**
 * The session of a connection, from `ready` (1c spec section 9.2). `scopes` is null for a session. `package` and
 * `reason` are those of a session of kind `package`; null for each other kind.
 */
export interface ReadyAuth {
    /** `share` for a share connection (2d spec section 14.5), whose `ready.user` is null. */
    kind: 'user' | 'api_token' | 'impersonation' | 'package' | 'share'
    mfa: boolean
    scopes: string[] | null
    package: string | null
    reason: string | null
}

/** A name of a watch that the server does not watch, and why (`unknown_collection`, `not_allowed`). */
export interface RefusedWatch {
    collection: string
    code: string
    message: string
}

export interface ErrorBody {
    code: string
    message: string
    /** The field at fault, when one field is (`invalid_row`, `rejected`, `conflict` of a unique index on one field). */
    field?: string
    /** The app's code of `rejected`. */
    reason?: string
    /** The sequence number of the last commit of a call that failed after it wrote. Only a `callResult` has it. */
    seq?: number
}

/** The limits of the server that `ready` tells (spec section 5). */
export interface WireLimits {
    /** The largest text frame that the server takes, in bytes. A larger one closes the socket with 1009. */
    maxFrameBytes: number
    maxLimit: number
    maxSnapshotRows: number
    maxSubscriptions: number
    /** How long the server keeps a write key, in seconds. */
    writeKeyRetentionSeconds: number
    /** The messages per second that the connection may send in the long run; the client paces `sub` and `write` by it. */
    ratePerSecond: number
    /** The messages that the connection may send in a burst; `hello` takes one. */
    rateBurst: number
    /** The most values of one key subscription. Optional: a server that does not tell it has 10 000. */
    keyValues?: number
    /** The most bytes of value text of one key subscription. Optional: a server that does not tell it has 1 MiB. */
    keySetBytes?: number
    /**
     * The most values of all key subscriptions of one connection. Optional and informative: the client does not split
     * by it (the key sets of one connection have no shared owner); the server refuses a value past it with
     * `invalid_keys` and `limit: "connection"`, and the client refuses only the values of that frame.
     */
    connectionKeyValues?: number
    /** The longest time that a server function runs, in ms. */
    callLimitMs: number
    /** The most calls of one connection that have no answer yet. */
    maxCallsInFlight: number
    /** The most channel subscriptions of one connection. */
    maxChannels: number
    /** The largest message that a client can publish to a channel, in bytes. */
    maxChannelBytes: number
    /** The most open Yjs documents of one connection (`yjs.maxDocumentsPerConnection`). */
    maxDocuments: number
    /** The largest Yjs update that the client sends whole after the first diff of a document, in bytes. */
    maxUpdateBytes: number
    /** The most data bytes of one chunk of a binary Yjs frame. */
    chunkBytes: number
    /** The chunks that a sender sends with no `chunk_ack`. */
    chunkWindow: number
    /** The largest chunked transfer, in bytes. */
    maxTransferBytes: number
    /** The binary frames per second that the connection may send in the long run. */
    yjsRatePerSecond: number
    /** The binary frames that the connection may send in a burst. */
    yjsRateBurst: number
}

export type ServerMessage =
    | {
          t: 'ready'
          protocol: number
          seq: number
          schemaVersion: string
          session: string
          resumed: boolean
          /** The server's clock in ms since the Unix epoch, read after `seq`: the queue measures the age of a write key with it. */
          time: number
          /** The user of the connection and the role that `hello` read (1c spec section 9.2); null for a share connection
           * (2d spec section 14.5), and only with `auth.kind` `share`. */
          user: ReadyUser | null
          /** The server's tag of the user; null for an impersonation session. It identifies the account: do not log it. */
          userTag?: string | null
          /** The kind of the session, its MFA state and the scopes of an API token (1c spec section 9.2). */
          auth: ReadyAuth
          limits: WireLimits
      }
    /** The answer to a `token` frame: a new access token of the session, and its expiry in ms (1c spec section 9.2). */
    | { t: 'token'; id: string; token: string; expiresAt: number }
    /** The answer to `ping`. */
    | { t: 'pong' }
    /**
     * `until`: the end of the window of an ordered sub, when it has one; absent for an open window and for a sub with no order.
     * `expanded`: only for a sub with `expand`, one entry for each node, in breadth-first order.
     * `ignored`: only for a sub with `search`, the terms of its text that the analyzer ignores (with `trigram`, a term of
     * 1 or 2 characters), in the order of the text; absent when there is none.
     */
    | { t: 'snapshot'; sub: string; rows: Row[]; seq: number; until?: UntilValue; expanded?: ExpandedNode[]; ignored?: string[] }
    /**
     * The answer to a `sub` with `since`: what changed for the subscription after `since`, up to `seq`.
     * The client upserts `rows` and removes each id of `deletes` that the subscription holds (an id that
     * it does not hold is nothing). Both are in `id` order, and no id is in both. `expanded`: the related rows
     * of `rows`, for a sub with `expand`.
     */
    | { t: 'delta'; sub: string; since: number; seq: number; rows: Row[]; deletes: string[]; expanded?: ExpandedNode[] }
    /** `expanded`: on an `insert` or `update` of a sub with `expand`, when the server computed one (2b spec section 10.3). */
    | { t: 'change'; sub: string; seq: number; event: 'insert'; row: Row; expanded?: ExpandedNode[] }
    | { t: 'change'; sub: string; seq: number; event: 'update'; row: Row; expanded?: ExpandedNode[] }
    | { t: 'change'; sub: string; seq: number; event: 'delete'; id: string }
    /**
     * The answer to a `keys` with `add` (2b spec section 9.4). `values`: the added values that were not in the set.
     * `full`: `rows` are all the rows of those values, and the client replaces what it held for them. Else `rows`
     * and `deletes` are the delta after the `keys`'s `since`; `deletes` can name rows of other values of the set.
     */
    | { t: 'keyed'; sub: string; n: number; seq: number; values: string[]; rows: Row[]; deletes?: string[]; full: boolean; expanded?: ExpandedNode[] }
    | { t: 'commit'; seq: number }
    /** The groups of an aggregate, in full; also the answer to an `agg` that the client sends again after a reconnect. */
    | { t: 'aggSnapshot'; agg: string; seq: number; groups: AggregateGroup[] }
    /** What changed in an aggregate: the groups to upsert (new, or with other values) and the keys of the groups that are gone. */
    | { t: 'aggChange'; agg: string; seq: number; upserts: AggregateGroup[]; deletes: Scalar[][] }
    | { t: 'writeResult'; id: string; ok: true; seq: number }
    | { t: 'writeResult'; id: string; ok: false; error: ErrorBody }
    /** The answer to a `call` (protocol 8). `seq`: the last commit of the call, when it wrote; the answer comes after that commit. */
    | { t: 'callResult'; id: string; ok: true; value: unknown; seq?: number }
    | { t: 'callResult'; id: string; ok: false; error: ErrorBody }
    /** The channel subscription `id` is live (protocol 8). */
    | { t: 'chready'; id: string }
    /** A message of a channel. `from`: the user id of the sender, null for server code. `at`: the server's clock, in ms. */
    | { t: 'chmsg'; id: string; data: unknown; from: string | null; at: number }
    /** `dropped` messages of the channel were dropped because the queue was full; it comes before the next `chmsg`. */
    | { t: 'chgap'; id: string; dropped: number }
    /** The server ended the channel subscription `id`. `code`: such as `not_allowed` or `not_found`. */
    | { t: 'chclosed'; id: string; code: string; message: string }
    /** The watch `id` is live for each name that `refused` does not have (protocol 9). */
    | { t: 'watching'; id: string; refused: RefusedWatch[] }
    /** A commit changed these collections of the watch `id`. */
    | { t: 'changed'; id: string; collections: string[] }
    /**
     * `id`: the id of the message that failed. For a `keys` it is the subscription's id, and `n` is the `n` of
     * that `keys`; an error with a key subscription's id and no `n` is about the `sub` (it ended).
     */
    | { t: 'error'; code: string; message: string; id?: string; n?: number; limit?: ErrorLimit; supported?: { min: number; max: number } }

/**
 * The error codes that the server sends, in an `error` frame or in a failed `writeResult`.
 * `too_many_rows`: the snapshot of any subscription holds at most 10 000 rows, and the live subscriptions
 * of one connection hold at most 100 000 snapshot rows in total; the server refuses a `sub` beyond
 * either. A subscription to a collection whose read rule has `exists` also ends when it grows past
 * 10 000 rows. Narrow the filter, or page with `orderBy` and `limit`.
 * `invalid_order`: the server cannot serve the order of a `sub`: an unknown, `json` or hidden field, a
 * field in two terms, more than 3 terms, or a `limit` outside 1 to 1000.
 * `too_many_subscriptions`: a connection holds at most 100 live subscriptions; the server refuses a
 * `sub` beyond them. An `unsub` frees a slot.
 * `rate_limited`: the connection sent more messages than its rate allows (50 a second, a burst of 200);
 * the server refuses that message and keeps the connection. `unsub` and `ping` are never refused.
 * `too_many_connections`: the user holds the most connections that the server allows (32 by default);
 * the server then closes the socket with 1013 and the client tries again with its back-off.
 * `invalid_aggregate`: the server refuses an `agg` (an unknown field, a field with a read rule, a kind that the
 * function cannot take, a bad measure name, too many group fields or measures).
 * `too_many_groups`: an aggregate has more than 1000 groups, or an answer over 1 MiB, at its snapshot or later (then it ends).
 * `aggregate_overflow`: an int `sum` or `avg` is outside +-(2^53 - 1), at its snapshot or later (then it ends).
 * `too_many_aggregates`: a connection holds at most 16 aggregates. An `unsub` frees one.
 * `unsupported_protocol`: the server does not serve the protocol version of this client. The connection
 * stops and does not reconnect: the app must be reloaded or updated.
 * `invalid_expand`: the server refuses a path of a `sub`'s `expand` (an unknown or ambiguous segment, a link
 * field with a read rule, a back-relation over a field with no index, a path that is too deep or too long).
 * `invalid_keys`: the server refuses the field or the values of a key subscription (a value that is not a ULID,
 * an empty `values` in `sub`, more than 10 000 values or 1 MiB of value text, a field that is not allowed).
 * `forbidden`: the user may not read what a `keys` asks for.
 * `server_busy`: the server did not do the request now (for a read: it stopped it to free its WAL; for a write: no
 * runtime of server code was free in time). The client sends a `sub`, a `keys` frame, an `agg` or a `write` again, 5
 * times at most in a row, and then the app gets the error. A write of the offline queue stays in the queue and goes
 * again until it gets an answer that it can keep (`TRANSIENT_CODES`).
 * `write_too_large`: the old and new values of the rows that the write changes are over the server's
 * `writes.maxChangeBytes`; nothing is written. The client does not send the write again.
 * `rejected`: server code refused the write (`reject(code, message, { field })`): `reason` is the app's code, the
 * message is the app's, and `field` names the field at fault when there is one. The write key keeps the answer.
 * `hook_timeout`: a hook of the write ran past its limit; `reason` is the name of that limit (`record`, `commit`,
 * `transaction`, `guard`, `hook_wall`, ...). The server does not keep it with the write key, but the client does not
 * send the write again: the hook limits count CPU time, so the same write runs past the same limit again. The app gets
 * the error at once, and a write of the offline queue goes to the refused list. `server_error`: server code failed (a
 * throw, the memory limit); the message is fixed text. The server does not keep it either, and the client does not send
 * the write again (a hook that throws throws again): the app gets the error.
 * `invalid_search` (protocol 6): the server refuses the `search` of a `sub`: the collection has no search index; the sub
 * has `keys`, `expand` or `until`, or lacks `orderBy` or `limit`; the text is longer than 256 bytes, has a NUL or more
 * than 16 pieces; a name of `fields` or `snippets` is not a field of the index or is there two times; `fields` is
 * empty; more than 2 snippets; `tokens` outside 1 to 64. A search also gets `too_many_rows` with the limit `search`
 * when it reads too many rows (only another text cures it), and `too_many_subscriptions` past 8 searches on a connection.
 */
export type ServerErrorCode =
    | 'invalid_message'
    | 'not_ready'
    | 'unknown_collection'
    | 'invalid_expression'
    | 'invalid_order'
    | 'rule_denied'
    // A write of the built-in collection `audit`: only the server core writes the audit log.
    | 'audit_read_only'
    // A subscription or an aggregate of the built-in collection `audit` with no `collection _eq` in its filter.
    | 'audit_collection_required'
    | 'invalid_row'
    // A row above the store limit of 16 MiB; `field` is its largest field, when one is known.
    | 'row_too_large'
    // The answer that the key of a job write stores is above the store limit.
    | 'answer_too_large'
    | 'rejected'
    | 'server_error'
    // A function of a `call` (`rpc.define`) passed the memory limit of the call.
    | 'out_of_memory'
    | 'hook_timeout'
    | 'write_too_large'
    | 'not_found'
    | 'conflict'
    | 'storage'
    | 'too_many_rows'
    | 'too_many_subscriptions'
    | 'too_many_connections'
    | 'too_many_groups'
    | 'aggregate_overflow'
    | 'too_many_aggregates'
    | 'invalid_aggregate'
    | 'invalid_expand'
    | 'invalid_keys'
    | 'invalid_search'
    | 'forbidden'
    | 'rate_limited'
    | 'server_busy'
    | 'unsupported_protocol'
    // The schema version or the build of this client is not the one that the server serves now; the close 4005 follows.
    | 'generation_changed'
    // 1c spec section 9.3: the refusals of a `hello` token (close 4002 or 4003), and of a frame that the session cannot send.
    | 'invalid_token'
    | 'token_expired'
    | 'session_ended'
    | 'user_disabled'
    | 'insufficient_scope'
    | 'not_allowed'
    // Protocol 8, the answers to a `call`.
    | 'unknown_function'
    | 'too_many_calls'
    | 'result_too_large'
    | 'id_in_use'
    // Protocol 8, the refusals of a `chsub` and a `chpub`.
    | 'unknown_channel'
    | 'invalid_channel_key'
    | 'too_many_channels'
    | 'not_subscribed'
    | 'message_too_large'
    // A swap of the server code or the stop of a Rust package took the channel away or changed it (`chclosed`).
    | 'channel_changed'

export class FerrobaseError extends Error {
    /**
     * A `ServerErrorCode`, or a code of the client: `offline`, `aborted` (a sign-in in this browser came before the
     * server answered a sign-out, which gave way; the session can still be live), `invalid_url` (`new WebSocket` refused
     * the URL: the connection stopped for good), `unknown_outcome`,`frame_too_large` (a write
     * or a `where` whose frame is larger than the server takes, which `ready.limits.maxFrameBytes` tells),
     * `unsupported_expression`
     * (a `where` that the adapter cannot send), `kind_mismatch` (a `where` that compares values of two kinds: text,
     * number, boolean), `unsupported_order` (an order that the adapter cannot
     * send: a term that is not one field, a `locale` or `custom` text order, or more than 1000 rows),
     * `unregistered_collection` (an expand path names a collection that is not registered with
     * `createFerrobaseCollection` on the connection), `invalid_expand` also from the client (a
     * path that the registered collections cannot follow), `incomplete_connection` (reported once: a wrapper of a
     * connection has no `onReady` or no `onClose`, so the related rows lose retry and recovery).
     *
     * The codes of the offline write queue (`connect({ queue })`): `queue_full` (the queue holds `MAX_QUEUE_ENTRIES`
     * writes or `MAX_QUEUE_BYTES`), `queue_storage` (the storage refused the write, or the open, the load, a removal or
     * the close failed; also reported one time), `signed_out` (`signOut()` ended the write before the server answered),
     * `user_changed` (an auth refresh gave the session of another user: nothing is sent with that token),
     * `discarded` (the app called `queue.discard`), `closed` (`close()` ended the connection before the server answered;
     * the write stays in the store; a subscription that waits for its first answer gets it too, and the adapters then
     * end its load with no rows and no error), `discard_refused` (`queue.discard` of a write that is on the wire), `not_queued`
     * (`queue.answered` of an object that the queue does not know), and, reported one time through `onProtocolError`:
     * `queue_unavailable` (no usable storage: the queue runs in `memory` mode), `queue_format` (a store of another
     * format was deleted) and `queue_purged` (the stores of other users were deleted).
     */
    readonly code: string
    /**
     * The limit that refused the frame, for `too_many_rows` and for an `invalid_keys` that a limit caused (2b spec
     * section 8): `answer` (fewer values in one frame cure it), `subscription`, `connection` or `set`; `search` for a search
     * that reads too many rows (1d spec section 8.7: only another text cures it). Absent otherwise.
     */
    readonly limit?: ErrorLimit
    /** The field at fault of a failed write, when one field is: a form puts the error on that field. */
    readonly field?: string
    /** The app's code of a `rejected` write, or why a step-up grant of an operator call does not pass. */
    readonly reason?: string
    /** The last commit of a `call` that failed after it wrote: the changes up to this number are stored. */
    readonly seq?: number
    /** The `detail` object of an auth route's error answer, when it has one: for example `{ package, reason, message }`
     * of an `offboard_refused`. */
    readonly detail?: Record<string, unknown>

    constructor(
        code: string,
        message: string,
        limit?: ErrorLimit,
        detail?: { field?: string; reason?: string; seq?: number; detail?: Record<string, unknown> }
    ) {
        super(message)
        this.name = 'FerrobaseError'
        this.code = code
        if (limit !== undefined) {
            this.limit = limit
        }
        if (detail?.field !== undefined) {
            this.field = detail.field
        }
        if (detail?.reason !== undefined) {
            this.reason = detail.reason
        }
        if (detail?.seq !== undefined) {
            this.seq = detail.seq
        }
        if (detail?.detail !== undefined) {
            this.detail = detail.detail
        }
    }
}

/** The limits that an `error` can name (2b spec section 8; `search`: 1d spec section 8.7). */
export type ErrorLimit = 'answer' | 'subscription' | 'connection' | 'set' | 'search'

const ERROR_LIMITS: ReadonlySet<string> = new Set(['answer', 'subscription', 'connection', 'set', 'search'])

function isErrorLimit(value: unknown): value is ErrorLimit {
    return typeof value === 'string' && ERROR_LIMITS.has(value)
}

function isScalarValue(value: unknown): value is Scalar {
    return value === null || typeof value === 'string' || typeof value === 'boolean' || (typeof value === 'number' && Number.isFinite(value))
}

/**
 * The deepest nesting of arrays and objects that a `json` value may have: `[[1]]` is 2 deep, a plain
 * value 0. The server has the same limit (`MAX_JSON_DEPTH` in ferrobase-data).
 */
export const MAX_JSON_DEPTH = 64

/** From this magnitude on, JavaScript writes a number with an exponent (`1e+21`), not as an integer. */
const EXPONENT_FROM = 1e21

/**
 * True for a number of a json value that the server takes: an integer that JavaScript writes as an
 * integer must be a safe integer, as the server checks (a parsed literal beyond 2^53 has already lost
 * its value, so the server would store another number than the one that was written).
 */
function isJsonNumber(value: number): boolean {
    return Number.isFinite(value) && !(Number.isInteger(value) && Math.abs(value) > Number.MAX_SAFE_INTEGER && Math.abs(value) < EXPONENT_FROM)
}

/**
 * True for a value that JSON carries as it is: a scalar, or an array or a plain object of such values,
 * with no cycle and nested at most `MAX_JSON_DEPTH` deep, whose numbers the server takes
 * (`isJsonNumber`). `depth` is the nesting of `value` itself.
 */
function isJsonValue(value: unknown, depth: number, parents: Set<object>): boolean {
    if (typeof value === 'number') {
        return isJsonNumber(value)
    }
    if (isScalarValue(value)) {
        return true
    }
    if (typeof value !== 'object' || value === null || parents.has(value) || depth > MAX_JSON_DEPTH) {
        return false
    }
    const items = Array.isArray(value)
        ? value
        : Object.getPrototypeOf(value) === Object.prototype || Object.getPrototypeOf(value) === null
          ? Object.values(value)
          : null
    if (items === null) {
        return false
    }
    parents.add(value)
    const ok = items.every((item) => isJsonValue(item, depth + 1, parents))
    parents.delete(value)
    return ok
}

/**
 * The first field of a row or a set whose value the server cannot store, or null when every value fits.
 * A field in `jsonFields` takes any JSON value; any other field takes a scalar only.
 */
export function invalidField(row: Record<string, unknown>, jsonFields: ReadonlySet<string>): string | null {
    for (const [field, value] of Object.entries(row)) {
        const ok = jsonFields.has(field) ? isJsonValue(value, 1, new Set()) : isScalarValue(value)
        if (!ok) {
            return field
        }
    }
    return null
}

/**
 * An `invalid_row` error for the first operation with a value that the server cannot store: a value
 * that is not a string, a finite number, a boolean or null, except that a field in `jsonFields` takes
 * any JSON value (an array or a plain object as well) whose numbers the server takes.
 */
export function checkWriteOps(ops: readonly WriteOp[], jsonFields: ReadonlySet<string>): FerrobaseError | null {
    for (const op of ops) {
        const values = op.op === 'insert' ? op.row : op.op === 'update' ? op.set : null
        const field = values === null ? null : invalidField(values, jsonFields)
        if (field !== null) {
            const allowed = jsonFields.has(field)
                ? `a JSON value nested at most ${MAX_JSON_DEPTH} deep whose numbers a JavaScript number holds exactly`
                : 'a string, a finite number, a boolean or null'
            return new FerrobaseError('invalid_row', `collection "${op.collection}": field "${field}" must be ${allowed}`)
        }
    }
    return null
}

type Obj = Record<string, unknown>

function isObj(value: unknown): value is Obj {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isRow(value: unknown): value is Row {
    return isObj(value)
}

function isRows(value: unknown): value is Row[] {
    return Array.isArray(value) && value.every(isRow)
}

function isStrings(value: unknown): value is string[] {
    return Array.isArray(value) && value.every((item: unknown) => typeof item === 'string')
}

function isRefused(value: unknown): value is RefusedWatch[] {
    return (
        Array.isArray(value) &&
        value.every((item: unknown) => isObj(item) && typeof item.collection === 'string' && typeof item.code === 'string' && typeof item.message === 'string')
    )
}

function isScalars(value: unknown): value is Scalar[] {
    return Array.isArray(value) && value.every(isScalarValue)
}

function isKeys(value: unknown): value is Scalar[][] {
    return Array.isArray(value) && value.every(isScalars)
}

function isExpandedNode(value: unknown): value is ExpandedNode {
    return (
        isObj(value) &&
        typeof value.path === 'string' &&
        typeof value.collection === 'string' &&
        isRows(value.rows) &&
        (value.capped === undefined || isStrings(value.capped))
    )
}

function isGroup(value: unknown): value is AggregateGroup {
    return isObj(value) && isScalars(value.key) && isObj(value.values) && Object.values(value.values).every(isScalarValue)
}

function isGroups(value: unknown): value is AggregateGroup[] {
    return Array.isArray(value) && value.every(isGroup)
}

function parseErrorBody(value: unknown): ErrorBody | null {
    if (!isObj(value) || typeof value.code !== 'string' || typeof value.message !== 'string') {
        return null
    }
    const { field, reason, seq } = value
    if (
        (field !== undefined && typeof field !== 'string') ||
        (reason !== undefined && typeof reason !== 'string') ||
        (seq !== undefined && typeof seq !== 'number')
    ) {
        return null
    }
    return {
        code: value.code,
        message: value.message,
        ...(field === undefined ? {} : { field }),
        ...(reason === undefined ? {} : { reason }),
        ...(seq === undefined ? {} : { seq }),
    }
}

/** Checks the shape of one server frame. Returns null for a frame that is not valid. */
export function parseServerMessage(text: string): ServerMessage | null {
    let json: unknown
    try {
        json = JSON.parse(text)
    } catch {
        return null
    }
    if (!isObj(json)) {
        return null
    }
    switch (json.t) {
        case 'ready': {
            const limits = parseLimits(json.limits)
            const auth = parseReadyAuth(json.auth)
            // A share connection has no user, and only it (2d spec section 14.5).
            const share = auth?.kind === 'share'
            const user = share && json.user === null ? null : parseReadyUser(json.user)
            const userOk = share ? json.user === null : user !== null
            return typeof json.protocol === 'number' &&
                typeof json.seq === 'number' &&
                typeof json.schemaVersion === 'string' &&
                typeof json.session === 'string' &&
                typeof json.resumed === 'boolean' &&
                typeof json.time === 'number' &&
                Number.isFinite(json.time) &&
                userOk &&
                auth &&
                limits
                ? {
                      t: 'ready',
                      protocol: json.protocol,
                      seq: json.seq,
                      schemaVersion: json.schemaVersion,
                      session: json.session,
                      resumed: json.resumed,
                      time: json.time,
                      user,
                      ...(typeof json.userTag === 'string' ? { userTag: json.userTag } : {}),
                      auth,
                      limits,
                  }
                : null
        }
        case 'token':
            return typeof json.id === 'string' && typeof json.token === 'string' && typeof json.expiresAt === 'number'
                ? { t: 'token', id: json.id, token: json.token, expiresAt: json.expiresAt }
                : null
        case 'pong':
            return { t: 'pong' }
        case 'commit':
            return typeof json.seq === 'number' ? { t: 'commit', seq: json.seq } : null
        case 'snapshot':
            return parseSnapshot(json)
        case 'delta': {
            const expanded = parseExpanded(json.expanded)
            return typeof json.sub === 'string' &&
                typeof json.since === 'number' &&
                typeof json.seq === 'number' &&
                isRows(json.rows) &&
                isStrings(json.deletes) &&
                expanded !== null
                ? { t: 'delta', sub: json.sub, since: json.since, seq: json.seq, rows: json.rows, deletes: json.deletes, ...expanded }
                : null
        }
        case 'change':
            return parseChange(json)
        case 'keyed':
            return parseKeyed(json)
        case 'aggSnapshot':
            return typeof json.agg === 'string' && typeof json.seq === 'number' && isGroups(json.groups)
                ? { t: 'aggSnapshot', agg: json.agg, seq: json.seq, groups: json.groups }
                : null
        case 'aggChange':
            return typeof json.agg === 'string' && typeof json.seq === 'number' && isGroups(json.upserts) && isKeys(json.deletes)
                ? { t: 'aggChange', agg: json.agg, seq: json.seq, upserts: json.upserts, deletes: json.deletes }
                : null
        case 'writeResult':
            return parseWriteResult(json)
        case 'callResult':
            return parseCallResult(json)
        case 'chready':
            return typeof json.id === 'string' ? { t: 'chready', id: json.id } : null
        case 'chmsg':
            return typeof json.id === 'string' &&
                'data' in json &&
                (json.from === null || typeof json.from === 'string') &&
                typeof json.at === 'number'
                ? { t: 'chmsg', id: json.id, data: json.data, from: json.from, at: json.at }
                : null
        case 'chgap':
            return typeof json.id === 'string' && typeof json.dropped === 'number' ? { t: 'chgap', id: json.id, dropped: json.dropped } : null
        case 'chclosed':
            return typeof json.id === 'string' && typeof json.code === 'string' && typeof json.message === 'string'
                ? { t: 'chclosed', id: json.id, code: json.code, message: json.message }
                : null
        case 'watching':
            return typeof json.id === 'string' && isRefused(json.refused) ? { t: 'watching', id: json.id, refused: json.refused } : null
        case 'changed':
            return typeof json.id === 'string' && isStrings(json.collections) ? { t: 'changed', id: json.id, collections: json.collections } : null
        case 'error':
            if (typeof json.code !== 'string' || typeof json.message !== 'string') {
                return null
            }
            return parseError(json, json.code, json.message)
        default:
            return null
    }
}

function parseReadyUser(value: unknown): ReadyUser | null {
    if (!isObj(value) || typeof value.id !== 'string' || typeof value.role !== 'string') {
        return null
    }
    return { id: value.id, role: value.role }
}

const SESSION_KINDS: ReadonlySet<unknown> = new Set(['user', 'api_token', 'impersonation', 'package', 'share'])

function isTextOrNull(value: unknown): value is string | null {
    return value === null || typeof value === 'string'
}

function isSessionKind(value: unknown): value is ReadyAuth['kind'] {
    return SESSION_KINDS.has(value)
}

function parseReadyAuth(value: unknown): ReadyAuth | null {
    if (!isObj(value) || !isSessionKind(value.kind) || typeof value.mfa !== 'boolean') {
        return null
    }
    const { scopes } = value
    if (scopes !== null && !isStrings(scopes)) {
        return null
    }
    if (!isTextOrNull(value.package) || !isTextOrNull(value.reason)) {
        return null
    }
    return { kind: value.kind, mfa: value.mfa, scopes, package: value.package, reason: value.reason }
}

/** The seven Yjs limits of `ready.limits` (2d spec section 19). Each is required and a positive safe integer, as each
 * other required limit is except `ratePerSecond`, which may be 0 (`parseLimits`). */
type YjsWireLimits = Pick<WireLimits, 'maxDocuments' | 'maxUpdateBytes' | 'chunkBytes' | 'chunkWindow' | 'maxTransferBytes' | 'yjsRatePerSecond' | 'yjsRateBurst'>

function parseYjsLimits(value: Obj): YjsWireLimits | null {
    const { maxDocuments, maxUpdateBytes, chunkBytes, chunkWindow, maxTransferBytes, yjsRatePerSecond, yjsRateBurst } = value
    if (
        !isPositiveCount(maxDocuments) ||
        !isPositiveCount(maxUpdateBytes) ||
        !isPositiveCount(chunkBytes) ||
        !isPositiveCount(chunkWindow) ||
        !isPositiveCount(maxTransferBytes) ||
        !isPositiveCount(yjsRatePerSecond) ||
        !isPositiveCount(yjsRateBurst)
    ) {
        return null
    }
    return { maxDocuments, maxUpdateBytes, chunkBytes, chunkWindow, maxTransferBytes, yjsRatePerSecond, yjsRateBurst }
}

function isPositiveCount(value: unknown): value is number {
    return isCount(value) && value > 0
}

function isCount(value: unknown): value is number {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
}

function parseLimits(value: unknown): WireLimits | null {
    if (!isObj(value)) {
        return null
    }
    const { maxFrameBytes, maxLimit, maxSnapshotRows, maxSubscriptions, writeKeyRetentionSeconds, ratePerSecond, rateBurst, callLimitMs, maxCallsInFlight, maxChannels, maxChannelBytes } = value
    const yjs = parseYjsLimits(value)
    if (
        yjs === null ||
        !isPositiveCount(maxFrameBytes) ||
        !isPositiveCount(maxLimit) ||
        !isPositiveCount(maxSnapshotRows) ||
        !isPositiveCount(maxSubscriptions) ||
        !isPositiveCount(writeKeyRetentionSeconds) ||
        // A rate of 0 is a server value: a burst, then no refill (`Limits { rate_per_second: 0 }` in the server's tests).
        !isCount(ratePerSecond) ||
        !isPositiveCount(rateBurst) ||
        !isPositiveCount(callLimitMs) ||
        !isPositiveCount(maxCallsInFlight) ||
        !isPositiveCount(maxChannels) ||
        !isPositiveCount(maxChannelBytes)
    ) {
        return null
    }
    const limits: WireLimits = {
        maxFrameBytes,
        maxLimit,
        maxSnapshotRows,
        maxSubscriptions,
        writeKeyRetentionSeconds,
        ratePerSecond,
        rateBurst,
        callLimitMs,
        maxCallsInFlight,
        maxChannels,
        maxChannelBytes,
        ...yjs,
    }
    // The key limits are optional: a field that is not a positive safe integer is left out (the client then uses its
    // constant). Unknown fields are left out too.
    for (const key of ['keyValues', 'keySetBytes', 'connectionKeyValues'] as const) {
        const limit = value[key]
        if (isPositiveCount(limit)) {
            limits[key] = limit
        }
    }
    return limits
}

function parseSnapshot(json: Obj): ServerMessage | null {
    if (typeof json.sub !== 'string' || typeof json.seq !== 'number' || !isRows(json.rows)) {
        return null
    }
    const snapshot: ServerMessage & { t: 'snapshot' } = { t: 'snapshot', sub: json.sub, rows: json.rows, seq: json.seq }
    if (json.until !== undefined) {
        const until = json.until
        if (!isObj(until) || !('value' in until) || !isScalarValue(until.value)) {
            return null
        }
        snapshot.until = { value: until.value }
    }
    if (json.ignored !== undefined) {
        if (!isStrings(json.ignored)) {
            return null
        }
        snapshot.ignored = json.ignored
    }
    const expanded = parseExpanded(json.expanded)
    return expanded === null ? null : { ...snapshot, ...expanded }
}

/**
 * The field `expanded` of a frame: `{}` when it is absent, `{ expanded }` when it is a list of nodes (copied with
 * their known fields only), and null when it is not valid.
 */
function parseExpanded(value: unknown): { expanded?: ExpandedNode[] } | null {
    if (value === undefined) {
        return {}
    }
    if (!Array.isArray(value) || !value.every(isExpandedNode)) {
        return null
    }
    return {
        expanded: value.map((node: ExpandedNode) =>
            node.capped === undefined ? { path: node.path, collection: node.collection, rows: node.rows } : { path: node.path, collection: node.collection, rows: node.rows, capped: node.capped }
        ),
    }
}

// A `keyed`: `deletes` is there exactly when `full` is false.
function parseKeyed(json: Obj): ServerMessage | null {
    const expanded = parseExpanded(json.expanded)
    if (
        typeof json.sub !== 'string' ||
        typeof json.n !== 'number' ||
        typeof json.seq !== 'number' ||
        !isStrings(json.values) ||
        !isRows(json.rows) ||
        typeof json.full !== 'boolean' ||
        expanded === null
    ) {
        return null
    }
    const base = { t: 'keyed' as const, sub: json.sub, n: json.n, seq: json.seq, values: json.values, rows: json.rows, full: json.full }
    if (json.full) {
        return json.deletes === undefined ? { ...base, ...expanded } : null
    }
    return isStrings(json.deletes) ? { ...base, deletes: json.deletes, ...expanded } : null
}

function parseError(json: Obj, code: string, message: string): ServerMessage | null {
    const error: ServerMessage & { t: 'error' } = { t: 'error', code, message }
    if (typeof json.id === 'string') {
        error.id = json.id
    }
    if (json.n !== undefined) {
        if (typeof json.n !== 'number') {
            return null
        }
        error.n = json.n
    }
    // A limit that this client does not know is left out: the error is then handled as one with no limit.
    if (isErrorLimit(json.limit)) {
        error.limit = json.limit
    }
    if (json.supported !== undefined) {
        const supported = json.supported
        if (!isObj(supported) || typeof supported.min !== 'number' || typeof supported.max !== 'number') {
            return null
        }
        error.supported = { min: supported.min, max: supported.max }
    }
    return error
}

function parseChange(json: Obj): ServerMessage | null {
    if (typeof json.sub !== 'string' || typeof json.seq !== 'number') {
        return null
    }
    if (json.event === 'delete') {
        return typeof json.id === 'string' ? { t: 'change', sub: json.sub, seq: json.seq, event: 'delete', id: json.id } : null
    }
    const expanded = parseExpanded(json.expanded)
    if (expanded === null || !isRow(json.row)) {
        return null
    }
    if (json.event === 'insert') {
        return { t: 'change', sub: json.sub, seq: json.seq, event: 'insert', row: json.row, ...expanded }
    }
    if (json.event === 'update') {
        return { t: 'change', sub: json.sub, seq: json.seq, event: 'update', row: json.row, ...expanded }
    }
    return null
}

function parseCallResult(json: Obj): ServerMessage | null {
    if (typeof json.id !== 'string') {
        return null
    }
    if (json.ok === true && 'value' in json && (json.seq === undefined || typeof json.seq === 'number')) {
        return { t: 'callResult', id: json.id, ok: true, value: json.value, ...(json.seq === undefined ? {} : { seq: json.seq }) }
    }
    const error = parseErrorBody(json.error)
    if (json.ok === false && error) {
        return { t: 'callResult', id: json.id, ok: false, error }
    }
    return null
}

function parseWriteResult(json: Obj): ServerMessage | null {
    if (typeof json.id !== 'string') {
        return null
    }
    if (json.ok === true && typeof json.seq === 'number') {
        return { t: 'writeResult', id: json.id, ok: true, seq: json.seq }
    }
    const error = parseErrorBody(json.error)
    if (json.ok === false && error) {
        return { t: 'writeResult', id: json.id, ok: false, error }
    }
    return null
}
