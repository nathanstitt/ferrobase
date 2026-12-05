import {
    type AggregateGroup,
    checkWriteOps,
    type ClientMessage,
    type ExpandedNode,
    type Expr,
    FerrobaseError,
    type Measure,
    type OrderTerm,
    PROTOCOL_VERSION,
    parseServerMessage,
    type Row,
    type Scalar,
    type ServerMessage,
    type UntilValue,
    type WriteOp,
} from './protocol.ts'
import type { KeyChange } from './key-ledger.ts'
import { type Condition, toWire } from './wire.ts'

/**
 * What a subscription asks the server for. `orderBy` makes it an ordered subscription, a window
 * (spec section 6). `limit` (1 to 1000) is sent only with `orderBy`; the server sets the window's end
 * from it at the first snapshot. `expand` (1 to 16 paths) asks for the related rows of each path (2b spec
 * sections 8 and 10): the answers and the changes carry `expanded`. Leave `expand` out for none. A key
 * subscription is not made with this query: see {@link Connection.subscribeKeys}.
 */
export interface SubscriptionQuery {
    where: Expr | null
    orderBy?: OrderTerm[]
    limit?: number
    expand?: string[]
}

/** The most values of one `add` of a key subscription: a `keys` frame, and the first `sub`, carry at most this many (2b spec section 14). */
export const KEY_ADD_CHUNK = 500

/** The most values of one key subscription on the server. A key set with more values gets a second key subscription (2b spec section 14). */
export const MAX_KEY_VALUES = 10_000

/** The most bytes of value text of one key subscription on the server. A key set with more gets a second key subscription (2b spec section 14). */
export const MAX_KEY_SET_BYTES = 1_048_576

/**
 * What a key subscription asks the server for (2b spec section 9): the rows of a collection whose `field` is one
 * of the values of the set. `field` is `id`, or an indexed relation field with no field read rule. `expand` asks
 * for the related rows of each path, as for a {@link SubscriptionQuery}.
 */
export interface KeyQuery {
    field: string
    expand?: readonly string[]
}

/**
 * An answer for some values of a key subscription: a `snapshot` or a `delta` of its `sub`, or a `keyed`.
 * `values`: the values that the answered frame added (for a `sub`, the values that it carried; for a `keyed`, the
 * values that the server says were new). `n`: the number of that frame, as `onSent` told it; a frame whose `n`
 * is old or unknown is still given with its `n`, and the caller's ledger decides (`KeyLedger.answered`).
 * `full`: `rows` are all the rows of `values`, and they replace what the caller held for them. Else `rows` and
 * `deletes` are what changed after the frame's `since`. `deletes` is there only when `full` is false, and it can
 * name rows of OTHER values of the set: the caller applies a delete only to the holders of this answer's `values`.
 * `seq`: the number that the rows include. `expanded`: the related rows of `rows`, for a key subscription with
 * `expand`.
 */
export interface KeyRows {
    values: string[]
    rows: Row[]
    deletes?: string[]
    full: boolean
    seq: number
    n: number
    expanded?: ExpandedNode[]
}

/**
 * What a key subscription calls. As for {@link SubscriptionHandlers}, a row handler writes to the store before it
 * returns; one that throws is reported (`handler_failed`) and the subscription then has no sequence number (its
 * next `sub` asks for a snapshot).
 *
 * The caller owns the key ledger (`KeyLedger`) and calls its `flush`; the connection tells it when each frame is
 * written (`onSent`) and when each answer arrives (`onRows`).
 */
export interface KeyHandlers {
    /** An answer for some values: see {@link KeyRows}. The caller calls `ledger.answered(values, n)` here. */
    onRows(frame: KeyRows): void
    /** A row that joined the set's rows. `expanded`: its related rows, when the server computed them. */
    onInsert(row: Row, expanded?: ExpandedNode[]): void
    /** A row of the set's rows that changed (also one whose key value moved to another value of the set). */
    onUpdate(row: Row, expanded?: ExpandedNode[]): void
    /** A row that left the set's rows. */
    onDelete(id: string): void
    /**
     * A `sub` or `keys` frame that adds `values` was written to the socket with the number `n`. The numbers of one
     * key subscription rise. The caller calls `ledger.sent(values, n)` here.
     */
    onSent(values: string[], n: number): void
    /**
     * The server refused the `add` of a `keys` frame for good (`invalid_keys`, `too_many_rows`, `forbidden`, or
     * `frame_too_large` from the client): `values` are the values of that frame that the subscription still had.
     * They are not on the server. The subscription stays, with its other values. `rate_limited` and `storage` do
     * not come here: the connection sends those values again.
     */
    onKeysError(error: FerrobaseError, values: string[]): void
    /**
     * A new socket is ready (also the first one, when the key subscription was made before it); it runs before the
     * connection sends the subscription again. `resumed`: the `ready` had `resumed: true`. When it throws, the key
     * subscription ends (`onError` with `handler_failed`). The caller calls `ledger.reset()`, then returns `ledger.flush().add`: every value that
     * it needs now. The connection then sends `sub` with the values that were live on the old socket and the
     * subscription's `since` (resumed), or with every value and no `since` (not resumed), and `keys` for the rest.
     * The prefetch numbers (`since`) that the caller got before a ready that is not resumed are of another
     * session: the caller must not give them to `change` again.
     */
    onReset(resumed: boolean): string[]
    /**
     * The server refused the `sub` or ended the subscription, or the connection stopped for good. The key
     * subscription is over and is not sent again.
     */
    onError(error: FerrobaseError): void
}

/**
 * A key subscription of the connection: one set of values, on one or more server subscriptions (a second one
 * when the set passes {@link MAX_KEY_VALUES} or {@link MAX_KEY_SET_BYTES}).
 */
export interface KeySubscription {
    /**
     * Changes the set: `change` is the result of the caller's `ledger.flush()`. A removed value leaves the set at
     * once: no frame that is written after this call adds it. The changes of one tick (one microtask turn) go out
     * together: one `keys` frame for each chunk of {@link KEY_ADD_CHUNK} added values, and each frame removes up to
     * {@link KEY_ADD_CHUNK} values. A value that is removed and added again while the server may still hold it goes
     * in the `remove` and the `add` of one frame, so that it gets a new answer. `since` gives, for an added value,
     * the `seq` of the frame that prefetched it: values with the same `since` share a frame. The connection sends a
     * `since` only when the socket is resumed or the number came from a frame of the current socket.
     */
    change(change: KeyChange, since?: (value: string) => number | undefined): void
    /** Ends the key subscription: the server's subscriptions end (`unsub`), and no frame of it is sent any more. */
    end(): void
}

/**
 * The end of a window as the first snapshot gave it: its `until`, or `'open'` when it had none (fewer
 * rows matched than the limit, or no limit). The connection sends it in place of the `limit` on every
 * later `sub` of the subscription, so that the window stays the same range.
 */
export type WindowEnd = UntilValue | 'open'

/**
 * What a subscription calls for each frame of the server.
 *
 * Every handler must write its rows to the store synchronously, before it returns: when it returns, the
 * connection counts the frame as applied, and a later reconnect asks the server only for what changed after
 * it. A handler that writes later (after an `await`, in a timer) can lose rows for ever. A handler that
 * throws counts as not applied: the subscription asks for a full snapshot at the next reconnect. A handler
 * that throws must leave the store as it was before the call.
 */
export interface SubscriptionHandlers {
    /**
     * The rows of the subscription, in full. `until` is the end of the window of an ordered
     * subscription (spec section 6), when it has one. `expanded` holds the related rows of `rows` for a
     * subscription with `expand`, one entry for each node, in breadth-first order.
     */
    onSnapshot(rows: Row[], until?: UntilValue, expanded?: ExpandedNode[]): void
    /**
     * After a reconnect, what changed since the last sequence number that the subscription applied
     * (spec section 8): upsert each row of `rows`, and remove each id of `deletes` that the subscription
     * holds. An id that it does not hold is nothing. The store must take both in one commit. `expanded`:
     * the related rows of `rows`, for a subscription with `expand`.
     */
    onDelta(rows: Row[], deletes: string[], expanded?: ExpandedNode[]): void
    /** A row that joined the subscription. `expanded`: its related rows, when the server computed them. */
    onInsert(row: Row, expanded?: ExpandedNode[]): void
    /** A row of the subscription that changed. `expanded`: its related rows, when the server computed them. */
    onUpdate(row: Row, expanded?: ExpandedNode[]): void
    /** A row that left the subscription. */
    onDelete(id: string): void
    /**
     * The server refused the `sub` (for example an unknown collection or a bad filter), or ended it later
     * (`too_many_rows` when the rows pass the server's limit, `storage` when its query failed). The
     * subscription is over: it is not sent again after a reconnect. An error that ends a subscription
     * after its first snapshot (also at its `sub` after a reconnect) also goes to `onProtocolError`, so
     * that the app always learns of it.
     */
    onError?(error: FerrobaseError): void
}

/**
 * What a live aggregate asks the server for (spec section 8): the rows of one collection that `where` keeps,
 * in groups by the values of `groupBy` (0 to 2 fields), with `measures` for each group.
 */
export interface AggregateQuery {
    where: Expr | null
    groupBy: string[]
    measures: Measure[]
}

/**
 * What an aggregate calls for each frame of the server. As for a subscription, a handler must write to the
 * store before it returns, and a handler that throws is reported (`handler_failed`) and does not stop the
 * connection. An aggregate has no sequence number: after every reconnect the connection sends the `agg` again
 * and `onSnapshot` gets the groups in full, so the app replaces its groups with them.
 */
export interface AggregateHandlers {
    /** All the groups of the aggregate: the first answer, and the answer to each `agg` that the connection sends again. */
    onSnapshot(groups: AggregateGroup[]): void
    /**
     * What changed since the last frame: upsert each group of `upserts` (a new group, or a group with other values) and
     * remove each key of `deletes` that the aggregate holds. Only after `onSnapshot` of the same `agg` frame.
     */
    onChange(upserts: AggregateGroup[], deletes: Scalar[][]): void
    /**
     * The server refused the `agg` (`invalid_aggregate`, `too_many_groups`, `aggregate_overflow`, `too_many_aggregates`,
     * `too_many_subscriptions`, `unknown_collection`, `invalid_expression`) or ended it later (`too_many_groups` or
     * `aggregate_overflow` after a change), or the connection stopped for good. The aggregate is over: it is not sent
     * again after a reconnect. An error after its first snapshot also goes to `onProtocolError`.
     */
    onError?(error: FerrobaseError): void
}

export type ConnectionStatus = 'connecting' | 'open' | 'closed'

export interface WriteOptions {
    /** The fields of the written collection that are `json` fields: only they take an array or an object. None when left out. */
    jsonFields?: ReadonlySet<string>
}

const NO_JSON_FIELDS: ReadonlySet<string> = new Set()

export interface Connection {
    /**
     * Subscribes to the rows of a collection that `query` selects; the result ends the subscription. On a connection
     * that is closed for good (`close()`, or a refusal of the server) it fails at once: `onError` gets the error
     * (`offline` after `close()`), and nothing is sent. The same holds for `aggregate`.
     */
    subscribe(collection: string, query: SubscriptionQuery, handlers: SubscriptionHandlers): () => void
    /**
     * Starts a key subscription of a collection (2b spec section 9) with no values; the caller adds them with
     * {@link KeySubscription.change}. The first change of the set goes out as a `sub` with `keys` (at most
     * {@link KEY_ADD_CHUNK} values; the rest in `keys` frames after it). On a connection that is closed for good it
     * fails at once: `onError` gets the error, and nothing is sent.
     */
    subscribeKeys(collection: string, query: KeyQuery, handlers: KeyHandlers): KeySubscription
    /**
     * Starts a live aggregate of a collection (added in protocol 2); the result ends it and tells the server (`unsub`). The `agg`
     * frame goes through the paced send queue as a `sub` does, and after every reconnect the connection sends it again with
     * a new id. A server that does not serve protocol 3 refuses the connection (`unsupported_protocol`): `onError` gets that.
     */
    aggregate(collection: string, query: AggregateQuery, handlers: AggregateHandlers): () => void
    /** Resolves when the write is settled, rejects with a FerrobaseError. */
    write(ops: WriteOp[], options?: WriteOptions): Promise<void>
    status(): ConnectionStatus
    close(): void
}

/**
 * How long a write waits, counted from its creation, in every state of the connection (open with no
 * answer, connecting, closed and waiting to retry). Then it rejects: `unknown_outcome` if it was sent at
 * least once, `offline` if never. A write that the server answered with `ok` resolves then. It must stay
 * below the server's write key retention (7 days by default, at least 1 day).
 */
export const MAX_WRITE_WAIT_MS = 60_000

/**
 * The client sends `ping` when it got no frame for this long (spec section 10). A browser does not show
 * the WebSocket pings of the server to JavaScript, so this message is how a page finds a dead socket (a phone
 * that changed networks). The server closes a connection that sent nothing for 75 s.
 */
export const PING_AFTER_MS = 25_000

/**
 * The time after the `ping` in which some frame (a `pong` is the usual one) must come. Else the client
 * treats the socket as dead: it closes it and connects again, with the back-off of {@link RECONNECT_DELAYS_MS}.
 */
export const PONG_TIMEOUT_MS = 10_000

/** The largest frame in bytes that the server takes, as the client assumes before the first `ready` tells the real limit. */
export const DEFAULT_MAX_FRAME_BYTES = 1_048_576

/** A new write key: 16 random bytes as 32 lowercase hex characters. `crypto.getRandomValues` also works outside a secure context. */
export function newWriteKey(): string {
    const bytes = new Uint8Array(16)
    crypto.getRandomValues(bytes)
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('')
}

export interface ConnectOptions {
    url: string
    userId: string
    /** How long a write waits for the reconnect ({@link MAX_WRITE_WAIT_MS}). A test seam. */
    maxWriteWaitMs?: number
    /**
     * Frames that are not valid, errors that answer no message, and each error that ends a subscription
     * after its first snapshot (in addition to that subscription's `onError`).
     */
    onProtocolError?(error: FerrobaseError): void
    /** Makes the socket. A test seam, to control the order of frames and of closes. */
    webSocketFactory?: (url: string) => WebSocket
    /** The silence before the client sends `ping` ({@link PING_AFTER_MS}). A test seam. */
    pingAfterMs?: number
    /** The time to wait for a frame after the `ping` ({@link PONG_TIMEOUT_MS}). A test seam. */
    pongTimeoutMs?: number
    /** A number from 0 (included) to 1 (not included) for the jitter of each back-off. `Math.random` when left out. A test seam. */
    random?: () => number
    /** The time in ms for the pacing of frames. `Date.now` when left out. A test seam. */
    now?: () => number
    /**
     * The limits of one key subscription: `values` ({@link MAX_KEY_VALUES}) and `bytes` ({@link MAX_KEY_SET_BYTES}).
     * A key set that would pass one gets another key subscription. A test seam.
     */
    keyLimits?: { values?: number; bytes?: number }
}

interface Subscription {
    collection: string
    query: SubscriptionQuery
    // The JSON form of `query.where` (spec section 5), written once when the subscription is made. Every `sub` of the
    // subscription (after a reconnect too) sends this value; `query.where` stays the client's tree and is never written over.
    where: Condition | null
    // The end of the window from its first snapshot; null before it, and for a sub with no order.
    end: WindowEnd | null
    handlers: SubscriptionHandlers
    // The id of the current `sub` on the wire. A new one is made after each reconnect.
    wireId: string | null
    // Its first snapshot has come (on any socket): an error that ends it then is always reported.
    established: boolean
    // INVARIANT: the store holds every row of this subscription as of `appliedSeq`, with every change
    // of every commit at or below it applied (null: no such number is known, so the next `sub` asks
    // for a snapshot). It is set from the `seq` of a `snapshot` or `delta` after its handler returned,
    // and the handler writes its rows to the store before it returns. Then each `commit` frame raises
    // it, but only while `answered` is true: the server sends the `change` frames of a commit before
    // its `commit` frame, so at that frame every change of the commit has gone through the handlers.
    // A socket that closes between the `change` frames of a commit and its `commit` frame leaves it at
    // the last complete commit. A handler that throws sets it to null. A number that is too high would
    // make the next delta skip changes for ever; one that is too low only repeats some rows.
    appliedSeq: number | null
    // The answer to the `sub` on the current socket (a `snapshot` or a `delta`) has come.
    answered: boolean
}

interface LiveAggregate {
    collection: string
    query: AggregateQuery
    // The JSON form of `query.where`, written once when the aggregate is made, as for a subscription.
    where: Condition | null
    handlers: AggregateHandlers
    // The id of the current `agg` on the wire. A new one is made after each reconnect.
    wireId: string | null
    // Its first snapshot has come (on any socket): an error that ends it then is always reported.
    established: boolean
    // The `aggSnapshot` of the current `agg` has come: a change before it cannot be applied.
    answered: boolean
}

// A `keys` frame of a key part: made at the end of a tick, written when the queue reaches it. It waits for an
// answer (a `keyed` or an `error` with its `n`) while it is in `KeyPart.frames`. A frame with no `add` has no
// answer when the server takes it: it leaves `frames` when a later frame of the part is answered. Its `remove` is
// chosen at the write (see `writeKeysFrame`).
interface KeyFrame {
    // The values put in the frame. At the write, those whose place is still this frame go out.
    adds: string[]
    since: number | undefined
    // The number that the frame got when it was written; null before.
    n: number | null
    // The values that it added, as it was written (values that a later change took out are not in it).
    added: string[]
}

// Where a value of a key part was last put: the part's `sub`, or a `keys` frame. Null after a close, until the
// next `ready` sends the part again.
type KeyPlace = 'sub' | KeyFrame | null

// What the client knows of the remove of a value that the server may hold under the part's current wire id: 'send'
// (it goes in the next frame of the part), 'wait' (refused with `rate_limited`: it goes again after the wait), 'kept'
// (refused for good: it is not sent again), or the `n` of the written frame that carried it, until the server's
// answer to that frame or to a later one shows that it is done. A value that the caller adds again while it has a
// state goes in the `remove` and the `add` of one frame: the server applies `remove` first, so the value is new
// again and gets its `keyed` (else the server, which still holds it, would not list it).
type RemoveState = 'send' | 'wait' | 'kept' | number

// One value of a key part.
interface KeyValue {
    place: KeyPlace
    // The number of the frame that last added the value, once that frame was written.
    n: number | null
    // The answer of the frame `n` arrived on the current socket.
    live: boolean
    // The `since` that the caller gave with the value, while no frame carried it yet.
    since: number | undefined
}

// One server subscription of a key set. INVARIANT: a value is in at most one part of its key set, and a part sends
// its `keys` frames only after its `sub` with the current wire id (the queue is in order, and a frame checks it).
interface KeyPart {
    owner: KeyedSubscription
    wireId: string | null
    values: Map<string, KeyValue>
    // The bytes of value text of `values`.
    bytes: number
    // The values that left the part (or that the caller added again) while the server may still hold them.
    removes: Map<string, RemoveState>
    // The values put in the next `sub` (made by `startKeyPart`); at the write, those whose place is still `sub` go out.
    subValues: string[]
    // The `since` of the next `sub`.
    subSince: number | undefined
    // The number and the values of the `sub` once it was written; `subN` is null before.
    subN: number | null
    subAdded: string[]
    // The `keys` frames of the current `sub` that wait to be written or answered, in order.
    frames: KeyFrame[]
    answered: boolean
    // As `Subscription.appliedSeq`, for the rows of the live values of this part.
    appliedSeq: number | null
    // The server refused the `sub` with `rate_limited`: the part waits for RATE_RETRY_MS, then sends it again with
    // every value. Until then a change only edits `values`.
    waiting: boolean
}

interface KeyedSubscription {
    collection: string
    query: KeyQuery
    handlers: KeyHandlers
    parts: KeyPart[]
    // The part of each value.
    partOf: Map<string, KeyPart>
    // The number of the next frame that adds values; one counter for every part, so that the numbers rise for
    // the caller's ledger.
    nextN: number
    // The values that the current tick added, with their `since`, not yet in a part. A removed value leaves its
    // part at once (`removeKeyValue`).
    adds: Map<string, number | undefined>
    // The parts whose values or removes changed in the current tick, and whether the end of the tick is queued.
    touched: Set<KeyPart>
    flushQueued: boolean
    // An answer of a `sub` came (on any socket): an error that ends the key subscription then is also reported.
    established: boolean
    ended: boolean
}

interface PendingWrite {
    // The write key: the same one on every send of this write.
    key: string
    // The place of the write among the app's writes: writes go to the server in this order.
    order: number
    // The server refused it with `rate_limited`: it waits to be sent again, and the later writes wait behind it.
    refusedForRate: boolean
    // Its wait of RATE_RETRY_MS after the refusal has passed: it goes out again as soon as no later write is on the wire.
    retryDue: boolean
    ops: WriteOp[]
    // When the write was first sent (null while it never was), in ms.
    firstSentAt: number | null
    // The current send is a repeat: an earlier socket carried this write, so its answer can be a stored one.
    resent: boolean
    // Starts at creation: it ends the write when it waited too long ({@link MAX_WRITE_WAIT_MS}).
    timer: ReturnType<typeof setTimeout> | null
    seq: number | null
    // The server committed it but the connection closed before its commit message: it settles
    // after the next ready and the new snapshots, so the collection holds the committed row.
    carried: boolean
    resolve(): void
    reject(error: FerrobaseError): void
}

/**
 * The waits before each new attempt to connect, in ms, after a close or a failed attempt (spec section
 * 10). The last one repeats. A `ready` starts the list again. Each wait gets a random jitter of
 * ±{@link RECONNECT_JITTER}, so that the clients of a restarted server do not all connect at once.
 */
export const RECONNECT_DELAYS_MS: readonly number[] = Object.freeze([250, 500, 1000, 2000, 5000, 10_000])

/** The jitter of each back-off: a wait is its value in {@link RECONNECT_DELAYS_MS}, times 0.8 to 1.2. */
export const RECONNECT_JITTER = 0.2

/**
 * The share of the server's message rate and burst (`ready.limits.ratePerSecond`, `rateBurst`) that the
 * client uses to pace its `sub` and `write` frames. The rest is a margin for the time that frames take on
 * the network, so that the server refuses none with `rate_limited`.
 */
export const RATE_MARGIN = 0.8

/**
 * The wait before the client sends a frame again that the server refused with `rate_limited`. The refusal is
 * not an error for the app: a write keeps its key and its wait limit ({@link MAX_WRITE_WAIT_MS}), and a
 * subscription keeps its load.
 */
export const RATE_RETRY_MS = 1000

// The client's copy of the server's message bucket, from `ready.limits`, with the margin of RATE_MARGIN.
interface SendBucket {
    tokens: number
    capacity: number
    perMs: number
    last: number
}

// A frame that waits for a token. `prepare` runs just before the send and gives the text: null when the frame is
// no longer wanted (its subscription ended, its write settled); then it is dropped and takes no token.
interface QueuedFrame {
    prepare(): string | null
    // The write of a `write` frame: it waits while an earlier write waits to be sent again.
    write?: PendingWrite
}

// The wire ids of aggregates start with this letter, those of subscriptions with `s` and those of writes with `w`.
const AGG_ID_PREFIX = 'a'

// The wire ids of key subscriptions start with this letter. An answer to a frame of a key subscription that the
// client no longer holds (it ended, its `sub` was sent again with a new id, or an older socket carried it) is nothing.
const KEY_ID_PREFIX = 'k'

// The codes of a `keys` error after which the connection sends the same values again.
const KEYS_RETRY_CODES: ReadonlySet<string> = new Set(['rate_limited', 'storage'])

// The codes of a `keys` error after which the frame's `remove` is applied (2b spec section 9.4): the server
// refused the frame after its check. After any other code the server changed nothing.
const REMOVE_APPLIED_CODES: ReadonlySet<string> = new Set(['too_many_rows', 'storage'])

// The bytes of a value in UTF-8, as the server counts its set.
function textBytes(value: string): number {
    return new TextEncoder().encode(value).length
}

/**
 * The JSON form of a filter for its frames, or the error of a filter that has none. The adapter and `compileFilter`
 * refuse such a filter before it gets here, so the error is a guard: it fails the one subscription or aggregate,
 * never the socket. The message of `toWire` holds no literal.
 */
function writeWhere(where: Expr | null): { where: Condition | null; error: FerrobaseError | null } {
    if (where === null) {
        return { where: null, error: null }
    }
    try {
        return { where: toWire(where), error: null }
    } catch (error) {
        const detail = error instanceof Error ? error.message : String(error)
        return { where: null, error: new FerrobaseError('unsupported_expression', `The filter cannot be sent: ${detail}`) }
    }
}

export function connect(options: ConnectOptions): Connection {
    let socket: WebSocket | null = null
    let state: ConnectionStatus = 'connecting'
    let isReady = false
    // The `ready` of the current socket had `resumed: true`: its `sub` frames can carry `since`.
    let resumed = false
    let stopped = false
    let attempt = 0
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null
    const maxWriteWaitMs = options.maxWriteWaitMs ?? MAX_WRITE_WAIT_MS
    const pingAfterMs = options.pingAfterMs ?? PING_AFTER_MS
    const pongTimeoutMs = options.pongTimeoutMs ?? PONG_TIMEOUT_MS
    const now = options.now ?? Date.now
    // The pacing of `sub`, `agg` and `write` frames on the current socket: set at `ready`.
    let bucket: SendBucket | null = null
    // The `sub`, `agg` and `write` frames that wait for a token, in order. Each socket starts with none: after a
    // reconnect, `ready` sends every subscription, every aggregate and every unanswered write again.
    const outbox: QueuedFrame[] = []
    let outboxTimer: ReturnType<typeof setTimeout> | null = null
    // The waits before a frame that the server refused with `rate_limited` goes out again.
    const retryTimers = new Set<ReturnType<typeof setTimeout>>()
    // The largest frame that the server takes: its `ready` tells it; until then, the default.
    let maxFrameBytes = DEFAULT_MAX_FRAME_BYTES
    let pingTimer: ReturnType<typeof setTimeout> | null = null
    let pongTimer: ReturnType<typeof setTimeout> | null = null
    // The `sub` and `write` frames that the current socket carries and the server has not answered, in the
    // order of sending, by wire id. After a close 1009 the first of them is the frame that the server
    // refused to read (spec section 10): it is the one that must not be sent again.
    // A `keys` frame is there under `<wire id>#<n>` until its answer, or the answer of a later frame of its part.
    const unanswered = new Map<
        string,
        { sub: Subscription } | { write: PendingWrite } | { agg: LiveAggregate } | { keyPart: KeyPart } | { keyFrame: KeyFrame; part: KeyPart }
    >()
    const random = options.random ?? Math.random
    // Set when the server refused the user or the protocol version for good: retrying cannot help, so the connection never reopens.
    let permanentFailure: FerrobaseError | null = null
    // An error with no id that came before `ready` on the current socket: the server's refusal of the `hello`
    // (for example `invalid_message` for a user id that is no ULID). It is reported once: by `failPermanently`
    // when the close 4002 follows, else at `ready` or at the close.
    let refusal: FerrobaseError | null = null
    // Never reused for the lifetime of the connection, also across sockets.
    let nextId = 1
    // Highest sequence number the server has told us it committed (ready or commit).
    let settledSeq = 0
    // The `session` of the last `ready`: the next `hello` sends it as `resume`.
    let lastSession: string | null = null
    // `too_many_connections` was reported since the last `ready`: each back-off attempt gets it again,
    // and the app learns of it once for each episode.
    let reportedTooManyConnections = false
    const subs = new Map<number, Subscription>()
    const subByWireId = new Map<string, Subscription>()
    const aggs = new Map<number, LiveAggregate>()
    const aggByWireId = new Map<string, LiveAggregate>()
    const writes = new Map<string, PendingWrite>()
    const keyed = new Set<KeyedSubscription>()
    const keyPartByWireId = new Map<string, KeyPart>()
    const maxKeyValues = options.keyLimits?.values ?? MAX_KEY_VALUES
    const maxKeyBytes = options.keyLimits?.bytes ?? MAX_KEY_SET_BYTES
    // The `seq` of the `ready` of the current socket, and the highest `seq` of its frames: a `since` in this range
    // came from a frame of this socket (2b spec section 12).
    let readySeq = 0
    let socketSeq = 0

    function newId(prefix: string): string {
        return `${prefix}${nextId++}`
    }

    function send(message: ClientMessage) {
        socket?.send(JSON.stringify(message))
    }

    // Puts a `sub` or `write` frame in the send queue and sends what the bucket allows.
    // INVARIANT (write order): the client never has a write on the wire, or sends one, while an earlier write
    // (by creation order) is refused for rate and not yet sent again; and it never sends a refused write again
    // while a later write is on the wire. So the server applies writes in creation order. A refused write
    // that a later write overtook (the later one was already on the wire, and the server applied it) is not
    // sent again: it rejects with `rate_limited` (`rejectOvertakenWrites`). To keep this, a `write` frame goes
    // into the send queue at its creation-order place, and a `sub` frame at the end.
    function sendPaced(frame: QueuedFrame) {
        const write = frame.write
        const place = write === undefined ? -1 : outbox.findIndex((queued) => queued.write !== undefined && queued.write.order > write.order)
        if (place < 0) {
            outbox.push(frame)
        } else {
            outbox.splice(place, 0, frame)
        }
        flushOutbox()
    }

    // Sends again, in creation order, each refused write whose wait has passed, while no later write is on the
    // wire (see the write-order invariant). The first refused write that cannot go stops the later ones.
    function resendRefusedWrites() {
        for (const [wireId, write] of writes) {
            if (!write.refusedForRate) {
                continue
            }
            const laterOnWire = [...unanswered.values()].some((pending) => 'write' in pending && pending.write.order > write.order)
            if (!write.retryDue || laterOnWire) {
                return
            }
            write.refusedForRate = false
            write.retryDue = false
            sendWrite(wireId, write)
        }
    }

    // The order of the earliest write that waits to be sent again; the writes after it wait too.
    function firstRefusedWrite(): number {
        let first = Number.POSITIVE_INFINITY
        for (const write of writes.values()) {
            if (write.refusedForRate) {
                first = Math.min(first, write.order)
            }
        }
        return first
    }

    // Sends the frames that the bucket allows, in order. A `write` frame behind a write that waits to be
    // sent again stays in the queue (writes reach the server in the order of the app); a `sub` frame does not wait for it.
    function flushOutbox() {
        const ws = socket
        if (ws === null || !isReady) {
            return
        }
        const blockedAfter = firstRefusedWrite()
        let index = 0
        while (index < outbox.length) {
            const frame = outbox[index] as QueuedFrame
            if (frame.write !== undefined && frame.write.order > blockedAfter) {
                index += 1
                continue
            }
            if (bucket !== null) {
                const time = now()
                bucket.tokens = Math.min(bucket.capacity, bucket.tokens + Math.max(0, time - bucket.last) * bucket.perMs)
                bucket.last = time
                if (bucket.tokens < 1) {
                    scheduleOutbox(bucket)
                    return
                }
            }
            outbox.splice(index, 1)
            const text = frame.prepare()
            if (text === null) {
                continue
            }
            if (bucket !== null) {
                bucket.tokens -= 1
            }
            ws.send(text)
        }
    }

    // Wakes the queue when the next token is there. With a rate of 0 the queue waits for the next socket.
    function scheduleOutbox(paced: SendBucket) {
        if (outboxTimer !== null || paced.perMs <= 0) {
            return
        }
        outboxTimer = setTimeout(() => {
            outboxTimer = null
            flushOutbox()
        }, Math.max(1, Math.ceil((1 - paced.tokens) / paced.perMs)))
    }

    // The socket is gone: frames that wait for a token and the waits of refused frames end with it.
    function clearOutbox() {
        outbox.length = 0
        if (outboxTimer !== null) {
            clearTimeout(outboxTimer)
            outboxTimer = null
        }
        for (const timer of retryTimers) {
            clearTimeout(timer)
        }
        retryTimers.clear()
        bucket = null
    }

    // Runs `then` after RATE_RETRY_MS, unless the socket closes first.
    function afterRateRetry(then: () => void) {
        const timer = setTimeout(() => {
            retryTimers.delete(timer)
            then()
        }, RATE_RETRY_MS)
        retryTimers.add(timer)
    }

    // True when the frame is larger than the server takes. The limit is in bytes of UTF-8, and a UTF-16
    // unit is at most 3 bytes, so only a frame between a third of the limit and the limit is counted.
    function tooLarge(text: string): boolean {
        if (text.length > maxFrameBytes) {
            return true
        }
        return text.length * 3 > maxFrameBytes && new TextEncoder().encode(text).length > maxFrameBytes
    }

    function frameTooLarge(what: string): FerrobaseError {
        return new FerrobaseError(
            'frame_too_large',
            `The ${what} is larger than the ${maxFrameBytes} bytes that the server takes in one frame; it was not sent. Send less in one call.`
        )
    }

    function sendSub(sub: Subscription) {
        const wireId = newId('s')
        const text = JSON.stringify(subMessage(wireId, sub))
        if (tooLarge(text)) {
            endSubscription(sub, frameTooLarge('subscription'))
            return
        }
        sub.wireId = wireId
        subByWireId.set(wireId, sub)
        awaitedSnapshots.add(wireId)
        sendPaced({
            prepare: () => {
                if (subByWireId.get(wireId) !== sub) {
                    return null
                }
                unanswered.set(wireId, { sub })
                return text
            },
        })
    }

    // The `agg` of an aggregate. It has no `since`: after a reconnect the server answers with all the groups.
    // The `groupBy` key is left out when empty. A new id each time, so that a late frame of an older `agg` is dropped.
    function sendAgg(agg: LiveAggregate) {
        const wireId = newId(AGG_ID_PREFIX)
        const { groupBy, measures } = agg.query
        const message: ClientMessage & { t: 'agg' } = { t: 'agg', id: wireId, collection: agg.collection, where: agg.where, measures }
        if (groupBy.length > 0) {
            message.groupBy = groupBy
        }
        const text = JSON.stringify(message)
        if (tooLarge(text)) {
            endAggregate(agg, frameTooLarge('aggregate'))
            return
        }
        agg.wireId = wireId
        agg.answered = false
        aggByWireId.set(wireId, agg)
        sendPaced({
            prepare: () => {
                if (aggByWireId.get(wireId) !== agg) {
                    return null
                }
                unanswered.set(wireId, { agg })
                return text
            },
        })
    }

    // The `sub` of a subscription: the order and the limit, or after the first snapshot its window end.
    // On a resumed socket, a subscription with a known number adds `since` (spec section 8). An absent
    // field is left out: the server refuses an explicit null.
    function subMessage(wireId: string, sub: Subscription): ClientMessage {
        const { orderBy, limit, expand } = sub.query
        const message: ClientMessage & { t: 'sub' } = { t: 'sub', id: wireId, collection: sub.collection, where: sub.where }
        if (orderBy !== undefined) {
            message.orderBy = orderBy
            if (sub.end === null) {
                if (limit !== undefined) {
                    message.limit = limit
                }
            } else if (sub.end !== 'open') {
                message.until = sub.end
            }
        }
        if (expand !== undefined && expand.length > 0) {
            message.expand = expand
        }
        // A window whose end is not known yet sends its `limit`; the server answers a `limit` with
        // `since` by a snapshot, so it gets no `since`. Such a window has no number either. A sub with
        // `expand` resumes as any other (2b spec section 12): its delta carries `expanded` for its rows.
        if (resumed && sub.appliedSeq !== null && message.limit === undefined) {
            message.since = sub.appliedSeq
        }
        return message
    }

    function sendWrite(wireId: string, write: PendingWrite) {
        const text = JSON.stringify({ t: 'write', id: wireId, key: write.key, ops: write.ops })
        // The server closes the socket at a frame over its limit and would never answer this write: it
        // fails here, and is not sent again. Its `ready` can have a lower limit than an earlier one had.
        if (tooLarge(text)) {
            writes.delete(wireId)
            write.reject(frameTooLarge('write'))
            return
        }
        const prepare = () => {
            if (writes.get(wireId) !== write || write.seq !== null) {
                return null
            }
            write.resent = write.firstSentAt !== null
            write.firstSentAt ??= now()
            unanswered.set(wireId, { write })
            return text
        }
        sendPaced({ prepare, write })
    }

    function endWait(write: PendingWrite) {
        if (write.timer !== null) {
            clearTimeout(write.timer)
            write.timer = null
        }
    }

    // The write waited too long. A write that the server committed resolves: its row is stored.
    function lapse(wireId: string, write: PendingWrite) {
        writes.delete(wireId)
        if (write.seq !== null) {
            write.resolve()
        } else if (write.refusedForRate || (write.firstSentAt === null && isReady)) {
            // The socket was open: the write waited for the server's message rate, and it is not stored.
            write.reject(new FerrobaseError('rate_limited', `The server's message rate was exceeded for ${maxWriteWaitMs / 1000} s; the write was not stored`))
            flushOutbox()
        } else if (write.firstSentAt !== null) {
            write.reject(
                new FerrobaseError(
                    'unknown_outcome',
                    'The server did not answer before the write timed out; the write may or may not be stored'
                )
            )
        } else {
            write.reject(new FerrobaseError('offline', 'The connection did not come back before the write could be sent'))
        }
    }

    // The socket closed and the caller did not close the connection: a write without an answer waits
    // for the reconnect, up to the limit of its own timer. A write that the server answered with `ok`
    // waits for the stream.
    function holdWritesOnClose() {
        for (const write of writes.values()) {
            // The next `ready` sends every unanswered write again, in order.
            write.refusedForRate = false
            write.retryDue = false
            if (write.seq !== null) {
                write.carried = true
            }
        }
    }

    function settleWrites() {
        for (const [wireId, write] of writes) {
            if (!write.carried && write.seq !== null && write.seq <= settledSeq) {
                writes.delete(wireId)
                write.resolve()
            }
        }
    }

    // What a close does to each pending write, by what the server is known to have done.
    function resolveWritesOnClose() {
        for (const [wireId, write] of writes) {
            if (write.seq !== null) {
                if (stopped) {
                    writes.delete(wireId)
                    write.resolve()
                } else {
                    write.carried = true
                }
            } else if (write.firstSentAt !== null) {
                writes.delete(wireId)
                write.reject(
                    new FerrobaseError(
                        'unknown_outcome',
                        'The connection closed before the server answered; the write may or may not be stored'
                    )
                )
            } else {
                writes.delete(wireId)
                write.reject(new FerrobaseError('offline', 'The connection closed before the write was sent'))
            }
        }
    }

    // Sub ids of the new connection whose first snapshot has not come yet.
    const awaitedSnapshots = new Set<string>()

    // The only way out of `awaitedSnapshots`: every exit can empty the set, so each one settles.
    function snapshotNoLongerAwaited(wireId: string) {
        awaitedSnapshots.delete(wireId)
        settleCarriedWrites()
    }

    // A write that the server applied after an earlier write that it refused with `rate_limited` (the two
    // were on the way together): sending the earlier one again would apply it after the later one, so it
    // rejects with `rate_limited` and is not stored.
    function rejectOvertakenWrites(applied: PendingWrite) {
        let rejected = false
        for (const [wireId, write] of writes) {
            if (write.refusedForRate && write.order < applied.order) {
                writes.delete(wireId)
                rejected = true
                write.reject(
                    new FerrobaseError('rate_limited', 'The server refused this write for its message rate, and a later write was applied first; this write was not stored')
                )
            }
        }
        // The writes that waited behind it can go now.
        if (rejected) {
            flushOutbox()
        }
    }

    // Reports a problem that has no caller to throw to. It never throws: a failing reporter falls
    // back to the default one, and a failing default does nothing more.
    function report(error: FerrobaseError) {
        try {
            if (options.onProtocolError) {
                options.onProtocolError(error)
                return
            }
        } catch {
            // Fall through to the default reporter.
        }
        try {
            if (typeof globalThis.reportError === 'function') {
                globalThis.reportError(error)
            } else {
                console.error(error)
            }
        } catch {
            // Nothing more can be done.
        }
    }

    // The subscription ends for good: it is not sent again after a reconnect. Its `onError` gets the error, and
    // an error that ends an established subscription (or one with no `onError`) is reported too.
    function endSubscription(sub: Subscription, error: FerrobaseError) {
        const wireId = sub.wireId
        if (wireId !== null) {
            snapshotNoLongerAwaited(wireId)
            subByWireId.delete(wireId)
            unanswered.delete(wireId)
            sub.wireId = null
        }
        for (const [key, candidate] of subs) {
            if (candidate === sub) {
                subs.delete(key)
            }
        }
        const onError = sub.handlers.onError
        if (onError) {
            callHandler(() => onError(error))
        }
        // An app can hold the rows of an established subscription with no other sign that it ended.
        if (sub.established || !onError) {
            report(error)
        }
    }

    // The aggregate ends for good: it is not sent again after a reconnect. Its `onError` gets the error, and an
    // error that ends an established aggregate (or one with no `onError`) is reported too, as for a subscription.
    function endAggregate(agg: LiveAggregate, error: FerrobaseError) {
        const wireId = agg.wireId
        if (wireId !== null) {
            aggByWireId.delete(wireId)
            unanswered.delete(wireId)
            agg.wireId = null
        }
        for (const [key, candidate] of aggs) {
            if (candidate === agg) {
                aggs.delete(key)
            }
        }
        const onError = agg.handlers.onError
        if (onError) {
            callHandler(() => onError(error))
        }
        if (agg.established || !onError) {
            report(error)
        }
    }

    function stopKeepalive() {
        if (pingTimer !== null) {
            clearTimeout(pingTimer)
            pingTimer = null
        }
        if (pongTimer !== null) {
            clearTimeout(pongTimer)
            pongTimer = null
        }
    }

    // Starts the silence time again: called at `open` and for each frame of the socket. After the time the
    // client sends `ping` (once it has its `ready`); a frame within the pong time keeps the socket, and none
    // makes the client leave it at once: a dead socket can take minutes to report its close.
    function armKeepalive(ws: WebSocket) {
        stopKeepalive()
        pingTimer = setTimeout(() => {
            pingTimer = null
            if (socket !== ws) {
                return
            }
            if (isReady) {
                send({ t: 'ping' })
            }
            pongTimer = setTimeout(() => {
                pongTimer = null
                if (socket === ws) {
                    handleClose()
                    ws.close()
                }
            }, pongTimeoutMs)
        }, pingAfterMs)
    }

    // The server closed the socket with 1009: it refused to read a frame of ours. The first frame without an
    // answer is that frame (the server answers in order and reads no frame after the one it refused), so it
    // fails for good; the frames after it were not read, and are sent again on the next socket.
    function failRefusedFrame() {
        for (const [wireId, pending] of unanswered) {
            if ('write' in pending) {
                if (writes.get(wireId) !== pending.write) {
                    continue
                }
                writes.delete(wireId)
                pending.write.reject(
                    new FerrobaseError('frame_too_large', 'The server closed the connection because this write was larger than it takes in one frame; the write was not stored')
                )
            } else if ('sub' in pending) {
                if (subByWireId.get(wireId) !== pending.sub) {
                    continue
                }
                endSubscription(
                    pending.sub,
                    new FerrobaseError('frame_too_large', 'The server closed the connection because this subscription was larger than it takes in one frame')
                )
            } else if ('keyPart' in pending) {
                if (keyPartByWireId.get(wireId) !== pending.keyPart) {
                    continue
                }
                endKeyed(
                    pending.keyPart.owner,
                    new FerrobaseError('frame_too_large', 'The server closed the connection because this key subscription was larger than it takes in one frame')
                )
            } else if ('keyFrame' in pending) {
                if (!pending.part.frames.includes(pending.keyFrame)) {
                    continue
                }
                pending.part.frames.splice(pending.part.frames.indexOf(pending.keyFrame), 1)
                keyFrameRefused(
                    pending.part,
                    pending.keyFrame,
                    new FerrobaseError('frame_too_large', 'The server closed the connection because this keys frame was larger than it takes in one frame')
                )
            } else {
                if (aggByWireId.get(wireId) !== pending.agg) {
                    continue
                }
                endAggregate(
                    pending.agg,
                    new FerrobaseError('frame_too_large', 'The server closed the connection because this aggregate was larger than it takes in one frame')
                )
            }
            return
        }
    }

    // A handler is the caller's code: its failure must not stop the message loop or the bookkeeping.
    // Returns false when it threw.
    function callHandler(call: () => void): boolean {
        try {
            call()
            return true
        } catch (cause) {
            const detail = cause instanceof Error ? cause.message : String(cause)
            report(new FerrobaseError('handler_failed', `A handler of a subscription or an aggregate threw: ${detail}`))
            return false
        }
    }

    function settleCarriedWrites() {
        if (awaitedSnapshots.size > 0) {
            return
        }
        for (const [wireId, write] of writes) {
            if (write.carried) {
                writes.delete(wireId)
                write.resolve()
            }
        }
    }


    // ---- Key subscriptions (2b spec sections 9, 11.2 and 12) ----

    // A `since` that the connection may send: on a resumed socket any number; else only one that came from a frame
    // of the current socket (2b spec section 12).
    function validSince(since: number | undefined): number | undefined {
        if (since === undefined) {
            return undefined
        }
        return resumed || (since >= readySeq && since <= socketSeq) ? since : undefined
    }

    function newKeyPart(owner: KeyedSubscription): KeyPart {
        const part: KeyPart = {
            owner,
            wireId: null,
            values: new Map(),
            bytes: 0,
            removes: new Map(),
            subValues: [],
            subSince: undefined,
            subN: null,
            subAdded: [],
            frames: [],
            answered: false,
            appliedSeq: null,
            waiting: false,
        }
        owner.parts.push(part)
        return part
    }

    // Puts a value into a part of the set: the part whose server subscription may still hold it (so that one frame
    // removes and adds it), else the first part that has room, else a new part.
    function placeValue(owner: KeyedSubscription, value: string, since: number | undefined, live = false, into?: KeyPart): KeyPart {
        const bytes = textBytes(value)
        const fits = (candidate: KeyPart) => candidate.values.size < maxKeyValues && candidate.bytes + bytes <= maxKeyBytes
        const part =
            into ?? owner.parts.find((candidate) => candidate.removes.has(value) && fits(candidate)) ?? owner.parts.find(fits) ?? newKeyPart(owner)
        part.values.set(value, { place: null, n: null, live, since })
        part.bytes += bytes
        owner.partOf.set(value, part)
        return part
    }

    function takeValue(part: KeyPart, value: string) {
        if (part.values.delete(value)) {
            part.bytes -= textBytes(value)
            part.owner.partOf.delete(value)
        }
    }

    // The changes of a key subscription go into frames at the end of the tick (one microtask turn). `part`: a part
    // whose values or removes changed.
    function scheduleKeyFlush(owner: KeyedSubscription, part?: KeyPart) {
        if (part !== undefined) {
            owner.touched.add(part)
        }
        if (owner.flushQueued) {
            return
        }
        owner.flushQueued = true
        queueMicrotask(() => {
            owner.flushQueued = false
            flushKeyChanges(owner)
        })
    }

    // The caller no longer needs the value: it leaves its part at once, so that no frame that is written later
    // carries it (a frame can be written before the end of the tick: any paced send empties the queue). When a
    // written frame added it, the server may hold it: its remove goes in the next frame of the part.
    function removeKeyValue(owner: KeyedSubscription, value: string) {
        const part = owner.partOf.get(value)
        const entry = part?.values.get(value)
        if (part === undefined || entry === undefined) {
            return
        }
        takeValue(part, value)
        if (entry.n !== null && part.wireId !== null) {
            part.removes.set(value, 'send')
        }
        scheduleKeyFlush(owner, part)
    }

    // The values in groups of the same `since`, in the order of their first value; values with no `since` are one group.
    function groupBySince(values: readonly (readonly [string, number | undefined])[]): [number | undefined, string[]][] {
        const groups = new Map<number | undefined, string[]>()
        for (const [value, since] of values) {
            const group = groups.get(since)
            if (group) {
                group.push(value)
            } else {
                groups.set(since, [value])
            }
        }
        return [...groups]
    }

    // The `keys` frames of the part's current wire id are void: they leave `frames` and `unanswered`.
    function forgetKeyFrames(part: KeyPart) {
        const wireId = part.wireId
        if (wireId !== null) {
            for (const frame of part.frames) {
                if (frame.n !== null) {
                    unanswered.delete(`${wireId}#${frame.n}`)
                }
            }
        }
        part.frames = []
    }

    // Sends the part's `sub` with a new wire id, then `keys` frames for the values that it cannot carry. Every frame
    // of the old wire id is void. On a resumed socket the values that were live go in the `sub` with the part's
    // number as `since`; else the `sub` takes the first group of values with one `since`.
    function startKeyPart(part: KeyPart) {
        forgetKeyFrames(part)
        if (part.wireId !== null) {
            keyPartByWireId.delete(part.wireId)
            awaitedSnapshots.delete(part.wireId)
            unanswered.delete(part.wireId)
        }
        part.removes.clear()
        part.answered = false
        part.waiting = false
        part.subN = null
        part.subAdded = []
        const since = resumed && part.appliedSeq !== null ? part.appliedSeq : undefined
        const entries = [...part.values]
        const live = since === undefined ? [] : entries.filter(([, entry]) => entry.live).map(([value]) => value)
        let groups: [number | undefined, string[]][]
        if (live.length > 0) {
            const liveSet = new Set(live)
            const other = entries.filter(([value]) => !liveSet.has(value)).map(([value, entry]) => [value, entry.since] as const)
            groups = [[since, live], ...groupBySince(other)]
        } else {
            groups = groupBySince(entries.map(([value, entry]) => [value, entry.since] as const))
        }
        const [first, ...rest] = groups
        if (first === undefined) {
            return
        }
        const [subSince, firstValues] = first
        part.subValues = firstValues.slice(0, KEY_ADD_CHUNK)
        part.subSince = subSince
        const remaining: [number | undefined, string[]][] = [[subSince, firstValues.slice(KEY_ADD_CHUNK)], ...rest]
        for (const entry of part.values.values()) {
            entry.place = null
            entry.n = null
            entry.live = false
        }
        for (const value of part.subValues) {
            const entry = part.values.get(value)
            if (entry) {
                entry.place = 'sub'
                entry.since = undefined
            }
        }
        const wireId = newId(KEY_ID_PREFIX)
        part.wireId = wireId
        keyPartByWireId.set(wireId, part)
        awaitedSnapshots.add(wireId)
        sendPaced({ prepare: () => writeKeySub(part, wireId) })
        makeKeysFrames(part, remaining.filter(([, values]) => values.length > 0))
    }

    // The text of a part's `sub` at its write, or null when the frame is void.
    function writeKeySub(part: KeyPart, wireId: string): string | null {
        const owner = part.owner
        if (part.wireId !== wireId || keyPartByWireId.get(wireId) !== part) {
            return null
        }
        const values = part.subValues.filter((value) => part.values.get(value)?.place === 'sub')
        const n = owner.nextN
        owner.nextN += 1
        const message: ClientMessage & { t: 'sub' } = { t: 'sub', id: wireId, collection: owner.collection, keys: { field: owner.query.field, values } }
        if (owner.query.expand !== undefined && owner.query.expand.length > 0) {
            message.expand = [...owner.query.expand]
        }
        if (part.subSince !== undefined) {
            message.since = part.subSince
        }
        const text = JSON.stringify(message)
        if (tooLarge(text)) {
            endKeyed(owner, frameTooLarge('key subscription'))
            return null
        }
        for (const value of values) {
            const entry = part.values.get(value)
            if (entry) {
                entry.n = n
            }
        }
        part.subN = n
        part.subAdded = values
        unanswered.set(wireId, { keyPart: part })
        callHandler(() => owner.handlers.onSent(values, n))
        return text
    }

    // Makes the `keys` frames that add values: each group of one `since` in chunks of KEY_ADD_CHUNK. The removes
    // are not put in a frame here: each frame takes them when it is written (see `writeKeysFrame`).
    function makeKeysFrames(part: KeyPart, groups: readonly (readonly [number | undefined, string[]])[]) {
        for (const [since, values] of groups) {
            for (let start = 0; start < values.length; start += KEY_ADD_CHUNK) {
                const frame: KeyFrame = { adds: values.slice(start, start + KEY_ADD_CHUNK), since, n: null, added: [] }
                for (const value of frame.adds) {
                    const entry = part.values.get(value)
                    if (entry) {
                        entry.place = frame
                        entry.n = null
                        entry.live = false
                        entry.since = undefined
                    }
                }
                queueKeysFrame(part, frame)
            }
        }
    }

    // Queues frames that only remove, so that each remove that waits ('send') has a frame: one for each
    // KEY_ADD_CHUNK of them, less the frames of that kind that wait already. A frame that finds nothing to send
    // at its write is void.
    function queueRemoveFrames(part: KeyPart) {
        let waiting = 0
        for (const state of part.removes.values()) {
            if (state === 'send') {
                waiting += 1
            }
        }
        const queued = part.frames.filter((frame) => frame.n === null && frame.adds.length === 0).length
        for (let count = Math.ceil(waiting / KEY_ADD_CHUNK) - queued; count > 0; count -= 1) {
            queueKeysFrame(part, { adds: [], since: undefined, n: null, added: [] })
        }
    }

    function queueKeysFrame(part: KeyPart, frame: KeyFrame) {
        part.frames.push(frame)
        const wireId = part.wireId
        sendPaced({ prepare: () => writeKeysFrame(part, frame, wireId) })
    }

    // The text of a `keys` frame at its write, or null when the frame is void. It is written only behind the `sub` of
    // the part's current wire id (the order rule of 2b spec section 17, item 7). It adds the values whose place is
    // still this frame, and removes: each of those values that the server may still hold (the server applies
    // `remove` first, so the value is new again and its `keyed` lists it), then the removes that wait, up to
    // KEY_ADD_CHUNK values in all.
    function writeKeysFrame(part: KeyPart, frame: KeyFrame, wireId: string | null): string | null {
        const owner = part.owner
        const index = part.frames.indexOf(frame)
        if (wireId === null || part.wireId !== wireId || keyPartByWireId.get(wireId) !== part || index < 0 || part.subN === null) {
            return null
        }
        const added = frame.adds.filter((value) => part.values.get(value)?.place === frame)
        const remove = added.filter((value) => part.removes.has(value))
        const removing = new Set(remove)
        for (const [value, state] of part.removes) {
            if (remove.length >= KEY_ADD_CHUNK) {
                break
            }
            if (state === 'send' && !removing.has(value)) {
                remove.push(value)
            }
        }
        if (added.length === 0 && remove.length === 0) {
            part.frames.splice(index, 1)
            return null
        }
        const n = owner.nextN
        owner.nextN += 1
        const message: ClientMessage & { t: 'keys' } = { t: 'keys', sub: wireId, n }
        if (added.length > 0) {
            message.add = added
            if (frame.since !== undefined) {
                message.since = frame.since
            }
        }
        if (remove.length > 0) {
            message.remove = remove
        }
        const text = JSON.stringify(message)
        frame.n = n
        frame.added = added
        for (const value of remove) {
            part.removes.set(value, n)
        }
        if (tooLarge(text)) {
            part.frames.splice(index, 1)
            keyFrameRefused(part, frame, frameTooLarge('keys frame'))
            return null
        }
        for (const value of added) {
            const entry = part.values.get(value)
            if (entry) {
                entry.n = n
            }
        }
        unanswered.set(`${wireId}#${n}`, { keyFrame: frame, part })
        if (added.length > 0) {
            callHandler(() => owner.handlers.onSent(added, n))
        }
        if ([...part.removes.values()].includes('send')) {
            scheduleKeyFlush(owner, part)
        }
        return text
    }

    // The values of an answer whose frame `n` added them last are live (as `KeyLedger.answered` decides).
    function markLive(part: KeyPart, values: readonly string[], n: number) {
        for (const value of values) {
            const entry = part.values.get(value)
            if (entry && entry.n === n) {
                entry.live = true
            }
        }
    }

    // The answer of the frame `n` came in its turn: the server read the frames up to it (it reads the frames of a
    // connection in order), so they leave `frames` and `unanswered`. Gives the frame, or undefined.
    function settleKeyFrames(part: KeyPart, wireId: string, n: number): KeyFrame | undefined {
        const index = part.frames.findIndex((frame) => frame.n === n)
        const frame = part.frames[index]
        if (frame === undefined) {
            return undefined
        }
        for (const read of part.frames.slice(0, index + 1)) {
            unanswered.delete(`${wireId}#${read.n}`)
        }
        part.frames = part.frames.slice(index + 1)
        return frame
    }

    function keyRows(values: string[], answer: { rows: Row[]; deletes?: string[]; full: boolean; seq: number; expanded?: ExpandedNode[] }, n: number): KeyRows {
        const rows: KeyRows = { values, rows: answer.rows, full: answer.full, seq: answer.seq, n }
        if (answer.deletes !== undefined) {
            rows.deletes = answer.deletes
        }
        if (answer.expanded !== undefined) {
            rows.expanded = answer.expanded
        }
        return rows
    }

    // The answer to a part's `sub`: a `snapshot` (full) or a `delta`.
    function answerKeyPart(part: KeyPart, wireId: string, answer: { rows: Row[]; deletes?: string[]; full: boolean; seq: number; expanded?: ExpandedNode[] }) {
        part.answered = true
        part.owner.established = true
        unanswered.delete(wireId)
        const n = part.subN ?? 0
        const values = part.subAdded
        const ok = callHandler(() => part.owner.handlers.onRows(keyRows(values, answer, n)))
        part.appliedSeq = ok ? answer.seq : null
        if (ok) {
            markLive(part, values, n)
        }
        snapshotNoLongerAwaited(wireId)
    }

    // A `keyed` for the frame `n`: the server applied the frames up to it, so each remove that one of them carried
    // is done (a frame of them that the server refused was answered before, and its removes changed state then).
    function applyKeyed(part: KeyPart, message: ServerMessage & { t: 'keyed' }) {
        settleKeyFrames(part, message.sub, message.n)
        for (const [value, state] of part.removes) {
            if (typeof state === 'number' && state <= message.n) {
                part.removes.delete(value)
            }
        }
        if (callHandler(() => part.owner.handlers.onRows(keyRows(message.values, message, message.n)))) {
            markLive(part, message.values, message.n)
        } else {
            part.appliedSeq = null
        }
    }

    // An `error` with the wire id of a key part. With `n` it answers that `keys` frame, and the subscription stays.
    // With no `n` it is about the `sub`: `rate_limited` sends the `sub` again after a wait, any other code ends the
    // key subscription.
    function keyPartError(part: KeyPart, wireId: string, n: number | undefined, error: FerrobaseError) {
        if (n === undefined) {
            if (error.code !== 'rate_limited') {
                // The server has ended this server subscription: it needs no `unsub`; the other parts get one.
                part.subN = null
                endKeyed(part.owner, error)
                return
            }
            // The server did not take the `sub`, so it holds no value of this wire id, and it answers each `keys`
            // behind it with an error: they are void.
            forgetKeyFrames(part)
            keyPartByWireId.delete(wireId)
            unanswered.delete(wireId)
            part.wireId = null
            part.removes.clear()
            part.waiting = true
            // The old id stays awaited until the `sub` goes again, as for a plain subscription (carried writes wait).
            afterRateRetry(() => {
                awaitedSnapshots.delete(wireId)
                if (part.waiting && !part.owner.ended && part.owner.parts.includes(part)) {
                    startKeyPart(part)
                } else {
                    settleCarriedWrites()
                }
            })
            return
        }
        let frame: KeyFrame | undefined
        if (error.code === 'rate_limited') {
            // The server refuses a frame over the rate when it reads it, also while an earlier frame waits for its
            // query: only this frame is answered.
            const index = part.frames.findIndex((candidate) => candidate.n === n)
            frame = part.frames[index]
            if (frame !== undefined) {
                part.frames.splice(index, 1)
                unanswered.delete(`${wireId}#${n}`)
            }
        } else {
            frame = settleKeyFrames(part, wireId, n)
        }
        if (frame !== undefined) {
            keyFrameRefused(part, frame, error)
        }
    }

    // The server refused the written `keys` frame `frame` (or the client did, for a frame too large to send). After
    // `too_many_rows` and `storage` its removes are done (2b spec section 9.4); after any other code nothing
    // changed: a removed value goes in the next frame again ('wait' until the retry, for `rate_limited`); a frame
    // that only removed is not sent again ('kept': a later add of such a value still removes it first).
    // `rate_limited` and `storage` send its values again after a wait; any other code refuses them for good.
    function keyFrameRefused(part: KeyPart, frame: KeyFrame, error: FerrobaseError) {
        const applied = REMOVE_APPLIED_CODES.has(error.code)
        const retry = KEYS_RETRY_CODES.has(error.code)
        const waiting: string[] = []
        for (const [value, state] of part.removes) {
            if (state !== frame.n) {
                continue
            }
            if (applied) {
                part.removes.delete(value)
            } else if (retry) {
                part.removes.set(value, 'wait')
                waiting.push(value)
            } else {
                part.removes.set(value, frame.added.length > 0 ? 'send' : 'kept')
            }
        }
        if (retry) {
            const wireId = part.wireId
            afterRateRetry(() => retryKeysFrame(part, frame, wireId, waiting))
            return
        }
        keysFailed(part, frame, error)
    }

    // Sends again the values of a refused frame that the part still has from it, and its removes that still wait.
    function retryKeysFrame(part: KeyPart, frame: KeyFrame, wireId: string | null, waiting: readonly string[]) {
        if (wireId === null || part.wireId !== wireId || part.owner.ended) {
            return
        }
        for (const value of waiting) {
            if (part.removes.get(value) === 'wait') {
                part.removes.set(value, 'send')
            }
        }
        const adds = frame.added.filter((value) => part.values.get(value)?.place === frame)
        if (adds.length > 0) {
            const again: KeyFrame = { adds, since: frame.since, n: null, added: [] }
            for (const value of adds) {
                const entry = part.values.get(value)
                if (entry) {
                    entry.place = again
                    entry.n = null
                }
            }
            queueKeysFrame(part, again)
        }
        scheduleKeyFlush(part.owner, part)
    }

    // The values of a frame that the server refused for good leave the part, and the caller learns of them. A
    // frame that only removed is reported.
    function keysFailed(part: KeyPart, frame: KeyFrame, error: FerrobaseError) {
        const owner = part.owner
        scheduleKeyFlush(owner, part)
        if (frame.added.length === 0) {
            report(error)
            return
        }
        const values = frame.added.filter((value) => part.values.get(value)?.place === frame)
        for (const value of values) {
            takeValue(part, value)
        }
        callHandler(() => owner.handlers.onKeysError(error, values))
    }

    // The part leaves its key set: its server subscription ends (`unsub`, when its `sub` was written).
    function dropKeyPart(part: KeyPart) {
        const owner = part.owner
        const at = owner.parts.indexOf(part)
        if (at >= 0) {
            owner.parts.splice(at, 1)
        }
        for (const value of part.values.keys()) {
            if (owner.partOf.get(value) === part) {
                owner.partOf.delete(value)
            }
        }
        forgetKeyFrames(part)
        part.removes.clear()
        const wireId = part.wireId
        part.wireId = null
        part.waiting = false
        if (wireId !== null) {
            keyPartByWireId.delete(wireId)
            unanswered.delete(wireId)
            snapshotNoLongerAwaited(wireId)
            if (part.subN !== null) {
                send({ t: 'unsub', id: wireId })
            }
        }
    }

    // The key subscription ends for good: its other server subscriptions end, `onError` gets the error, and an
    // error that ends an established key subscription is reported too.
    function endKeyed(owner: KeyedSubscription, error: FerrobaseError) {
        if (owner.ended) {
            return
        }
        stopKeyed(owner)
        callHandler(() => owner.handlers.onError(error))
        if (owner.established) {
            report(error)
        }
    }

    function stopKeyed(owner: KeyedSubscription) {
        owner.ended = true
        owner.adds.clear()
        owner.touched.clear()
        keyed.delete(owner)
        for (const part of [...owner.parts]) {
            dropKeyPart(part)
        }
    }

    // At a `ready`: the caller resets its ledger and gives every value that it needs (`onReset`). On a resumed socket
    // each value that was live stays in its part, whose `sub` carries it with the part's `since`; every other value
    // goes into a part with room. Not resumed: new parts, and every value takes a snapshot. An `onReset` that throws
    // ends the key subscription: the connection cannot know which values the caller's ledger expects.
    function resendKeyed(owner: KeyedSubscription) {
        if (owner.ended) {
            return
        }
        owner.adds.clear()
        owner.touched.clear()
        const wasLive = new Map<string, KeyPart>()
        if (resumed) {
            for (const part of owner.parts) {
                if (part.appliedSeq === null) {
                    continue
                }
                for (const [value, entry] of part.values) {
                    if (entry.live) {
                        wasLive.set(value, part)
                    }
                }
            }
        }
        let wanted: string[]
        try {
            wanted = owner.handlers.onReset(resumed)
        } catch (cause) {
            const detail = cause instanceof Error ? cause.message : String(cause)
            const error = new FerrobaseError('handler_failed', `A handler of a key subscription threw: ${detail}`)
            report(error)
            stopKeyed(owner)
            callHandler(() => owner.handlers.onError(error))
            return
        }
        const old = owner.parts
        owner.parts = []
        owner.partOf.clear()
        for (const part of old) {
            part.values = new Map()
            part.bytes = 0
            part.frames = []
            part.removes.clear()
            part.wireId = null
            part.waiting = false
            if (!resumed) {
                part.appliedSeq = null
            }
        }
        const unique = [...new Set(wanted)]
        for (const value of unique) {
            const part = wasLive.get(value)
            if (part === undefined) {
                continue
            }
            if (!owner.parts.includes(part)) {
                owner.parts.push(part)
            }
            placeValue(owner, value, undefined, true, part)
        }
        for (const value of unique) {
            if (!owner.partOf.has(value)) {
                placeValue(owner, value, undefined)
            }
        }
        for (const part of [...owner.parts]) {
            startKeyPart(part)
        }
    }

    // Makes the frames of the changes of one tick: each added value goes into a part, and each part whose values
    // or removes changed gets its frames. A part with no value left ends.
    function flushKeyChanges(owner: KeyedSubscription) {
        const adds = [...owner.adds]
        owner.adds.clear()
        const touched = owner.touched
        owner.touched = new Set()
        if (owner.ended) {
            return
        }
        const byPart = new Map<KeyPart, [string, number | undefined][]>()
        for (const [value, since] of adds) {
            if (owner.partOf.has(value)) {
                continue
            }
            const valid = validSince(since)
            const part = placeValue(owner, value, valid)
            touched.add(part)
            byPart.set(part, [...(byPart.get(part) ?? []), [value, valid]])
        }
        for (const part of touched) {
            if (!owner.parts.includes(part)) {
                continue
            }
            if (part.values.size === 0) {
                dropKeyPart(part)
                continue
            }
            if (!isReady || part.waiting) {
                continue
            }
            const subStillCarries = part.subN !== null || [...part.values.values()].some((entry) => entry.place === 'sub')
            if (part.wireId === null || !subStillCarries) {
                startKeyPart(part)
                continue
            }
            makeKeysFrames(part, groupBySince(byPart.get(part) ?? []))
            queueRemoveFrames(part)
        }
    }

    function open() {
        state = 'connecting'
        isReady = false
        refusal = null
        const ws = (options.webSocketFactory ?? ((url) => new WebSocket(url)))(options.url)
        socket = ws
        ws.addEventListener('open', () => {
            if (socket === ws) {
                armKeepalive(ws)
                send(
                    lastSession === null
                        ? { t: 'hello', protocol: PROTOCOL_VERSION, userId: options.userId }
                        : { t: 'hello', protocol: PROTOCOL_VERSION, userId: options.userId, resume: lastSession }
                )
            }
        })
        ws.addEventListener('message', (event) => {
            if (socket === ws && typeof event.data === 'string') {
                armKeepalive(ws)
                handleFrame(event.data)
            }
        })
        ws.addEventListener('close', (event) => {
            if (socket === ws) {
                handleClose('code' in event && typeof event.code === 'number' ? event.code : undefined)
            }
        })
        // Node 22 reports a failed connect with `error` only and never fires `close`. An `error` before
        // the socket opens is final, so it ends the attempt; a later `close` finds `socket !== ws`.
        // The socket is closed too: one that is still connecting must not open later, unused.
        ws.addEventListener('error', () => {
            if (socket === ws && ws.readyState !== ws.OPEN) {
                handleClose()
                ws.close()
            }
        })
    }

    // The server's close codes (spec section 13): 4001, the protocol is not served, and 4002, the user is not
    // known or the user id is no ULID, stop the connection for good (an `unsupported_protocol` or `unknown_user`
    // error frame comes before it, and has stopped it already; an `invalid_message` frame before it is the
    // error of the stop). 1009 and the
    // frame that caused it: see `failRefusedFrame`. Every other code, 1013 and 4000 too, is a reconnect.
    function handleClose(code?: number) {
        stopKeepalive()
        clearOutbox()
        if (code === 4001) {
            failPermanently(new FerrobaseError('unsupported_protocol', 'The server closed the connection: it does not serve this protocol version'))
            return
        }
        if (code === 4002) {
            // The refusal before the close says why; with none, the server did not know the user.
            failPermanently(refusal ?? new FerrobaseError('unknown_user', 'The server closed the connection: it does not know this user'))
            return
        }
        reportRefusal()
        if (code === 1009) {
            failRefusedFrame()
        }
        unanswered.clear()
        socket = null
        isReady = false
        subByWireId.clear()
        // Each subscription keeps its rows and its `appliedSeq` for the next socket.
        for (const sub of subs.values()) {
            sub.wireId = null
            sub.answered = false
        }
        // A key part keeps its values, which of them were live, and its `appliedSeq`, for the next `ready`.
        keyPartByWireId.clear()
        for (const owner of keyed) {
            for (const part of owner.parts) {
                part.wireId = null
                part.answered = false
                part.frames = []
                part.removes.clear()
            }
        }
        awaitedSnapshots.clear()
        // An aggregate keeps its groups for the next socket: its `agg` goes out again at the next `ready`.
        aggByWireId.clear()
        for (const agg of aggs.values()) {
            agg.wireId = null
            agg.answered = false
        }
        if (stopped) {
            resolveWritesOnClose()
            state = 'closed'
            return
        }
        holdWritesOnClose()
        state = 'closed'
        const base = RECONNECT_DELAYS_MS[Math.min(attempt, RECONNECT_DELAYS_MS.length - 1)] ?? 0
        const delay = Math.round(base * (1 - RECONNECT_JITTER + 2 * RECONNECT_JITTER * random()))
        attempt += 1
        reconnectTimer = setTimeout(() => {
            reconnectTimer = null
            if (!stopped) {
                open()
            }
        }, delay)
    }

    function handleFrame(text: string) {
        const message = parseServerMessage(text)
        if (!message) {
            report(new FerrobaseError('invalid_message', `The server sent a frame that is not valid: ${text.slice(0, 200)}`))
            return
        }
        if ('seq' in message && message.t !== 'ready') {
            socketSeq = Math.max(socketSeq, message.seq)
        }
        handleMessage(message)
    }

    function handleMessage(message: ServerMessage) {
        switch (message.t) {
            case 'ready':
                // A restarted server can have a lower number; this is the new base.
                settledSeq = message.seq
                maxFrameBytes = message.limits.maxFrameBytes
                {
                    // `hello` took one token of the server's bucket.
                    const capacity = Math.max(1, Math.floor(message.limits.rateBurst * RATE_MARGIN))
                    bucket = { capacity, tokens: capacity - 1, perMs: (message.limits.ratePerSecond * RATE_MARGIN) / 1000, last: now() }
                }
                lastSession = message.session
                resumed = message.resumed
                readySeq = message.seq
                socketSeq = message.seq
                reportRefusal()
                isReady = true
                state = 'open'
                attempt = 0
                reportedTooManyConnections = false
                // A subscription with `expand` goes first (2b spec section 12): the related rows of its answer
                // come before the key subscriptions of the same rows ask for them.
                for (const expanding of [true, false]) {
                    for (const sub of [...subs.values()]) {
                        if ((sub.query.expand !== undefined && sub.query.expand.length > 0) !== expanding) {
                            continue
                        }
                        // Another session (database, schema, user or role): the old numbers mean nothing
                        // here, also on a later socket that resumes this new session.
                        if (!resumed) {
                            sub.appliedSeq = null
                        }
                        sendSub(sub)
                    }
                    for (const owner of [...keyed]) {
                        if ((owner.query.expand !== undefined && owner.query.expand.length > 0) === expanding) {
                            resendKeyed(owner)
                        }
                    }
                }
                // An aggregate has no number to resume from, resumed or not: it is asked for again, and the
                // answer replaces its groups.
                for (const agg of aggs.values()) {
                    sendAgg(agg)
                }
                // Every write without an answer goes out again, with its key, in the order that the
                // caller made them: a repeat before a write that was made while the socket was down.
                for (const [wireId, write] of writes) {
                    if (write.seq === null) {
                        sendWrite(wireId, write)
                    }
                }
                settleCarriedWrites()
                break
            case 'snapshot': {
                const part = keyPartByWireId.get(message.sub)
                if (part) {
                    answerKeyPart(part, message.sub, { rows: message.rows, full: true, seq: message.seq, expanded: message.expanded })
                    break
                }
                const sub = subByWireId.get(message.sub)
                if (sub) {
                    if (!sub.established && sub.query.orderBy !== undefined) {
                        sub.end = message.until ?? 'open'
                    }
                    sub.established = true
                    sub.answered = true
                    unanswered.delete(message.sub)
                    // The rows replace the subscription's rows: the number is the snapshot's.
                    const expanded = message.expanded
                    sub.appliedSeq = callHandler(() =>
                        expanded === undefined ? sub.handlers.onSnapshot(message.rows, message.until) : sub.handlers.onSnapshot(message.rows, message.until, expanded)
                    )
                        ? message.seq
                        : null
                    snapshotNoLongerAwaited(message.sub)
                }
                break
            }
            case 'delta': {
                const part = keyPartByWireId.get(message.sub)
                if (part) {
                    answerKeyPart(part, message.sub, { rows: message.rows, deletes: message.deletes, full: false, seq: message.seq, expanded: message.expanded })
                    break
                }
                const sub = subByWireId.get(message.sub)
                if (sub) {
                    sub.answered = true
                    unanswered.delete(message.sub)
                    const expanded = message.expanded
                    sub.appliedSeq = callHandler(() =>
                        expanded === undefined ? sub.handlers.onDelta(message.rows, message.deletes) : sub.handlers.onDelta(message.rows, message.deletes, expanded)
                    )
                        ? message.seq
                        : null
                    snapshotNoLongerAwaited(message.sub)
                }
                break
            }
            case 'keyed': {
                const part = keyPartByWireId.get(message.sub)
                if (part) {
                    applyKeyed(part, message)
                }
                break
            }
            case 'change': {
                const part = keyPartByWireId.get(message.sub)
                const target = part ?? subByWireId.get(message.sub)
                if (!target) {
                    break
                }
                const handlers: SubscriptionHandlers | KeyHandlers = part ? part.owner.handlers : (target as Subscription).handlers
                const call = (run: () => void) => {
                    if (!callHandler(run)) {
                        target.appliedSeq = null
                    }
                }
                if (message.event === 'delete') {
                    call(() => handlers.onDelete(message.id))
                } else {
                    const { row, expanded } = message
                    const handler = message.event === 'insert' ? handlers.onInsert : handlers.onUpdate
                    call(() => (expanded === undefined ? handler(row) : handler(row, expanded)))
                }
                break
            }
            case 'commit':
                settledSeq = Math.max(settledSeq, message.seq)
                // Every change of this commit came before this frame (see `Subscription.appliedSeq`).
                for (const sub of [...subs.values(), ...[...keyed].flatMap((owner) => owner.parts)]) {
                    if (sub.answered && sub.appliedSeq !== null) {
                        sub.appliedSeq = Math.max(sub.appliedSeq, message.seq)
                    }
                }
                settleWrites()
                break
            case 'aggSnapshot': {
                // A frame for an id that the client no longer holds (it ended, or an older socket carried it) is nothing.
                const agg = aggByWireId.get(message.agg)
                if (agg) {
                    unanswered.delete(message.agg)
                    agg.established = true
                    agg.answered = true
                    callHandler(() => agg.handlers.onSnapshot(message.groups))
                }
                break
            }
            case 'aggChange': {
                const agg = aggByWireId.get(message.agg)
                if (!agg) {
                    break
                }
                // The server sends the snapshot first. A change with no groups to apply it to would show wrong
                // numbers: it is dropped, and the app learns of it. The snapshot, when it comes, is complete.
                if (!agg.answered) {
                    report(new FerrobaseError('invalid_message', `The server sent aggChange for aggregate ${message.agg} before its aggSnapshot; the change was dropped`))
                    break
                }
                callHandler(() => agg.handlers.onChange(message.upserts, message.deletes))
                break
            }
            case 'writeResult': {
                const write = writes.get(message.id)
                unanswered.delete(message.id)
                if (!write) {
                    break
                }
                if (message.ok) {
                    write.seq = message.seq
                    rejectOvertakenWrites(write)
                    if (write.resent && message.seq <= settledSeq) {
                        // A stored answer has the original number, which the new `ready` already covers: wait
                        // for the snapshots or deltas of the resumed subscriptions, as a carried write does.
                        // A resend that the server applied fresh has a higher number: it settles by the stream.
                        write.carried = true
                        settleCarriedWrites()
                    } else {
                        settleWrites()
                    }
                } else if (message.error.code === 'rate_limited') {
                    // Not an error for the app: the server did not run the write. It goes out again with its
                    // key, inside its wait limit; a socket that closes meanwhile sends it after its ready.
                    // The later writes wait behind it, so that the server gets the writes in the order of the app.
                    write.refusedForRate = true
                    write.retryDue = false
                    afterRateRetry(() => {
                        if (write.refusedForRate) {
                            write.retryDue = true
                            resendRefusedWrites()
                        }
                    })
                } else {
                    writes.delete(message.id)
                    write.reject(new FerrobaseError(message.error.code, message.error.message))
                }
                // An answer can free a refused earlier write to go out again (no later write on the wire).
                resendRefusedWrites()
                break
            }
            case 'pong':
                // Any frame starts the keepalive time again; a pong has nothing else to say.
                break
            case 'error':
                handleError(message)
                break
        }
    }

    // The server does not know the user, or does not serve this protocol version: no later attempt can
    // work. Each pending write settles by what the server is known to have done: a write that it
    // committed (carried) resolves, as on a close by the caller; a sent write with no answer rejects
    // with unknown_outcome; a write never sent rejects with the error. Every subscription load fails
    // with the error, it is reported once, and the connection stays closed.
    function failPermanently(error: FerrobaseError) {
        permanentFailure = error
        stopKeepalive()
        clearOutbox()
        unanswered.clear()
        stopped = true
        state = 'closed'
        isReady = false
        if (reconnectTimer !== null) {
            clearTimeout(reconnectTimer)
            reconnectTimer = null
        }
        const ws = socket
        socket = null
        subByWireId.clear()
        awaitedSnapshots.clear()
        const pending = [...writes.values()]
        writes.clear()
        for (const write of pending) {
            if (write.carried || write.seq !== null) {
                write.resolve()
            } else if (write.firstSentAt !== null) {
                write.reject(new FerrobaseError('unknown_outcome', `The server refused the connection (${error.code}) before it answered the write; the write may or may not be stored`))
            } else {
                write.reject(error)
            }
        }
        const failed = [...subs.values()]
        subs.clear()
        for (const sub of failed) {
            sub.wireId = null
            const onError = sub.handlers.onError
            if (onError) {
                callHandler(() => onError(error))
            }
        }
        const failedKeyed = [...keyed]
        keyed.clear()
        keyPartByWireId.clear()
        for (const owner of failedKeyed) {
            owner.ended = true
            for (const part of owner.parts) {
                part.wireId = null
            }
            const onError = owner.handlers.onError
            callHandler(() => onError(error))
        }
        const failedAggs = [...aggs.values()]
        aggs.clear()
        aggByWireId.clear()
        for (const agg of failedAggs) {
            agg.wireId = null
            const onError = agg.handlers.onError
            if (onError) {
                callHandler(() => onError(error))
            }
        }
        report(error)
        ws?.close()
    }

    function reportRefusal() {
        if (refusal !== null) {
            const error = refusal
            refusal = null
            report(error)
        }
    }

    function handleError(message: { code: string; message: string; id?: string; n?: number }) {
        const error = new FerrobaseError(message.code, message.message)
        if (message.code === 'unknown_user' || message.code === 'unsupported_protocol') {
            failPermanently(error)
            return
        }
        const agg = message.id === undefined ? undefined : aggByWireId.get(message.id)
        if (agg && message.code === 'rate_limited' && message.id !== undefined) {
            // As for a `sub`: not an error for the app. The `agg` goes out again, with a new id, after a wait.
            const wireId = message.id
            unanswered.delete(wireId)
            afterRateRetry(() => {
                if (agg.wireId === wireId && aggByWireId.get(wireId) === agg) {
                    aggByWireId.delete(wireId)
                    sendAgg(agg)
                }
            })
            return
        }
        if (agg) {
            endAggregate(agg, error)
            return
        }
        const part = message.id === undefined ? undefined : keyPartByWireId.get(message.id)
        if (part && message.id !== undefined) {
            keyPartError(part, message.id, message.n, error)
            return
        }
        // An answer to a frame of a key subscription that the client no longer holds is nothing.
        if (message.id?.startsWith(KEY_ID_PREFIX)) {
            return
        }
        const sub = message.id === undefined ? undefined : subByWireId.get(message.id)
        if (sub && message.code === 'rate_limited' && message.id !== undefined) {
            // Not an error for the app: the server did not take the `sub`. It goes out again as the same
            // subscription; its load stays pending, and so do the writes that wait for the resumed answers.
            const wireId = message.id
            unanswered.delete(wireId)
            afterRateRetry(() => {
                if (sub.wireId === wireId && subByWireId.get(wireId) === sub) {
                    subByWireId.delete(wireId)
                    awaitedSnapshots.delete(wireId)
                    sendSub(sub)
                }
            })
            return
        }
        if (sub) {
            endSubscription(sub, error)
            return
        }
        const write = message.id === undefined ? undefined : writes.get(message.id)
        if (write && message.id !== undefined) {
            writes.delete(message.id)
            unanswered.delete(message.id)
            write.reject(error)
            return
        }
        // The error of an aggregate that the client no longer holds (it ended, or the server answered an `agg` of an
        // older socket): as a late `aggChange`, it is nothing.
        if (message.id?.startsWith(AGG_ID_PREFIX)) {
            return
        }
        // Before `ready`, an error with no id refuses the `hello`: it waits for the close, whose code says
        // whether the refusal is final (4002).
        if (!isReady && message.id === undefined && message.code !== 'too_many_connections') {
            refusal = error
            return
        }
        // The server closes with 1013 after it, and the client tries again with its back-off.
        if (message.code === 'too_many_connections') {
            if (reportedTooManyConnections) {
                return
            }
            reportedTooManyConnections = true
        }
        report(error)
    }

    open()

    return {
        subscribe(collection, query, handlers) {
            // Closed for good (by the server's refusal, or by the app): no socket will ever carry it. It fails at
            // once, as a write does, so that a load does not wait for ever.
            const written = writeWhere(query.where)
            const failure = permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null) ?? written.error
            if (failure) {
                const onError = handlers.onError
                if (onError) {
                    callHandler(() => onError(failure))
                }
                return () => {}
            }
            const key = nextId++
            const sub: Subscription = { collection, query, where: written.where, end: null, handlers, wireId: null, established: false, appliedSeq: null, answered: false }
            subs.set(key, sub)
            if (isReady) {
                sendSub(sub)
            }
            return () => {
                if (!subs.delete(key)) {
                    return
                }
                if (sub.wireId !== null) {
                    const wireId = sub.wireId
                    // A `sub` that still waits in the send queue is never sent, and needs no `unsub`.
                    const sent = unanswered.has(wireId) || sub.answered
                    subByWireId.delete(wireId)
                    snapshotNoLongerAwaited(wireId)
                    if (sent) {
                        send({ t: 'unsub', id: wireId })
                    }
                    sub.wireId = null
                }
            }
        },

        subscribeKeys(collection, query, handlers) {
            const failure = permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null)
            if (failure) {
                callHandler(() => handlers.onError(failure))
                return { change: () => {}, end: () => {} }
            }
            const owner: KeyedSubscription = {
                collection,
                query,
                handlers,
                parts: [],
                partOf: new Map(),
                nextN: 1,
                adds: new Map(),
                touched: new Set(),
                flushQueued: false,
                established: false,
                ended: false,
            }
            keyed.add(owner)
            return {
                change(change, since) {
                    if (owner.ended) {
                        return
                    }
                    // A remove applies at once; an add waits for the end of the tick. A value that is removed and added
                    // again is never cancelled out: its remove and its add go in one frame.
                    for (const value of change.remove) {
                        if (!owner.adds.delete(value)) {
                            removeKeyValue(owner, value)
                        }
                    }
                    for (const value of change.add) {
                        owner.adds.set(value, since?.(value))
                    }
                    scheduleKeyFlush(owner)
                },
                end() {
                    if (!owner.ended) {
                        stopKeyed(owner)
                    }
                },
            }
        },

        aggregate(collection, query, handlers) {
            // Closed for good (by the server's refusal, or by the app): no socket will ever carry it. It fails at
            // once, as a write does, so that a load does not wait for ever.
            const written = writeWhere(query.where)
            const failure = permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null) ?? written.error
            if (failure) {
                const onError = handlers.onError
                if (onError) {
                    callHandler(() => onError(failure))
                }
                return () => {}
            }
            const key = nextId++
            const agg: LiveAggregate = { collection, query, where: written.where, handlers, wireId: null, established: false, answered: false }
            aggs.set(key, agg)
            if (isReady) {
                sendAgg(agg)
            }
            return () => {
                if (!aggs.delete(key)) {
                    return
                }
                const wireId = agg.wireId
                if (wireId !== null) {
                    // An `agg` that still waits in the send queue is never sent, and needs no `unsub`.
                    const sent = unanswered.has(wireId) || agg.answered
                    aggByWireId.delete(wireId)
                    unanswered.delete(wireId)
                    agg.wireId = null
                    if (sent) {
                        send({ t: 'unsub', id: wireId })
                    }
                }
            }
        },

        write(ops, options) {
            if (ops.length === 0) {
                return Promise.resolve()
            }
            // A value that is not JSON-safe would make a frame the server cannot read.
            const invalid = checkWriteOps(ops, options?.jsonFields ?? NO_JSON_FIELDS)
            if (invalid) {
                return Promise.reject(invalid)
            }
            if (permanentFailure) {
                return Promise.reject(permanentFailure)
            }
            // Closed by the app. A connection that waits to retry takes the write: it waits for the reconnect.
            if (stopped) {
                return Promise.reject(new FerrobaseError('offline', 'The connection is closed'))
            }
            return new Promise<void>((resolve, reject) => {
                const wireId = newId('w')
                const write: PendingWrite = {
                    key: newWriteKey(),
                    order: nextId,
                    refusedForRate: false,
                    retryDue: false,
                    ops,
                    firstSentAt: null,
                    resent: false,
                    timer: null,
                    seq: null,
                    carried: false,
                    resolve: () => {
                        endWait(write)
                        resolve()
                    },
                    reject: (error) => {
                        endWait(write)
                        reject(error)
                    },
                }
                // A write that is too large for the server fails at once: it would close the socket.
                if (tooLarge(JSON.stringify({ t: 'write', id: wireId, key: write.key, ops }))) {
                    write.reject(frameTooLarge('write'))
                    return
                }
                writes.set(wireId, write)
                write.timer = setTimeout(() => lapse(wireId, write), maxWriteWaitMs)
                if (isReady) {
                    sendWrite(wireId, write)
                }
            })
        },

        status() {
            return state
        },

        close() {
            stopped = true
            stopKeepalive()
            state = 'closed'
            if (reconnectTimer !== null) {
                clearTimeout(reconnectTimer)
                reconnectTimer = null
            }
            const ws = socket
            if (ws) {
                // handleClose runs on the close event and rejects the writes.
                ws.close()
            } else {
                resolveWritesOnClose()
            }
        },
    }
}
