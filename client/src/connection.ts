import {
    type AggregateGroup,
    type ReadyAuth,
    type ReadyUser,
    checkWriteOps,
    type ClientMessage,
    type ClientPlatform,
    type ErrorLimit,
    type ExpandedNode,
    type Expr,
    FerrobaseError,
    type Measure,
    type OrderTerm,
    PROTOCOL_VERSION,
    parseServerMessage,
    type Row,
    type Scalar,
    type SearchSpec,
    type ServerMessage,
    type UntilValue,
    type WriteOp,
    type WireLimits,
} from './protocol.ts'
import { createInsertWaiters } from './yjs-inserts.ts'
import { createYjsSlot } from './yjs-link.ts'
import {
    createKeySubscriptions,
    type KeyHandlers,
    type KeyQuery,
    type KeySubscription,
    type KeyUnanswered,
    MAX_KEY_SET_BYTES,
    MAX_KEY_VALUES,
    STORAGE_RETRY_ATTEMPTS,
    shareKeyProbe,
} from './key-subscriptions.ts'
import { type Condition, toWire } from './wire.ts'
import {
    builtSchemaVersion,
    clearReloadMarker,
    type InflightWrite,
    dropExpiredInflightWrites,
    loadInflightWrites,
    pageBuild,
    pagePlatform,
    reloadOncePerBuild,
    saveInflightWrites,
    sendableBuild,
} from './generation.ts'
import {
    answerKind,
    createQueue,
    isExpired,
    type QueueCore,
    type QueueEntry,
    RATE_RETRY_MAX_MS,
    STALLED_AFTER,
    transientDelay,
    type WriteQueue,
} from './queue.ts'
import type { QueueScope, QueueStorage, StoredMutation } from './queue-storage.ts'
import type { UnknownRpc } from './rpc.ts'
import { type ChannelHandle, type ChannelHandlers, createChannels } from './channel.ts'
import { createWatches, type WatchHandlers } from './watch.ts'
import type { Auth } from './auth/index.ts'
import { type AuthLink, authLinkOf, type TokenReason } from './auth/link.ts'
import { onPageBack } from './page-events.ts'
import { sessionOfToken } from './auth/token-claims.ts'

/**
 * What a subscription asks the server for. `orderBy` makes it an ordered subscription, a window
 * (spec section 6). `limit` (1 to 1000) is sent only with `orderBy`; the server sets the window's end
 * from it at the first snapshot. `expand` (1 to 16 paths) asks for the related rows of each path (2b spec
 * sections 8 and 10): the answers and the changes carry `expanded`. Leave `expand` out for none. A key
 * subscription is not made with this query: see {@link Connection.subscribeKeys}.
 *
 * `search` (protocol 6, 1d spec section 8.1) is a full-text search, joined to `where` with "and". A query with it needs
 * `orderBy` and `limit` and has no `expand` (`subscribe` throws `invalid_search` otherwise). Every `sub` of it, also after
 * a reconnect, sends the `limit`, never `until` or `since`: the server answers each with a `snapshot` (1d spec 10.3).
 */
export interface SubscriptionQuery {
    where: Expr | null
    orderBy?: OrderTerm[]
    limit?: number
    expand?: string[]
    search?: SearchSpec
    /**
     * The known end of a window (ordered queries): the `sub` then sends it in place of `limit`, so that the window is the
     * same range as before. The adapter gives it when it subscribes a window again after a recovery: a new end from the
     * `limit` would not match the range that the adapter holds for the window (its chain, its tie loads).
     */
    end?: WindowEnd
}

/**
 * Why a query with `search` cannot be sent (the message of `invalid_search`, as the server words it), or null. A query
 * with no search is never refused here.
 */
function searchError(query: SubscriptionQuery): string | null {
    if (query.search === undefined) {
        return null
    }
    if (query.expand !== undefined && query.expand.length > 0) {
        return 'invalid search: a sub with search has no expand'
    }
    if (query.orderBy === undefined || query.limit === undefined) {
        return 'invalid search: a sub with search needs orderBy and limit'
    }
    return null
}

export { KEY_ADD_CHUNK, MAX_KEY_SET_BYTES, MAX_KEY_VALUES, STORAGE_RETRY_ATTEMPTS } from './key-subscriptions.ts'
export type { KeyHandlers, KeyQuery, KeyRows, KeySubscription } from './key-subscriptions.ts'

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
     * subscription with `expand`, one entry for each node, in breadth-first order. `seq`: the number that the
     * related rows include (given with `expanded`). `ignored`: for a subscription with `search`, the terms of its text that
     * the server ignored (1d spec 8.2), given only when the snapshot names some.
     */
    onSnapshot(rows: Row[], until?: UntilValue, expanded?: ExpandedNode[], seq?: number, ignored?: readonly string[]): void
    /**
     * After a reconnect, what changed since the last sequence number that the subscription applied
     * (spec section 8): upsert each row of `rows`, and remove each id of `deletes` that the subscription
     * holds. An id that it does not hold is nothing. The store must take both in one commit. `expanded`:
     * the related rows of `rows`, for a subscription with `expand`.
     */
    onDelta(rows: Row[], deletes: string[], expanded?: ExpandedNode[], seq?: number): void
    /** A row that joined the subscription. `expanded`: its related rows, when the server computed them, as of `seq`. */
    onInsert(row: Row, expanded?: ExpandedNode[], seq?: number): void
    /** A row of the subscription that changed. `expanded`: its related rows, when the server computed them, as of `seq`. */
    onUpdate(row: Row, expanded?: ExpandedNode[], seq?: number): void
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

/** `stale`: the server closed the connection with 4005 (the app must be reloaded or updated); it does not reconnect. */
export type ConnectionStatus = 'connecting' | 'open' | 'closed' | 'stale'

export interface WriteOptions {
    /** The fields of the written collection that are `json` fields: only they take an array or an object. None when left out. */
    jsonFields?: ReadonlySet<string>
    /** The mutations of the TanStack DB transaction that made the ops: the queue keeps them to show the change again. Set by the collection adapter. */
    mutations?: readonly StoredMutation[]
}

const NO_JSON_FIELDS: ReadonlySet<string> = new Set()

/** A stored write that the connection loaded or adopted and that has no answer yet. `n` is its order number in the store. `settled` is the answer of the server (as `QueuedWrite.answered`). */
export interface RestoredWrite {
    key: string
    n: number
    mutations: readonly StoredMutation[]
    createdAt: number
    settled: Promise<void>
    /**
     * An adopted entry that goes out after a live write of this connection: the place of the app's transaction of the
     * nearest such write, so that its overlay sorts above it, as the server applies them. Null: below every transaction.
     */
    after: TransactionPlace | null
}

/** The place of a transaction of the app among the transactions of its collections (TanStack DB `Transaction.compareTo`). */
export interface TransactionPlace {
    createdAt: Date
    sequenceNumber: number
}

export interface RestoredWrites {
    list(): RestoredWrite[]
    subscribe(listener: (write: RestoredWrite) => void): () => void
}

/** One write that went to the queue. */
export interface QueuedWrite {
    readonly key: string
    /** Resolves when the entry is on the device. Rejects with `queue_full`, `queue_storage`, `frame_too_large`, or the error of a connection that stopped. */
    readonly stored: Promise<void>
    /** The answer of the server, as the promise of `connection.write`: it resolves when the stream reached the commit, and rejects with the code of a refusal, `discarded`, `closed` or `signed_out`. It has a `catch` of its own. */
    readonly answered: Promise<void>
}

/** What the collection adapter and the overlay need of a connection with a queue (plan decision 12). Not exported from the package. */
export interface QueueLink {
    /**
     * As `connection.write`, with both promises. `connection.write(ops, options)` of a connection with a queue is
     * `link.write(ops, options).answered` without the `catch`. `place`: the place of the app's transaction of the write.
     */
    write(ops: WriteOp[], options?: WriteOptions, place?: TransactionPlace): QueuedWrite
    readonly restored: RestoredWrites
    /** `QueueCore.shown` and `QueueCore.track`. */
    shown(): () => void
    track(transaction: object, answered: Promise<void>): void
}

const queueLinks = new WeakMap<Connection, QueueLink>()

/** The link of a connection that `connect` made with a queue; undefined for any other connection. */
export function queueLinkOf(connection: Connection): QueueLink | undefined {
    return queueLinks.get(connection)
}

/**
 * The members of `connection.yjs` (2d spec section 21). `@ferrobase/client/yjs` declares them and makes them when it is
 * imported, so that the root of the package needs no `yjs` (plan 2d-3, ruling 21). An app that uses `connection.yjs`
 * must import that module at run time, not only its types.
 */
export interface ConnectionYjs {}

export interface Connection<R extends UnknownRpc = UnknownRpc> {
    /** The Yjs documents of the connection: import `@ferrobase/client/yjs` for its members. */
    readonly yjs: ConnectionYjs
    /**
     * Calls the server function `name` (protocol 8) and resolves with its result. The `R` of `connect<R>()` types the names,
     * the arguments and the result (the `Rpc` type of `ferrobase-rpc.ts`). A call is never kept for a later socket: with no
     * socket ready it rejects at once with `offline`; a socket that closes before the answer, or a wait of more than
     * {@link callWaitMs}, rejects a call that was sent with `unknown_outcome` (the function may have run) and one that was
     * not sent with `offline`. A refusal or a failure of the function rejects with a `FerrobaseError` of its code, and `seq`
     * when the function wrote before it failed.
     */
    call<N extends keyof R & string>(name: N, args: R[N]['args']): Promise<R[N]['result']>
    /**
     * Subscribes to the channel `name` (`<package>.<name>`) with `key`, or with no key when it is null (protocol 8, 2d spec
     * section 9). The `chsub` goes through the paced send queue, and after each reconnect it goes again with a new id: a
     * reconnect replays no message. A refusal of the server or a `chclosed` calls `onClose` once and ends the handle. On a
     * connection that is closed for good, `onClose` gets the error after the call returns, and nothing is sent.
     */
    channel(name: string, key: string | null, handlers: ChannelHandlers): ChannelHandle
    /**
     * Watches `collections` (`<package>/<name>`, at most 64) for commits (protocol 9): a change signal with no row data.
     * The result ends the watch, and no handler runs after it. After each reconnect the `watch` goes again with a new id,
     * and `onChange` gets every accepted name once. It gets them also at the first answer of a watch that was made while
     * the socket was down, or that the message rate refused. A refusal of the whole watch calls `onError` once and ends it.
     * On a connection that is closed for good, `onError` gets the error after the call returns, and nothing is sent.
     */
    watch(collections: readonly string[], handlers: WatchHandlers): () => void
    /**
     * Subscribes to the rows of a collection that `query` selects; the result ends the subscription. On a connection
     * that is closed for good (`close()`, or a refusal of the server) it fails at once: `onError` gets the error
     * (`offline` after `close()`), and nothing is sent. A subscription that waits for its first answer when the app
     * calls `close()` or `signOut()` gets `closed`. The same holds for `aggregate` and `subscribeKeys`.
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
     * Calls `listener` at each `ready` of a socket (`resumed` as the frame gave it), after the subscriptions are sent
     * again; the result ends the listening. Optional, so that a wrapper of a connection can leave it out.
     */
    onReady?(listener: (resumed: boolean) => void): () => void
    /**
     * Calls `listener` once when the app closes the connection (`close()`): no frame comes after it. The result ends
     * the listening. Optional, so that a wrapper of a connection can leave it out.
     */
    onClose?(listener: () => void): () => void
    /**
     * Reports an error as the connection reports a protocol error (`onProtocolError`, else `globalThis.reportError`).
     * Optional, so that a wrapper of a connection can leave it out.
     */
    reportError?(error: FerrobaseError): void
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
    /**
     * Closes the connection and deletes the stored queue of this user: the entries, the refused writes and the limits.
     * Each write with no answer rejects with `signed_out`. With no queue it is `close()`. Read `queue.status().entries` first.
     * A failed delete rejects with `queue_storage` (also reported), and a later call tries it again.
     */
    signOut(): Promise<void>
    /**
     * Ends the wait of the back-off and connects now, with the reason `now` for the token (an `Auth` then ends its
     * refresh wait too). No effect while the socket is open or connecting, after `close()`, or after 4005 (stale).
     * Within {@link RECONNECT_NOW_GAP_MS} of the start of the last attempt it connects at the end of that time. The
     * attempt count stays.
     */
    reconnectNow(): void
    /** The offline write queue; absent when `connect` got no `queue`. */
    readonly queue?: WriteQueue
    /**
     * The user of the connection and the role that the last `ready` gave (1c spec section 25); null before the first
     * `ready`, and from a change of the user (an impersonation starts or ends) until the next `ready`. Optional, so
     * that a wrapper of a connection can leave it out.
     */
    readonly user?: ReadyUser | null
    /**
     * The kind of the session, its MFA state and the scopes of an API token, from the last `ready`; null before it, and
     * from a change of the user until the next `ready`, as `user` is.
     */
    readonly auth?: ReadyAuth | null
    /**
     * Asks the server for a new access token of the connection's session (the `token` frame, 1c spec section 9.2): it
     * does not rotate the refresh token. Rejects with `offline` when no socket is ready, and with the server's code
     * (`not_allowed` for an API token or an impersonation session). Optional, as `user` is.
     */
    requestToken?(): Promise<{ token: string; expiresAt: number }>
}

/**
 * A token source for a script (1c spec section 25): the connection calls it before each `hello`, with `connect`,
 * with `refused` after the server refused the last token (close 4002), or with `now` for an attempt that
 * `reconnectNow` started. An API token is `() => token`: a token given at
 * once (not a promise) opens the socket at once. Null means "signed out": a function source has no way to report a
 * change, so the connection then stops (`signed_out`).
 */
export type TokenSource = (reason: TokenReason) => string | null | Promise<string | null>

/**
 * How long a write waits, counted from its creation, in every state of the connection (open with no
 * answer, connecting, closed and waiting to retry). Then it rejects: `unknown_outcome` if it was sent at
 * least once, `offline` if never. A write that the server answered with `ok` resolves then. It must stay
 * below the server's write key retention (7 days by default, at least 1 day).
 */
export const MAX_WRITE_WAIT_MS = 60_000

// A call that has no answer: its promise, whether its frame went out, and the timer of its wait.
interface PendingCall {
    resolve(value: unknown): void
    reject(error: FerrobaseError): void
    sent: boolean
    timer: ReturnType<typeof setTimeout>
}

/** What a call may wait beyond the call limit of the server: the time to send the frame and to read the answer (spec 8.5). */
export const CALL_WAIT_MS_MARGIN = 5_000

/**
 * The longest wait of a call, counted from its creation: `ready.limits.callLimitMs` plus {@link CALL_WAIT_MS_MARGIN}
 * (the docs call it `CALL_WAIT_MS`). It depends on the limits of the last `ready`, so it is not one constant.
 */
export function callWaitMs(limits: { readonly callLimitMs: number }): number {
    return limits.callLimitMs + CALL_WAIT_MS_MARGIN
}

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

/** What `connect` takes: the URL, who the connection is (`auth`), and the options of {@link ConnectBase}. */
export type ConnectOptions = ConnectBase & {
    /**
     * The token source (1c spec section 25): an `Auth` of `@ferrobase/client/auth`, or a function for a script. With an
     * `Auth`, the queue's user is `auth.user?.id`, else `auth.lastUserId` (the offline cold start), and `auth.signOut()`
     * deletes the queue (`connection.signOut()`). A close 4003 stops the connection and keeps the queue.
     */
    auth: Auth | TokenSource
}

/** The options of `connect` beside the identity. */
export interface ConnectBase {
    url: string
    /**
     * The build that the app runs, sent in `hello`. On the web, leave it out: the client reads the meta tag
     * `ferrobase-build` that the server writes into each HTML answer. A native app gives `running.updateId` of
     * `@ferrobase/client/updates` (and `platform`). `null`: no build is known, and the server checks none.
     */
    build?: string | null
    /**
     * The platform, sent in `hello`. Left out: `web` in a page, null in React Native and in a script. A native app
     * gives `ios` or `android`, so that the server checks its update id.
     */
    platform?: ClientPlatform | null
    /**
     * Called one time when the server closes the connection with 4005: the server changed (a package operation, or a
     * new build) and this client does not match it. The connection stops with the status `stale` and does not
     * reconnect. Left out, a page reloads itself, one time for each build (`sessionStorage['ferrobase:reloaded-for']`),
     * and React Native does nothing: a native app passes a function that calls `checkAfterStale()` of
     * `@ferrobase/client/updates` (a check whose refused update gives the state "wait", not "update").
     */
    onStale?: () => void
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
    /**
     * The waits of the back-off before each new attempt to connect ({@link RECONNECT_DELAYS_MS}): the last one repeats.
     * A test seam, for a test against a real server whose waits would be real time.
     */
    reconnectDelaysMs?: readonly number[]
    /** The time in ms for the pacing of frames. `Date.now` when left out. A test seam. */
    now?: () => number
    /**
     * The limits of one key subscription: `values` ({@link MAX_KEY_VALUES}) and `bytes` ({@link MAX_KEY_SET_BYTES}).
     * A key set that would pass one gets another key subscription. A test seam: left out, the client uses
     * `ready.limits.keyValues` and `keySetBytes` when the server tells them, else the two constants.
     */
    keyLimits?: { values?: number; bytes?: number }
    /**
     * The storage of the offline write queue: `indexedDbQueue()` on web, `sqliteQueue(open)` from
     * `@ferrobase/client/sqlite-queue` on native, `memoryQueue()` for tests. With it, `connection.queue` is set and the
     * transaction of a collection write settles when the write is stored (see {@link WriteQueue}). Left out: no queue,
     * a write waits `MAX_WRITE_WAIT_MS`.
     */
    queue?: QueueStorage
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
    // How many times in a row the `sub` went again after `server_busy` (see BUSY_RETRY_ATTEMPTS).
    busyRetries: number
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
    // How many times in a row the `agg` went again after `server_busy` (see BUSY_RETRY_ATTEMPTS).
    busyRetries: number
}

interface PendingWrite {
    // The write key: the same one on every send of this write.
    key: string
    // The place of the write among the app's writes: writes go to the server in this order.
    order: number
    // The server did not run it (`rate_limited`, a code of RESENT_WRITE_CODES that the server did not keep with the key,
    // or a transient code of a queued write): it waits to be sent again, and the later writes wait behind it.
    heldBack: boolean
    // The transient refusals of a queued write (a close keeps the count): the last code and the count.
    transient: { code: string; attempts: number } | null
    // The code of the current wait of a held-back write (`rate_limited` or the transient code): an overtaken write ends with it.
    heldFor: string | null
    // The `rate_limited` answers in a row to a queued write: its wait doubles with each, and it shows `stalled` from 3.
    rateAnswers: number
    // How many times in a row a write with no queue went again after a code of RESENT_WRITE_CODES (see
    // BUSY_RETRY_ATTEMPTS).
    busyRetries: number
    // Its wait after the refusal has passed: it goes out again as soon as no later write is on the wire.
    retryDue: boolean
    // The overtaken rule (spec section 7, a ruling of the group review of Tasks 11 to 14): the server held this queued
    // write back while a later write was on the wire with no answer. If that later write is applied, or its outcome is
    // unknown (the socket closed, the app stopped), this write ends as overtaken. The entry stores the mark
    // (`markHeld`), so that a restart decides the same.
    behind: boolean
    // A stored mark of the write is being cleared: the mark of `behind` (the later write was not applied), or the
    // `sentUnder` that a step stored for a frame that did not leave (`markLeaving`). The write does not go out before.
    unmarking: boolean
    // A `discard` of the write waits for its storage step: the write does not go out (a frame in the send queue is
    // dropped), and the writes behind it wait.
    withheld: boolean
    // This process stored its `sentUnder`, and its socket closed before the frame left (`markLeaving`): the age rule
    // does not refuse it while the clear of that mark is stored, because its key never reached the server.
    markedUnsent: boolean
    // Null for a write with a queue entry: the entry's stored text is the ops of each send.
    ops: WriteOp[] | null
    // The place of the app's transaction of a live queued write (its overlay sorts there); null for any other write.
    place: TransactionPlace | null
    // The queue entry of the write; null with no queue.
    entry: QueueEntry | null
    // True with no queue; with a queue, true after the entry is in the store. Only a stored write is sent.
    stored: boolean
    // Settles (never rejects) when the storage step of the write settled: its `stored` promise settles before
    // `answered` does (see `rejectAfterStored`). Resolved for a write with no queue and for a loaded entry.
    storing: Promise<void>
    // True with no queue; with a queue, true after `clearOlder` of the entry resolved (spec decision 33): no older
    // entry of a living other owner is left, so the write can go out.
    ordered: boolean
    // The number of the socket on which the write was last put in the send queue (see `epoch`); 0 for none.
    sentOn: number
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

/** `new WebSocket` throws these for the URL only (a bad URL; `ws:` from an `https:` page): a retry gets the same. */
function refusesUrl(error: unknown): boolean {
    const name = (error as { name?: unknown } | null)?.name
    return name === 'SyntaxError' || name === 'SecurityError'
}

/**
 * The waits of the back-off of `connect`: {@link RECONNECT_DELAYS_MS} when `given` is left out, else a copy of `given`
 * (a later change of the caller's array does not reach the connection). A list that is empty or holds a value that is
 * not a finite number of 0 or more throws a `RangeError`: the back-off would have no wait to take, or a wait that
 * `setTimeout` reads as another one.
 */
function reconnectDelaysOf(given: readonly number[] | undefined): readonly number[] {
    if (given === undefined) return RECONNECT_DELAYS_MS
    if (!Array.isArray(given) || given.length === 0) {
        throw new RangeError('connect: reconnectDelaysMs must be a list of at least one wait in ms')
    }
    const bad = given.findIndex((wait) => typeof wait !== 'number' || !Number.isFinite(wait) || wait < 0)
    if (bad >= 0) {
        throw new RangeError(`connect: each wait of reconnectDelaysMs must be a finite number of 0 or more ms, not ${String(given[bad])}`)
    }
    return Object.freeze([...given])
}

/** The jitter of each back-off: a wait is its value in {@link RECONNECT_DELAYS_MS}, times 0.8 to 1.2. */
export const RECONNECT_JITTER = 0.2

/** The shortest time from the start of the last attempt to connect to an attempt that `reconnectNow` starts. */
export const RECONNECT_NOW_GAP_MS = 1_000

/**
 * After a close 4004 (the role or the MFA state changed, 1c spec section 9.3) the client connects again after a random
 * wait of 0 to this many ms, so that the clients of a role change do not all connect at once.
 */
export const SESSION_CHANGED_JITTER_MS = 1000

/**
 * The share of the server's message rate and burst (`ready.limits.ratePerSecond`, `rateBurst`) that the
 * client uses to pace the frames of its send queue (`sub`, `agg`, `keys`, `write`, `call`, `token`, `chsub`
 * and `chpub`). The rest is a margin for the time that frames take on
 * the network, so that the server refuses none with `rate_limited`.
 */
export const RATE_MARGIN = 0.8

/**
 * The wait before the client sends a frame again that the server refused with `rate_limited`. The refusal is
 * not an error for the app: a write keeps its key and its wait limit ({@link MAX_WRITE_WAIT_MS}), and a
 * subscription keeps its load.
 */
export const RATE_RETRY_MS = 1000

// How many times in a row a `sub` or an `agg` goes again after `server_busy` (spec section 8.10): the bound that the
// client has for `storage`. The answer after the last one goes to the app.
const BUSY_RETRY_ATTEMPTS = STORAGE_RETRY_ATTEMPTS

// The refusals of a write that the server does not keep with the write key, and that load can clear (spec section 14.2
// of the JS runtime): the write goes again with its key after a wait that doubles each time, BUSY_RETRY_ATTEMPTS times
// at most in a row. `rate_limited` goes again with no such bound. `server_error` is not sent again: a hook that throws
// throws again, and retries would only delay the app's error. `hook_timeout` is not sent again either: the hook limits
// count CPU time, so the same write runs past the same limit again. `write_conflict`: a row that a guard read changed
// in each attempt of the server (Ferrobase plan dav-4, Task 3e).
const RESENT_WRITE_CODES: ReadonlySet<string> = new Set(['server_busy', 'write_conflict'])

// The refusal of a write by a server in read-only mode (Ferrobase plan 9-1, ruling 14): the server did not run the write
// and did not keep the refusal with the key. The write stays in the queue, with the later writes behind it, and goes out
// again with its key after READ_ONLY_RETRY_MS (the `Retry-After: 2` of HTTP) or at the next `ready`, whichever comes
// first. It is no error for the app, and it counts no attempt. Its wait limit still holds.
const READ_ONLY = 'read_only'
export const READ_ONLY_RETRY_MS = 2000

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

/** What a connection holds back from the wire: frames that wait for a token, and the timers that send later. */
export interface SendState {
    /** The `sub`, `agg` and `write` frames in the send queue (they wait for a token of the message rate). */
    queued: number
    /** The armed timers that send a frame later: the send queue's, the waits after `rate_limited`, the reconnect. */
    timers: number
    /** The handler calls that wait for the end of a call of the caller (see `entered`). */
    deferred: number
    /** The parts of the key subscriptions that the connection holds. */
    keyParts: number
}

const sendStates = new WeakMap<Connection, () => SendState>()

// One encoder for every connection (it holds no state), made at its first use: an import must not need TextEncoder.
let utf8: TextEncoder | null = null

/**
 * The send state of a connection that `connect` made (for the tests: a client is settled only when nothing waits to be
 * sent). Not exported from the package.
 */
export function sendStateOf(connection: Connection): SendState {
    const state = sendStates.get(connection)
    if (state === undefined) {
        throw new Error('sendStateOf: a connection that connect() did not make')
    }
    return state()
}

export function connect<R extends UnknownRpc = UnknownRpc>(options: ConnectOptions): Connection<R> {
    // At the call, not at the first socket, which comes later when the token is a promise. Not `new URL`: the URL of
    // older React Native throws on `protocol`.
    if (!/^wss?:\/\//i.test(options.url)) {
        throw new TypeError(`connect: the url must start with ws:// or wss://, not ${JSON.stringify(options.url)}`)
    }
    let socket: WebSocket | null = null
    let state: ConnectionStatus = 'connecting'
    const readyListeners = new Set<(resumed: boolean) => void>()
    const closeListeners = new Set<() => void>()
    let isReady = false
    // The `ready` of the current socket had `resumed: true`: its `sub` frames can carry `since`.
    let resumed = false
    let stopped = false
    let attempt = 0
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null
    // When `reconnectTimer` fires, and when the last attempt to connect started: `reconnectNow` keeps its gap by them.
    let reconnectDue = 0
    let attemptStartedAt = 0
    let stopPageWatch: (() => void) | null = null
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
        { sub: Subscription } | { write: PendingWrite } | { agg: LiveAggregate } | KeyUnanswered
    >()
    const random = options.random ?? Math.random
    const reconnectDelays = reconnectDelaysOf(options.reconnectDelaysMs)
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
    // The `seq` of the `ready` of the current socket, and the highest `seq` of its frames: a `since` in this range
    // came from a frame of this socket (2b spec section 12).
    let readySeq = 0
    let socketSeq = 0
    // The server's clock in the `ready` of the current socket (ms): the write queue judges the age of an entry with it.
    let readyTime = 0
    // The number of the current socket: 1 for the first. A write with a queue goes out once on each socket (`sentOn`).
    let epoch = 0
    // The write key retention of the `ready` of the current socket (s): the age rule of the queue reads it.
    let readyRetention = 0
    // Who the connection is: a token source (1c spec section 25). An `Auth` of `createAuth` has its private side
    // (`link`); another `Auth` object gives its `accessToken()`. A script in plain JavaScript can omit `auth`: with no
    // token source there is no `hello` to send.
    const source: Auth | TokenSource | undefined = options.auth
    if (source === undefined || source === null) {
        throw new FerrobaseError('signed_out', 'connect needs auth: an Auth of @ferrobase/client/auth, or a token function')
    }
    const auth: Auth | null = typeof source === 'function' ? null : source
    const link: AuthLink | null = auth === null ? null : (authLinkOf(auth) ?? null)
    // A connection made while a sign-out runs would keep its queue and send a write of the user who goes (review of
    // Task 17): it is refused.
    if (auth?.state === 'signingOut') {
        throw new FerrobaseError('signed_out', 'A sign-out is running: connect after it ends, with a signed-in user')
    }
    const tokenSource: TokenSource = typeof source === 'function' ? source : (link?.tokenFor ?? (() => source.accessToken()))
    // The user of the queue's store, fixed for the life of the connection (plan Correction 4): the signed-in user, else
    // the last one (an offline cold start). A queue with no user opens no store. While an `Auth` of `createAuth` still
    // reads `lastUserId`, the user is a promise: the connection waits for it, with no socket (the ruling after Task 16),
    // and stops with `signed_out` when the read gives no user.
    const knownUser: string | null | Promise<string | null> =
        options.queue === undefined || auth === null ? null : link === null ? (auth.user?.id ?? auth.lastUserId) : link.queueUser()
    if (options.queue !== undefined && knownUser === null) {
        throw new FerrobaseError('signed_out', 'The offline queue needs a user: sign in first, or wait for auth.lastUserId')
    }
    let scopeUser: string | null = typeof knownUser === 'string' ? knownUser : null
    const userRead: Promise<string | null> | null = typeof knownUser === 'string' || knownUser === null ? null : knownUser
    const scope: QueueScope | Promise<QueueScope | null> | null =
        typeof knownUser === 'string'
            ? { server: options.url, user: knownUser }
            : knownUser === null
              ? null
              : knownUser.then((user) => (user === null ? null : { server: options.url, user }))
    // The offline write queue (sync 2c), when `options.queue` is given.
    const core: QueueCore | null =
        options.queue === undefined || scope === null ? null : createQueue({ storage: options.queue, scope, owner: newWriteKey(), now, report })
    // The server closed the connection with 4005: the writes with no answer stay in `sessionStorage` for the next page.
    let goneStale = false
    // The writes of a page before the reload that a connection with no queue may have sent (`generation.ts`): those of the
    // user of the first `ready` go out again with their keys. A key is in `sessionStorage` until its write ends.
    // (A queue keeps its own entries, with their keys, in its storage.) The storage names a user by the tag of `ready`.
    let adoptedFor: string | null = null
    // True after the first `ready` with an adoption removed the entries that are too old to send.
    let droppedExpired = false
    const inflightKeys = new Set<string>()
    // By key, for a connection with no queue: the first send of each write. `time` is that of its `ready` (the age of the
    // key), and `tag` is the user tag of that `ready` (the write is kept for that user), or null for a write that is not
    // kept: one of an impersonation session.
    const sentAs = new Map<string, { time: number; tag: string | null }>()
    // The user tag of the last `ready`; null under impersonation. Not a part of `readyUser`, which the app can read.
    let readyTag: string | null = null
    // The schema version of the last `ready`: the identity of the server when the page has no build id of its own.
    let readySchema: string | null = null
    // The answers of `requestToken`, by the id of the `token` frame.
    const tokenRequests = new Map<string, { resolve(answer: { token: string; expiresAt: number }): void; reject(error: FerrobaseError): void }>()
    // The calls with no answer, by call id. A call belongs to one socket: it is never sent on the next one (spec 8.4), so a
    // close ends each of them. `sent`: the frame went out, so the function may have run.
    const calls = new Map<string, PendingCall>()
    // `ready.limits.callLimitMs` of the current socket: the wait of a call is this and the margin (`callWaitMs`).
    let callLimitMs = 0
    // The one user of the connection: that of its first `ready`, or of the first after an impersonation started or ended.
    let connectionUser: string | null = null
    // The user and the session of the last `ready`.
    let readyUser: ReadyUser | null = null
    let readyAuth: ReadyAuth | null = null
    // The server refused the token of the last socket (close 4002: its `hello`, or the generation of its token became
    // dead, G114 R2) and no `ready` came since: one more 4002 stops.
    let refusedOnce = false
    // The session of the token that the current socket sent in its `hello`; null for a token with no `sid`.
    let socketSession: string | null = null
    // Each token request of `open` has a number: an answer for an older one is dropped.
    let tokenAttempt = 0
    // The end of the wait for a sign-in, while the token source has no token (an `Auth` that is signed out).
    let stopWaiting: (() => void) | null = null
    // The source gave no token in `signedIn` and the connection tried again at once: the next such null waits for a change
    // of the state. A token that opens a socket ends it.
    let triedAgainAtOnce = false
    // The removal of the `auth.onSignOut` hook of the connection.
    let stopSignOutHook: (() => void) | null = null
    // The removal of the watch of `auth.user`.
    let stopUserWatch: (() => void) | null = null
    // The user of a connection with no queue: the signed-in user at `connect`, else the user of the first `ready`.
    let boundUser: string | null = auth?.user?.id ?? null
    // The load of the queue is done: the loaded entries are in `writes`, before every write of the app.
    let loaded = core === null
    // The writes that the app made before the load ended, in call order: they run after it.
    // `run` does the write; `fail` ends it with an error (a close or a sign-out before the load ended).
    const beforeLoad: { run(): void; fail(error: FerrobaseError): void }[] = []
    // `signOut` ended the writes and the connection (once).
    let signedOut = false
    // The delete of the store by `signOut`: a call while it runs or after it succeeded gets it; after a failure it is null,
    // so that the next call tries the delete again.
    let signingOut: Promise<void> | null = null
    // The socket number of the `markSent` in flight: no write goes out on that socket until it settled.
    let marking: number | null = null
    // The writes whose `clearOlder` is in flight: at most one call for each entry.
    const ordering = new Set<PendingWrite>()
    // The loaded and adopted writes with no answer yet, by key.
    const restoredByKey = new Map<string, RestoredWrite>()
    const restoredListeners = new Set<(write: RestoredWrite) => void>()
    // The channel handles of the app (protocol 8). Their `chsub` and `chpub` frames take a token of the send queue; a
    // `chunsub` takes none, as an `unsub`. They need no load of the queue's store: they carry no rows.
    const channels = createChannels({
        ready: () => isReady && socket !== null,
        newId,
        sendPaced: (prepare) => sendPaced({ prepare }),
        sendNow: (text) => socket?.send(text),
        tooLarge: (text) => tooLarge(text),
        frameTooLarge: (what) => frameTooLarge(what),
        callHandler: (run) => {
            callHandler(run)
        },
        afterRateRetry: (then) => afterRateRetry(then),
    })
    // The limits of the last `ready`, for the Yjs documents.
    let readyLimits: WireLimits | null = null
    // The Yjs documents (protocol 9): their binary frames go at once, with no place in the paced send queue.
    const yjs = createYjsSlot({
        ready: () => (isReady && socket !== null && readyLimits !== null && readyUser !== null ? { limits: readyLimits, user: readyUser } : null),
        user: () => readyUser?.id ?? null,
        failure: () => permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null),
        send: (frame) => {
            if (isReady) {
                socket?.send(frame)
            }
        },
        now,
        report,
        documents: () => core?.documents ?? null,
        pendingInsert: (documentId) => inserts.wait(documentId),
    })

    // A document waits while the queue loads, and while a write that inserts it has no answer.
    const inserts = createInsertWaiters(
        (documentId) =>
            !loaded ||
            [...writes.values()].some((write) => {
                if (write.seq !== null) {
                    return false
                }
                const ops: WriteOp[] = write.ops ?? JSON.parse(write.entry?.ops ?? '[]')
                return ops.some((op) => op.op === 'insert' && Object.values(op.row).includes(documentId))
            })
    )

    // The change signal watches of the app (protocol 9). A `watch` takes a token of the send queue; an `unwatch` takes
    // none. As the channels, they need no load of the queue's store.
    const watches = createWatches({
        ready: () => isReady && socket !== null,
        newId,
        sendPaced: (prepare) => sendPaced({ prepare }),
        sendNow: (text) => socket?.send(text),
        callHandler: (run) => {
            callHandler(run)
        },
        afterRateRetry: (then) => afterRateRetry(then),
    })

    function newId(prefix: string): string {
        return `${prefix}${nextId++}`
    }

    function send(message: ClientMessage) {
        socket?.send(JSON.stringify(message))
    }

    // Puts a frame (`sub`, `agg`, `keys`, `write`, `call`, `token`, `chsub`, `chpub`) in the send queue and sends what
    // the bucket allows.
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
    // wire (see the write-order invariant). The first refused write that cannot go stops the later ones. Then the queued
    // writes behind them, which a drain did not take while they waited, go out (`drain`).
    function resendRefusedWrites() {
        for (const [wireId, write] of writes) {
            if (!write.heldBack) {
                continue
            }
            if (!write.retryDue || laterOnWire(write) || write.unmarking || write.withheld) {
                break
            }
            write.heldBack = false
            write.heldFor = null
            write.retryDue = false
            sendWrite(wireId, write)
        }
        drain()
    }

    // The storage steps of the overtaken rule that run now (`orderStep`): write frames wait for them (`flushOutbox`).
    let orderSteps = 0

    // Counts `step` until it settles; then the write frames that waited go out.
    function orderStep<T>(step: Promise<T>): Promise<T> {
        orderSteps += 1
        const done = () => {
            orderSteps -= 1
            if (orderSteps === 0) {
                flushOutbox()
                drain()
            }
        }
        step.then(done, done)
        return step
    }

    // A later write of the connection is on the current socket with no answer.
    function laterOnWire(write: PendingWrite): boolean {
        return [...unanswered.values()].some((pending) => 'write' in pending && pending.write.order > write.order)
    }

    // The order of the earliest write that waits to be sent again; the writes after it wait too.
    function firstRefusedWrite(): number {
        let first = Number.POSITIVE_INFINITY
        for (const write of writes.values()) {
            // A write that a discard withholds holds the later ones too: if the discard fails, it goes out first.
            if (write.heldBack || write.withheld) {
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
            // While a storage step of the overtaken rule runs (a mark, the refusal of an overtaken write), no write frame
            // goes out: a crash must never find a later write on the wire with the earlier one unmarked in the store.
            // While the marks of a batch are stored, the later write frames wait behind it.
            if (frame.write !== undefined && (frame.write.order > blockedAfter || orderSteps > 0 || marking === epoch)) {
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
            if (frame.write?.entry?.sentUnder === null) {
                markLeaving(ws, index)
                continue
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
    // `retries`: how many times the frame went again before; each one doubles the wait.
    function afterRateRetry(then: () => void, retries = 0) {
        afterDelay(then, RATE_RETRY_MS * 2 ** retries)
    }

    // Runs `then` after `delay` ms, unless the socket closes first.
    function afterDelay(then: () => void, delay: number) {
        const timer = setTimeout(() => {
            retryTimers.delete(timer)
            then()
        }, delay)
        retryTimers.add(timer)
    }

    // True when the frame is larger than the server takes. The limit is in bytes of UTF-8, and a UTF-16
    // unit is at most 3 bytes, so only a frame between a third of the limit and the limit is counted.
    function tooLarge(text: string, limit = maxFrameBytes): boolean {
        if (text.length > limit) {
            return true
        }
        return text.length * 3 > limit && (utf8 ??= new TextEncoder()).encode(text).length > limit
    }

    function frameTooLarge(what: string, limit = maxFrameBytes): FerrobaseError {
        return new FerrobaseError(
            'frame_too_large',
            `The ${what} is larger than the ${limit} bytes that the server takes in one frame; it was not sent. Send less in one call.`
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
        const { orderBy, limit, expand, search } = sub.query
        const message: ClientMessage & { t: 'sub' } = { t: 'sub', id: wireId, collection: sub.collection, where: sub.where }
        // A search keeps its `limit` and has no `since`: the server refuses `until` beside it, and answers it with a
        // snapshot only (1d spec 10.3). `subscribe` made sure that it has `orderBy` and `limit`.
        if (search !== undefined) {
            return { ...message, search, orderBy, limit }
        }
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
        const text = write.entry === null ? JSON.stringify({ t: 'write', id: wireId, key: write.key, ops: write.ops }) : writeFrame(wireId, write.key, write.entry.ops)
        write.sentOn = epoch
        // The server closes the socket at a frame over its limit and would never answer this write: it
        // fails here, and is not sent again. Its `ready` can have a lower limit than an earlier one had.
        if (tooLarge(text)) {
            const error = frameTooLarge('write')
            if (write.entry !== null) {
                refuseQueued(wireId, write, error.code, error.message)
                return
            }
            writes.delete(wireId)
            forgetInflight(write.key)
            write.reject(error)
            return
        }
        const prepare = () => {
            if (writes.get(wireId) !== write || write.seq !== null) {
                return null
            }
            if (write.withheld) {
                // A discard waits for its storage step: no frame now. If the discard fails, the next drain sends it.
                write.sentOn = 0
                return null
            }
            write.resent = write.firstSentAt !== null
            if (core === null && readyUser !== null && !sentAs.has(write.key)) {
                sentAs.set(write.key, { time: readyTime, tag: readyAuth?.kind === 'impersonation' ? null : readyTag })
            }
            write.firstSentAt ??= now()
            write.markedUnsent = false
            unanswered.set(wireId, { write })
            return text
        }
        sendPaced({ prepare, write })
    }

    // Not an error for the app: the server did not run the write. It goes out again with its key, inside its wait limit;
    // a socket that closes meanwhile sends it after its ready. The later writes wait behind it, so that the server gets
    // the writes in the order of the app.
    // A write with no entry waits RATE_RETRY_MS (2a). A queued write counts the `rate_limited` answers in a row: it
    // waits RATE_RETRY_MS, doubled for each answer, at most RATE_RETRY_MAX_MS, and from STALLED_AFTER in a row the
    // status says `stalled` (a ruling: a server that never takes the write must not leave the app with no sign). A
    // transient code of a queued write (the server did not run the batch) counts an attempt and waits
    // `transientDelay(attempts)`; from STALLED_AFTER attempts the status says `stalled`, so that the app can show "not
    // saved yet" and offer `discard`. A transient answer starts the count of `rate_limited` answers again (the other answers
    // end the write).
    function holdBack(write: PendingWrite, code: string) {
        write.heldBack = true
        write.heldFor = code
        write.retryDue = false
        if (write.entry !== null && core !== null && laterOnWire(write)) {
            // The later write can be applied before this one goes out again: the entry keeps the mark for a restart.
            write.behind = true
            // A mark that cannot be stored: the write ends as overtaken now (its refusal is a step of the rule too), as a
            // failed clear does; else a crash would leave it in the store with no mark, and a restart would send it before
            // the later write (spec correction 28).
            orderStep(core.markHeld(write.entry, code)).catch(() => {
                const wireId = [...writes].find(([, each]) => each === write)?.[0]
                if (wireId !== undefined) {
                    write.behind = false
                    refuseQueued(wireId, write, code, OVERTAKEN_UNKNOWN, true)
                }
            })
        }
        const due = () => {
            if (write.heldBack) {
                write.retryDue = true
                resendRefusedWrites()
            }
        }
        if (code === READ_ONLY) {
            // A fixed wait and no count: the mode ends when the server says so. A close before the wait ends the timer, and
            // the next ready sends the write (`holdWritesOnClose`).
            afterDelay(due, READ_ONLY_RETRY_MS)
            return
        }
        if (write.entry === null) {
            // A code of RESENT_WRITE_CODES waits twice as long each time (`busyRetries` counts them).
            afterRateRetry(due, code === 'rate_limited' ? 0 : Math.max(write.busyRetries - 1, 0))
            return
        }
        if (code === 'rate_limited') {
            write.rateAnswers += 1
            const answers = write.rateAnswers
            if (answers >= STALLED_AFTER) {
                core?.setStalled({ key: write.key, code, attempts: answers })
            } else if (core?.api.status().stalled?.code === 'rate_limited') {
                // A new count of `rate_limited` answers: an older `stalled` of that code ends. A `stalled` that transient
                // attempts set stays: the write still has no answer that it can keep.
                clearStalled(write)
            }
            afterDelay(due, Math.min(RATE_RETRY_MS * 2 ** (answers - 1), RATE_RETRY_MAX_MS))
            return
        }
        write.rateAnswers = 0
        const attempts = (write.transient?.attempts ?? 0) + 1
        write.transient = { code, attempts }
        if (attempts >= STALLED_AFTER) {
            core?.setStalled({ key: write.key, code, attempts })
        }
        afterDelay(due, transientDelay(attempts))
    }

    // Another answer to a stalled write, or its end: the status no longer says `stalled` for it.
    function clearStalled(write: PendingWrite) {
        if (core !== null && core.api.status().stalled?.key === write.key) {
            core.setStalled(null)
        }
    }

    // A write of the queue that the server refused, or that can never go out (its key is past the retention, its frame is
    // over the limit): the entry leaves the queue with a refused write in the store (`onRefused`), and `answered` rejects.
    // It is never sent again. The later writes go on.
    // `answered` rejects after the refusal is in the store (and in `refused()`, with `onRefused`), so that a caller that
    // reads the refusal finds it stored. The refusal of an overtaken write is a step of the overtaken rule: write frames wait
    // for it (`orderStep`).
    function refuseQueued(
        wireId: string,
        write: PendingWrite,
        code: string,
        message: string,
        overtaken = false,
        details: { field?: string; reason?: string } = {}
    ) {
        writes.delete(wireId)
        unanswered.delete(wireId)
        clearStalled(write)
        const refusal = new FerrobaseError(code, message, undefined, details)
        if (write.entry !== null && core !== null) {
            // The refused write keeps the field and the app's reason of the server (protocol 6, part 3a): a form shows
            // the error at its field from `refused()`.
            const settling = core.settle(write.entry, { code, message, ...details })
            if (overtaken) orderStep(settling)
            void settling.then(() => write.reject(refusal))
        } else {
            write.reject(refusal)
        }
        core?.poke()
        flushOutbox()
    }

    const OVERTAKEN_UNKNOWN =
        'The server did not run this write, and a later write that may be applied was on the wire; sent again, this write could come after it. This write was not stored'

    // A held-back write whose later write turned out not applied (refused, held back too): the mark leaves the store before
    // the write goes out again. If the mark cannot be cleared, the write ends as overtaken, as a restart would decide.
    function releaseBehind() {
        for (const [wireId, write] of writes) {
            if (!write.behind || laterOnWire(write) || write.entry === null || core === null) {
                continue
            }
            write.behind = false
            write.unmarking = true
            core.markHeld(write.entry, null).then(
                () => {
                    write.unmarking = false
                    resendRefusedWrites()
                },
                () => {
                    write.unmarking = false
                    if (writes.get(wireId) === write) {
                        refuseQueued(wireId, write, write.heldFor ?? 'rate_limited', OVERTAKEN_UNKNOWN, true)
                    }
                }
            )
        }
    }

    // A stored entry with the mark of the overtaken rule, loaded or adopted: the outcome of the later write is not known,
    // so it ends as overtaken with the code of its wait and is never sent (spec section 7).
    function refuseMarked(entry: QueueEntry): boolean {
        if (entry.heldFor === null || core === null) {
            return false
        }
        void orderStep(core.settle(entry, { code: entry.heldFor, message: OVERTAKEN_UNKNOWN }))
        return true
    }

    // On a ready socket: an entry that a connection sent before under a `ready` whose key the server no longer keeps
    // cannot be sent again (the server would run it a second time: spec section 11). It ends as `unknown_outcome`. A
    // write that this socket carries is not checked: its key is young.
    function refuseExpired(retentionSeconds: number) {
        for (const [wireId, write] of [...writes]) {
            const sentUnder = write.entry?.sentUnder ?? null
            if (!write.stored || write.seq !== null || write.sentOn === epoch || write.markedUnsent || sentUnder === null || !isExpired(sentUnder, readyTime, retentionSeconds)) {
                continue
            }
            refuseQueued(wireId, write, 'unknown_outcome', 'The server no longer keeps the key of this write; the write was sent before and may or may not be stored')
        }
    }

    // The `write` frame of a queue entry, built from the stored text: every send has the same payload, so the server's
    // payload hash of the key is the same on every send (spec section 7).
    function writeFrame(wireId: string, key: string, opsText: string): string {
        return `{"t":"write","id":${JSON.stringify(wireId)},"key":"${key}","ops":${opsText}}`
    }

    // A pending write. With an entry it has no wait limit: the queue keeps it until the server answers.
    function pendingWrite(key: string, ops: WriteOp[] | null, entry: QueueEntry | null, resolve: () => void, reject: (error: FerrobaseError) => void): PendingWrite {
        const leave = () => {
            endWait(write)
            if (entry !== null) {
                restoredByKey.delete(key)
                core?.poke()
            }
        }
        const write: PendingWrite = {
            key,
            order: nextId,
            heldBack: false,
            transient: null,
            heldFor: null,
            rateAnswers: 0,
            busyRetries: 0,
            retryDue: false,
            behind: false,
            unmarking: false,
            withheld: false,
            markedUnsent: false,
            ops,
            place: null,
            entry,
            stored: entry === null,
            storing: Promise.resolve(),
            ordered: entry === null,
            sentOn: 0,
            firstSentAt: null,
            resent: false,
            timer: null,
            seq: null,
            carried: false,
            resolve: () => {
                leave()
                resolve()
            },
            reject: (error) => {
                leave()
                reject(error)
            },
        }
        return write
    }

    // A loaded or adopted entry: stored, not ordered, with its `RestoredWrite`. Its first send here counts as a repeat
    // when another connection sent it before, so that a stored answer waits for the resumed snapshots.
    function restoredWrite(entry: QueueEntry): PendingWrite | null {
        const n = entry.n
        if (n === null) {
            return null
        }
        let resolve: () => void = () => {}
        let reject: (error: FerrobaseError) => void = () => {}
        const settled = new Promise<void>((yes, no) => {
            resolve = yes
            reject = no
        })
        // A refusal with no listener is not an unhandled rejection.
        settled.catch(() => {})
        const write = pendingWrite(entry.key, null, entry, resolve, reject)
        write.stored = true
        write.firstSentAt = entry.sentUnder === null ? null : entry.createdAt
        restoredByKey.set(entry.key, { key: entry.key, n, mutations: entry.mutations, createdAt: entry.createdAt, settled, after: null })
        return write
    }

    function announceRestored(keys: readonly string[]) {
        for (const key of keys) {
            const restored = restoredByKey.get(key)
            if (restored === undefined) {
                continue
            }
            for (const listener of [...restoredListeners]) {
                try {
                    listener(restored)
                } catch (cause) {
                    const detail = cause instanceof Error ? cause.message : String(cause)
                    report(new FerrobaseError('handler_failed', `A listener of the restored writes threw: ${detail}`))
                }
            }
        }
    }

    // Entries that `clearOlder` adopted from an owner that died: they join `writes` in `n` order (so before the write
    // whose call adopted them), and the writes get new `order` values in the new order.
    function placeAdopted(entries: readonly QueueEntry[]) {
        // After a close or a sign-out no write of the queue is made: it would never settle (see the load).
        if (stopped) {
            return
        }
        // The store gives each list of adopted entries in `n` order (contract cases 12 and 21), so `added` is in order.
        const added: [string, PendingWrite][] = []
        for (const entry of entries) {
            const write = refuseMarked(entry) ? null : restoredWrite(entry)
            if (write !== null) {
                added.push([newId('w'), write])
            }
        }
        const merged: [string, PendingWrite][] = []
        for (const pair of writes) {
            const n = pair[1].entry?.n ?? Number.POSITIVE_INFINITY
            while (added.length > 0 && (added[0]?.[1].entry?.n ?? 0) < n) {
                merged.push(added.shift() as [string, PendingWrite])
            }
            merged.push(pair)
        }
        merged.push(...added)
        writes.clear()
        // An adopted write after a live write sorts its overlay above that write (`RestoredWrite.after`): the server
        // applies it later, so the screen must show it on top.
        let livePlace: TransactionPlace | null = null
        for (const [wireId, write] of merged) {
            write.order = nextId++
            writes.set(wireId, write)
            if (write.place !== null) {
                livePlace = write.place
                continue
            }
            const restored = restoredByKey.get(write.key)
            if (restored !== undefined && entries.some((entry) => entry.key === write.key)) {
                restored.after = livePlace
            }
        }
        const keys = entries.map((entry) => entry.key)
        // The callback runs inside a storage operation (of this store or of another one): no store call and no app code here.
        queueMicrotask(() => {
            announceRestored(keys)
            drain()
        })
    }

    // Starts the order check of the write's entry (spec decision 33). At most one call for each entry; calls for
    // different entries can be in flight together. Each call waits only for smaller numbers, so no cycle of waits.
    function order(write: PendingWrite) {
        const entry = write.entry
        if (core === null || entry === null || ordering.has(write)) {
            return
        }
        ordering.add(write)
        core.clearOlder(entry, placeAdopted).then(
            () => {
                ordering.delete(write)
                write.ordered = true
                drain()
            },
            () => {
                // Reported by the core. The write stays and is not sent; the next drain asks again.
                ordering.delete(write)
            }
        )
    }

    // Stores `sentUnder` for the entries that go out for the first time, in one storage step, before their frames.
    // `sentUnder` is stored when an entry's frame leaves for the socket, and before it (spec sections 9 and 11; the group
    // review of Tasks 15 and 16, probe R1). The batch is the write frames at `index` of the send queue, in a row, that can
    // leave now: as many as the bucket has tokens for. Their tokens are taken now, the marks of the unmarked ones are
    // stored in ONE step, and then the frames go, in the tick of the end of that step. A frame that waits for a token or
    // for an order step is not marked. If the socket closes during the step, the frames did not leave: each write keeps
    // `markedUnsent`, and the age rule of this process does not refuse it.
    function markLeaving(ws: WebSocket, index: number) {
        if (core === null) {
            return
        }
        let room = bucket === null ? Number.POSITIVE_INFINITY : Math.floor(bucket.tokens)
        let end = index
        while (end < outbox.length && room > 0 && outbox[end]?.write !== undefined) {
            end += 1
            room -= 1
        }
        const batch = outbox.splice(index, end - index)
        if (bucket !== null) {
            bucket.tokens -= batch.length
        }
        const entries = batch.flatMap((frame) => (frame.write?.entry?.sentUnder === null ? [frame.write.entry] : []))
        const at = epoch
        marking = at
        // The frames that can leave now go; the others are given back (the final review of 2c, F1 to F3). The server can
        // hold back an earlier write while the marks are stored, and a step of the overtaken rule can start: then the
        // checks of `flushOutbox` apply. The batch is in order, so the frames from the first one that cannot leave stay.
        // A write of the batch is not on the wire before its frame leaves, so the overtaken rule does not count it.
        const leave = (): QueuedFrame[] => {
            const blockedAfter = firstRefusedWrite()
            for (const [index, frame] of batch.entries()) {
                if (orderSteps > 0 || (frame.write?.order ?? 0) > blockedAfter) {
                    return batch.slice(index)
                }
                const text = frame.prepare()
                if (text !== null) {
                    ws.send(text)
                }
            }
            return []
        }
        const stay = (frames: QueuedFrame[]): PendingWrite[] => {
            // The frames did not leave: a later drain puts them in the send queue again. A write that the batch of a later
            // socket already holds (its `sentOn` is that socket's) keeps its place there: else that socket sent it twice.
            const stayed: PendingWrite[] = []
            for (const frame of frames) {
                if (frame.write !== undefined && frame.write.sentOn === at) {
                    frame.write.sentOn = 0
                    stayed.push(frame.write)
                }
            }
            return stayed
        }
        core.markSent(entries, readyTime).then(
            () => {
                if (marking === at) {
                    marking = null
                }
                const left = epoch === at && socket === ws && isReady ? leave() : batch
                if (left.length > 0 && epoch === at && bucket !== null) {
                    // The tokens of the frames that did not leave go back to the bucket of this socket.
                    bucket.tokens = Math.min(bucket.capacity, bucket.tokens + left.length)
                }
                clearMarks(stay(left).filter((write) => write.entry !== null && entries.includes(write.entry)))
                flushOutbox()
                drain()
            },
            () => {
                // Reported by the core. The writes keep a null `sentUnder`: the next drain sends and marks them again.
                if (marking === at) {
                    marking = null
                }
                stay(batch)
            }
        )
    }

    // The writes whose `sentUnder` a step stored and whose frames did not leave (the socket closed during the step): the
    // mark leaves the store before a write goes out again, so that a crash does not leave a never-sent write that a
    // restart would refuse for its age (the re-review of the Group 4 fixes, N3). Until then the age rule of this process
    // does not refuse it (`markedUnsent`). A failed clear is reported by the core; this process still knows that the write
    // never left, so `markedUnsent` stays and its age rule does not refuse it (the review of Tasks 17 and 18, P2). A
    // restart decides from the store, where the mark stays.
    function clearMarks(stayed: PendingWrite[]) {
        const entries = stayed.flatMap((write) => (write.entry === null ? [] : [write.entry]))
        if (core === null || entries.length === 0) {
            return
        }
        for (const write of stayed) {
            write.markedUnsent = true
            write.unmarking = true
        }
        const done = (cleared: boolean) => {
            for (const write of stayed) {
                if (cleared) {
                    write.markedUnsent = false
                }
                write.unmarking = false
            }
            drain()
        }
        core.clearSent(entries).then(
            () => done(true),
            () => done(false)
        )
    }

    // A write of the queue that this socket has not carried and that has no answer.
    function unsent(write: PendingWrite): write is PendingWrite & { entry: QueueEntry } {
        return write.entry !== null && write.seq === null && write.sentOn !== epoch
    }

    // Sends the writes of the queue that can go, in order (spec sections 7 and 9). It runs at `ready`, after each
    // `store`, after each `clearOlder` and after each `markSent`, and does nothing with no ready socket, before the load,
    // or while a `markSent` of this socket is in flight. The pass takes the writes in order up to the first one that
    // cannot go: not stored, withheld by a discard, behind a held-back write, or not ordered (it starts the `clearOlder`
    // of each write that is not ordered up to that point, as calls for different entries can be in flight together).
    // `sentUnder` is stored when an entry goes on the wire for the first time (spec section 11): the writes of this pass
    // that have none get it in ONE storage step before their frames (spec section 9, step 4), and the pass sends them
    // after it. An entry that waits behind a held-back write is not marked.
    function drain() {
        if (core === null || !loaded || !isReady || marking === epoch) {
            return
        }
        // Each pass checks the age, so that an entry that comes after the `ready` (loaded, adopted) is checked too.
        refuseExpired(readyRetention)
        const blockedAfter = firstRefusedWrite()
        const going: [string, PendingWrite][] = []
        let ordered = true
        for (const [wireId, write] of writes) {
            if (!unsent(write)) {
                continue
            }
            if (!write.stored || write.withheld || write.unmarking || write.order > blockedAfter) {
                break
            }
            if (!write.ordered) {
                order(write)
                ordered = false
            }
            if (ordered) {
                going.push([wireId, write])
            }
        }
        // The send queue marks each entry when its frame leaves (`markLeaving`).
        for (const [wireId, write] of going) {
            sendWrite(wireId, write)
        }
    }

    // The subscriptions, key subscriptions and aggregates of a ready socket go out. With a queue, only after the load of
    // the store: the restored overlays must be on the screen before a snapshot can show a row (no flash of the server's
    // value; the group review of Tasks 15 and 16, probe R6). `ready` calls it when the load ended, else the load does.
    function sendSubscriptions() {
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
            keys.ready(expanding)
        }
        // An aggregate has no number to resume from, resumed or not: it is asked for again, and the
        // answer replaces its groups.
        for (const agg of aggs.values()) {
            sendAgg(agg)
        }
    }

    // The body of `write` with a queue: the checks, the entry, and the storage step (plan decision 13).
    function queued(ops: WriteOp[], writeOptions?: WriteOptions, place?: TransactionPlace): QueuedWrite {
        const key = newWriteKey()
        let storedYes: () => void = () => {}
        let storedNo: (error: FerrobaseError) => void = () => {}
        const stored = new Promise<void>((yes, no) => {
            storedYes = yes
            storedNo = no
        })
        // `connection.write` gives only `answered`; a rejected `stored` that nobody reads is not an unhandled rejection.
        stored.catch(() => {})
        let answeredYes: () => void = () => {}
        let answeredNo: (error: FerrobaseError) => void = () => {}
        const answered = new Promise<void>((yes, no) => {
            answeredYes = yes
            answeredNo = no
        })
        const fail = (error: FerrobaseError) => {
            storedNo(error)
            answeredNo(error)
        }
        const run = () => {
            if (core === null) {
                return
            }
            if (ops.length === 0) {
                storedYes()
                answeredYes()
                return
            }
            const invalid = checkWriteOps(ops, writeOptions?.jsonFields ?? NO_JSON_FIELDS)
            if (invalid) {
                fail(invalid)
                return
            }
            if (permanentFailure) {
                fail(permanentFailure)
                return
            }
            if (stopped) {
                fail(new FerrobaseError('offline', 'The connection is closed'))
                return
            }
            const signingOut = signingOutRefusal()
            if (signingOut !== null) {
                fail(signingOut)
                return
            }
            // Another user signed in, and this connection has not stopped yet (an app listener of `auth` ran before its
            // own watch): the write must not go into the queue of the user before (review of Task 17).
            const signedInNow = auth?.user?.id
            if (signedInNow !== undefined && scopeUser !== null && signedInNow !== scopeUser) {
                fail(new FerrobaseError('closed', 'Another user signed in; the connection of the user before takes no write'))
                return
            }
            const opsText = JSON.stringify(ops)
            const wireId = newId('w')
            const limit = core.maxFrameBytes()
            if (tooLarge(writeFrame(wireId, key, opsText), limit)) {
                fail(frameTooLarge('write', limit))
                return
            }
            const mutations = writeOptions?.mutations ?? []
            const refusal = core.refusalOf(opsText.length + JSON.stringify(mutations).length)
            if (refusal !== null) {
                fail(refusal)
                return
            }
            const entry = core.create(key, opsText, mutations)
            const write = pendingWrite(key, null, entry, answeredYes, answeredNo)
            write.place = place ?? null
            writes.set(wireId, write)
            // No `sentUnder` at the add: an entry is marked only when its frame goes out (a drain marks it before the
            // frame), so an entry that waits (behind a held-back write, for the order check of a living owner) is never
            // taken for one that was sent.
            const storing = core.store(entry, null)
            storing.then(
                () => {
                    write.stored = true
                    storedYes()
                    drain()
                },
                (cause: unknown) => {
                    const error = cause instanceof FerrobaseError ? cause : new FerrobaseError('queue_storage', String(cause))
                    storedNo(error)
                    if (writes.get(wireId) === write) {
                        writes.delete(wireId)
                        write.reject(error)
                        inserts.notify()
                    }
                    drain()
                }
            )
            // Registered after the handlers above, so a reaction on `write.storing` runs after `stored` settled.
            write.storing = storing.then(
                () => undefined,
                () => undefined
            )
        }
        if (loaded) {
            run()
        } else {
            beforeLoad.push({ run, fail })
        }
        return { key, stored, answered }
    }

    // Ends a queued write that has no answer with `error` (a close, a sign-out, a discard): `answered` rejects after
    // `stored` settled, so a caller never sees the answer of a write before it knows whether it was stored.
    function rejectAfterStored(write: PendingWrite, error: FerrobaseError) {
        if (write.stored) {
            write.reject(error)
            return
        }
        void write.storing.then(() => write.reject(error))
    }

    // `close()` or `signOut()` with a queue: each queued write that the server answered `ok` resolves (its row is
    // stored); each one with no answer rejects with `error`, and so does each write that waits for the load. The
    // entries stay in the store (a sign-out deletes the store after this).
    function endQueuedWrites(error: FerrobaseError) {
        for (const pending of beforeLoad.splice(0)) {
            pending.fail(error)
        }
        for (const [wireId, write] of [...writes]) {
            if (write.entry === null) {
                continue
            }
            writes.delete(wireId)
            unanswered.delete(wireId)
            if (write.seq !== null) {
                write.resolve()
            } else {
                rejectAfterStored(write, error)
            }
        }
        core?.setStalled(null)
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
        } else if (write.heldBack && write.heldFor !== null && write.heldFor !== 'rate_limited') {
            // The server refused each send with a refusal that it did not keep: the write is not stored.
            write.reject(new FerrobaseError(write.heldFor, `The server refused the write with ${write.heldFor} until its wait limit passed; the write was not stored`))
            flushOutbox()
        } else if (write.heldBack || (write.firstSentAt === null && isReady)) {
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
        // No write waits for a transient retry now: the next `ready` sends them all.
        core?.setStalled(null)
        // The overtaken rule (a ruling of the group review of Tasks 11 to 14): a held-back write whose later write was on
        // the wire with no answer cannot go out again, because that later write may be applied.
        for (const [wireId, write] of [...writes]) {
            if (write.behind && write.entry !== null) {
                write.behind = false
                refuseQueued(wireId, write, write.heldFor ?? 'rate_limited', OVERTAKEN_UNKNOWN, true)
            }
        }
        for (const write of writes.values()) {
            // The next `ready` sends every unanswered write again, in order. A queued write keeps its count of
            // transient refusals (`transient`).
            write.heldBack = false
            write.heldFor = null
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

    // The key limits that the last `ready` told (optional fields).
    let serverKeyLimits: { values: number | undefined; bytes: number | undefined } = { values: undefined, bytes: undefined }

    const keys = createKeySubscriptions({
        sendPaced: (prepare) => sendPaced({ prepare }),
        send,
        unanswered,
        awaitedSnapshots,
        snapshotNoLongerAwaited,
        settleCarriedWrites,
        callHandler,
        report,
        tooLarge,
        frameTooLarge,
        newId,
        afterRateRetry,
        socket: {
            // With a queue, the key subscriptions also wait for the load of the store (`sendSubscriptions`).
            get isReady() {
                return isReady && loaded
            },
            get resumed() {
                return resumed
            },
            get readySeq() {
                return readySeq
            },
            get socketSeq() {
                return socketSeq
            },
        },
        // The app's limits (a test seam), else those of the last `ready`, else the protocol's.
        keyLimits: {
            get values() {
                return options.keyLimits?.values ?? serverKeyLimits.values ?? MAX_KEY_VALUES
            },
            get bytes() {
                return options.keyLimits?.bytes ?? serverKeyLimits.bytes ?? MAX_KEY_SET_BYTES
            },
        },
    })

    // The only way out of `awaitedSnapshots`: every exit can empty the set, so each one settles.
    function snapshotNoLongerAwaited(wireId: string) {
        awaitedSnapshots.delete(wireId)
        settleCarriedWrites()
    }

    // A write that the server applied after an earlier write that it did not run (`rate_limited`, a code of
    // RESENT_WRITE_CODES, or a transient code of a queued write; the two were on the way together): sending the earlier
    // one again would apply it after the later one, so it rejects with the code of its wait and is not stored. A queued
    // write leaves the queue as a refusal, so the next start does not send it either.
    function rejectOvertakenWrites(applied: PendingWrite) {
        let rejected = false
        for (const [wireId, write] of writes) {
            if (!write.heldBack || write.order >= applied.order) {
                continue
            }
            rejected = true
            if (write.entry !== null) {
                refuseQueued(wireId, write, write.heldFor ?? 'rate_limited', 'The server did not run this write, and a later write was applied first; this write was not stored', true)
                continue
            }
            writes.delete(wireId)
            const code = write.heldFor ?? 'rate_limited'
            const message =
                code === 'rate_limited'
                    ? 'The server refused this write for its message rate, and a later write was applied first; this write was not stored'
                    : `The server refused this write with ${code}, and a later write was applied first; this write was not stored`
            write.reject(new FerrobaseError(code, message))
        }
        // The writes that waited behind it can go now.
        if (rejected) {
            flushOutbox()
        }
    }

    // Reports a problem that has no caller to throw to. It never throws: a failing reporter falls
    // back to the default one, and a failing default does nothing more.
    function report(error: FerrobaseError) {
        if (callDepth > 0) {
            later(() => report(error))
            return
        }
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
                const message = 'The server closed the connection because this write was larger than it takes in one frame; the write was not stored'
                if (pending.write.entry !== null) {
                    refuseQueued(wireId, pending.write, 'frame_too_large', message)
                    return
                }
                writes.delete(wireId)
                forgetInflight(pending.write.key)
                pending.write.reject(new FerrobaseError('frame_too_large', message))
            } else if ('sub' in pending) {
                if (subByWireId.get(wireId) !== pending.sub) {
                    continue
                }
                endSubscription(
                    pending.sub,
                    new FerrobaseError('frame_too_large', 'The server closed the connection because this subscription was larger than it takes in one frame')
                )
            } else if ('keyPart' in pending || 'keyFrame' in pending) {
                if (!keys.refusedFrame(wireId, pending)) {
                    continue
                }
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

    // RULE: the connection never calls a handler (or `onProtocolError`) inside a call that the app or a collection
    // made into it (`subscribe`, `subscribeKeys` with its `change` and `end`, `aggregate`, `write`, and the end
    // functions that they return). The caller can be in a store write (TanStack DB starts and ends loads while a
    // collection writes), and a handler that writes to the store there would write inside that write. Each such call
    // runs in `entered`; a handler or a report inside it waits in `deferred` and runs in a microtask after the call, in
    // order. Only `onSent` of a key subscription runs at once (see its doc comment).
    let callDepth = 0
    const deferred: (() => void)[] = []

    function runDeferred() {
        for (let call = deferred.shift(); call !== undefined; call = deferred.shift()) {
            call()
        }
    }

    function later(call: () => void) {
        deferred.push(call)
        if (deferred.length === 1) {
            queueMicrotask(runDeferred)
        }
    }

    function entered<A extends unknown[], R>(call: (...args: A) => R): (...args: A) => R {
        return (...args) => {
            callDepth += 1
            try {
                return call(...args)
            } finally {
                callDepth -= 1
            }
        }
    }

    // A failure that is known when the caller starts a subscription or an aggregate: its handler runs after the call
    // returns (see the rule above), and not at all when the caller ends it first. Returns the end function of the call.
    function failLater(onError: ((error: FerrobaseError) => void) | undefined, failure: FerrobaseError): () => void {
        let ended = false
        later(() => {
            if (!ended && onError) {
                callHandler(() => onError(failure))
            }
        })
        return () => {
            ended = true
        }
    }

    // A handler is the caller's code: its failure must not stop the message loop or the bookkeeping.
    // Returns false when it threw. Inside a call of the caller it runs later (see the rule above) and returns true,
    // unless `now`.
    function callHandler(call: () => void, now = false): boolean {
        if (callDepth > 0 && !now) {
            later(() => callHandler(call))
            return true
        }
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


    // A new attempt to connect. It first gets the token of the `hello` from the token source (1c spec section 25); a
    // token that the source gives at once (not a promise) opens the socket at once.
    function open(reason: TokenReason = 'connect') {
        state = 'connecting'
        isReady = false
        attemptStartedAt = now()
        tokenAttempt += 1
        const attempt = tokenAttempt
        const take = (token: string | null) => {
            if (stopped || attempt !== tokenAttempt) {
                return
            }
            if (token === null) {
                waitForToken()
                return
            }
            try {
                openSocket(token)
            } catch (error) {
                const message = `The socket could not be made: ${error instanceof Error ? error.message : String(error)}`
                if (options.webSocketFactory === undefined && refusesUrl(error)) {
                    state = 'closed'
                    // In a later turn: at the first attempt `connect` has not returned, and has not made all of its watches.
                    later(() => {
                        if (!stopped) {
                            failPermanently(new FerrobaseError('invalid_url', message))
                        }
                    })
                    return
                }
                // A factory that throws: a failed attempt, with the back-off, so that a timer is armed and
                // `reconnectNow` can end its wait.
                report(new FerrobaseError('offline', message))
                failed()
            }
        }
        const failed = () => {
            // The source could not make a token now (no network): a failed attempt, with the back-off.
            if (!stopped && attempt === tokenAttempt) {
                state = 'closed'
                retryLater()
            }
        }
        let given: string | null | Promise<string | null>
        try {
            given = tokenSource(reason)
        } catch {
            failed()
            return
        }
        if (given === null || typeof given === 'string') {
            take(given)
            return
        }
        given.then(take, failed)
    }

    // The token source has no token: no user is signed in. An `Auth` reports its sign-in, and the connection tries again
    // then; a function source cannot report one, so the connection stops. A sign-in that ended while the source ran is
    // already reported (a refresh that began before it gives null): the connection tries again at once, one time only, so
    // that a source that gives null in `signedIn` at each request cannot make a loop; then it waits for the next change.
    function waitForToken() {
        state = 'closed'
        if (auth === null) {
            stopSignedOut(new FerrobaseError('signed_out', 'The token source gave no token'))
            return
        }
        const signedIn = auth
        if (signedIn.state === 'signedIn' && !triedAgainAtOnce) {
            triedAgainAtOnce = true
            open()
            return
        }
        stopWaiting = signedIn.subscribe(() => {
            if (signedIn.state === 'signedIn' && !stopped) {
                stopWaiting?.()
                stopWaiting = null
                triedAgainAtOnce = false
                open()
            }
        })
    }

    function openSocket(token: string) {
        triedAgainAtOnce = false
        isReady = false
        epoch += 1
        refusal = null
        // Dev mode only: the dev runtime reloads the page when an update opens a second connection (Ferrobase part 5d).
        // In production the global does not exist.
        const devGlobal = globalThis as { __ferrobase_dev_connection__?: () => void }
        devGlobal.__ferrobase_dev_connection__?.()
        const ws = (options.webSocketFactory ?? ((url) => new WebSocket(url)))(options.url)
        ws.binaryType = 'arraybuffer'
        socket = ws
        socketSession = sessionOfToken(token)
        ws.addEventListener('open', () => {
            if (socket === ws) {
                armKeepalive(ws)
                send({
                    t: 'hello',
                    protocol: PROTOCOL_VERSION,
                    token,
                    schemaVersion: builtSchemaVersion(),
                    build: build(),
                    platform: options.platform === undefined ? pagePlatform() : options.platform,
                    ...(lastSession === null ? {} : { resume: lastSession }),
                })
            }
        })
        ws.addEventListener('message', (event) => {
            if (socket !== ws) {
                return
            }
            if (typeof event.data === 'string') {
                armKeepalive(ws)
                handleFrame(event.data)
            } else if (event.data instanceof ArrayBuffer) {
                armKeepalive(ws)
                yjs.sink()?.frame(new Uint8Array(event.data))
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

    // The server's close codes (spec section 13, 1c spec section 9.3): 4001, the protocol is not served, stops the
    // connection for good (an `unsupported_protocol` error frame comes before it, and has stopped it already). 4002 is a
    // refused `hello`, or an open socket whose token became dead with its generation (G114 R2): the connection gets a
    // new token from its token source (`refused`) and tries one time more, and a second 4002 in sequence stops as 4003
    // does. 4003, the session ended,
    // stops and signs out with no reconnect, and keeps the queue (ruling R-d). 4004, the role or the MFA state changed,
    // connects again after 0 to 1 s. 1009 and the frame that caused it: see `failRefusedFrame`. Every other code, 1013
    // and 4000 too, is a reconnect with the back-off. After `close()` or `signOut()` no code counts. A 4002 or 4003 of
    // a session that is no longer current (`AuthLink.isCurrent`) is a normal close.
    // The token of the connection changes its user: an impersonation starts or ends (1c spec section 25). The socket
    // closes and the connection connects again at once with the new token; each subscription takes a snapshot of the
    // new user. A write with no answer ends with `closed`: it may be applied as the user before, and it must not go out
    // again as the new user. A connection with an offline queue stops: the queue is of its own user.
    function switchIdentity() {
        if (stopped || permanentFailure !== null) {
            return
        }
        if (core !== null) {
            stopEnded(
                new FerrobaseError('other_user', 'An impersonation started or ended; the connection of the offline queue of its user stopped'),
                'An impersonation started or ended; the write stays in the queue of its own user'
            )
            return
        }
        for (const [wireId, write] of [...writes]) {
            writes.delete(wireId)
            unanswered.delete(wireId)
            endWait(write)
            if (write.seq !== null) {
                write.resolve()
            } else {
                write.reject(new FerrobaseError('closed', 'The user of the connection changed (an impersonation started or ended); the write was not sent again'))
            }
        }
        // Before the next `ready`, the connection has no user: a Yjs document that opens now must not take the user
        // before, or the `ready` of the new user ends it.
        readyUser = null
        readyAuth = null
        // Before the next `ready`: the app must not read the local documents of the user before in between.
        yjs.sink()?.userChanged()
        const ws = socket
        if (ws !== null) {
            handleClose()
            ws.close(1000, 'the user of the connection changed')
        }
        if (reconnectTimer !== null) {
            clearTimeout(reconnectTimer)
            reconnectTimer = null
        }
        stopWaiting?.()
        stopWaiting = null
        connectionUser = null
        // A refusal of the token before is not "the one before" of a refusal of the new one.
        refusedOnce = false
        open()
    }

    function handleClose(code?: number) {
        stopKeepalive()
        clearOutbox()
        rejectTokenRequests()
        rejectCalls()
        channels.socketClosed()
        yjs.sink()?.socketClosed()
        watches.socketClosed()
        // The app closed the connection: a late close of its socket, whatever the code, says nothing about the session
        // that is current now. Only the bookkeeping of the socket is left.
        if (stopped) {
            code = undefined
        }
        // The same for a session that a sign-in or the end of an impersonation replaced: a normal close, and the next
        // socket takes the token of the current session.
        if ((code === 4002 || code === 4003) && link !== null && !link.isCurrent(socketSession)) {
            code = undefined
            refusal = null
        }
        if (code === 4001) {
            failPermanently(new FerrobaseError('unsupported_protocol', 'The server closed the connection: it does not serve this protocol version'))
            return
        }
        if (code === 4005) {
            goStale()
            return
        }
        if (code === 4002 && refusedOnce) {
            const why = refusal === null ? '' : ` (${refusal.code})`
            stopSignedOut(new FerrobaseError('signed_out', `The server refused the token of the connection two times in sequence${why}`))
            return
        }
        // 4003 of an impersonation session ends the impersonation only: the connection connects again with the own
        // session (1c spec section 21), through the identity change that the end reports.
        if (code === 4003 && core === null && link !== null && link.impersonationEnded(socketSession)) {
            refusal = null
        } else if (code === 4003) {
            stopSignedOut(refusal ?? new FerrobaseError('session_ended', 'The server ended the session of the connection'))
            return
        }
        // The first 4002 is not an error for the app: the token source makes a new token. The second 4002 "in sequence" is
        // the answer to the one reconnect with that token. A close with another code before a `ready` ends the sequence,
        // as a `ready` does: the server gave no answer to the new token (a restart, a dropped network), so a later 4002 is a
        // first one again and gets one more new token.
        const refused = code === 4002
        refusedOnce = refused
        if (refused) {
            refusal = null
        }
        reportRefusal()
        if (code === 1009) {
            failRefusedFrame()
        }
        unanswered.clear()
        socket = null
        socketSession = null
        isReady = false
        subByWireId.clear()
        // Each subscription keeps its rows and its `appliedSeq` for the next socket.
        for (const sub of subs.values()) {
            sub.wireId = null
            sub.answered = false
        }
        // A key part keeps its values, which of them were live, and its `appliedSeq`, for the next `ready`.
        keys.close()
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
        if (refused) {
            open('refused')
            return
        }
        retryLater(code === 4004 ? Math.round(SESSION_CHANGED_JITTER_MS * random()) : undefined)
    }

    // The web build that this page runs: the option, else the meta tag of the HTML answer.
    function build(): string | null {
        return options.build === undefined ? pageBuild() : sendableBuild(options.build)
    }

    // A storage of `sessionStorage` that refused: the app learns of it, as the write or the reload that it served is lost.
    function storageFailed(cause: unknown) {
        report(new FerrobaseError('session_storage', `The page storage refused a write: ${cause instanceof Error ? cause.message : String(cause)}`))
    }

    // Close 4005: the server changed, and this client does not match it. The connection stops with the status `stale`
    // and never reconnects; `onStale` decides what the app does (a page reloads, a native app checks for an update).
    // A write with no queue that was sent and has no answer may have run: its key and operations stay in
    // `sessionStorage`, so that the next page sends it again with the same key (the server then answers from its record
    // and runs it no second time). A queue keeps such an entry in its own storage.
    function goStale() {
        // The error frame `generation_changed` and the close 4005 both come here: the first one acts.
        if (goneStale) {
            return
        }
        goneStale = true
        if (core === null) {
            keepCutWrites()
        }
        failPermanently(new FerrobaseError('generation_changed', 'The server changed: this client does not match it; reload or update the app'))
        state = 'stale'
        const onStale = options.onStale
        if (onStale === undefined) {
            reloadOncePerBuild(build() ?? readySchema, storageFailed)
        } else {
            callHandler(onStale)
        }
    }

    // Each sent write with no answer joins the kept writes of the user that it went out under. The other kept writes of
    // that user stay: they are of another connection, or of a stop before this one.
    function keepCutWrites() {
        const cut = new Map<string, InflightWrite[]>()
        for (const { key, ops, seq } of writes.values()) {
            // An adopted write that did not go out yet has its record too.
            const sent = sentAs.get(key)
            if (ops === null || seq !== null || sent === undefined || sent.tag === null) {
                continue
            }
            cut.set(sent.tag, [...(cut.get(sent.tag) ?? []), { key, ops, sentUnder: sent.time }])
        }
        for (const [tag, added] of cut) {
            const keys = new Set(added.map((write) => write.key))
            const others = loadInflightWrites(options.url, tag).filter((write) => !keys.has(write.key))
            saveInflightWrites(options.url, tag, [...others, ...added], storageFailed)
        }
    }

    // The first `ready` of a connection with no queue, of a session that is no impersonation: the writes that the page
    // before the reload left for this user go out again with their keys. A write of another user stays in the storage, and is never sent.
    // A write whose key the server no longer keeps is not sent (the server would run it a second time, as for a queue
    // entry, `refuseExpired`): it leaves the storage and the app gets `unknown_outcome`. The adopted writes go before the
    // writes that the new page made before this `ready`, so that their order stays.
    function adoptInflight(tag: string | null, time: number, retentionSeconds: number) {
        if (tag === null || adoptedFor !== null || readyAuth?.kind === 'impersonation') {
            return
        }
        adoptedFor = tag
        const stored = loadInflightWrites(options.url, tag)
        const adopted = new Map<string, PendingWrite>()
        const kept: InflightWrite[] = []
        for (const { key, ops, sentUnder } of stored) {
            if (isExpired(sentUnder, time, retentionSeconds)) {
                report(new FerrobaseError('unknown_outcome', 'The server no longer keeps the key of a write of the page before the reload; the write may or may not be stored'))
                continue
            }
            kept.push({ key, ops, sentUnder })
            inflightKeys.add(key)
            sentAs.set(key, { time: sentUnder, tag })
            // No promise of the app waits. A refusal of the server ends the kept write at its site; a stop by the client
            // (a close, another user) also rejects the write, and keeps it for the next page.
            adopted.set(newId('w'), pendingWrite(key, ops, null, () => forgetInflight(key), () => {}))
        }
        if (kept.length !== stored.length) {
            saveInflightWrites(options.url, tag, kept, storageFailed)
        }
        const before = [...writes]
        writes.clear()
        for (const [wireId, write] of [...adopted, ...before]) {
            writes.set(wireId, write)
        }
    }

    // The server answered or refused the write of `key` (or the write is too large for it): it leaves the storage. A
    // stop by the client is no answer and does not come here.
    function forgetInflight(key: string) {
        if (goneStale || adoptedFor === null || !inflightKeys.delete(key)) {
            return
        }
        const stored = loadInflightWrites(options.url, adoptedFor)
        saveInflightWrites(
            options.url,
            adoptedFor,
            stored.filter((write) => write.key !== key),
            storageFailed
        )
    }

    // The next attempt to connect after `delay` ms; by default the next wait of the back-off.
    function retryLater(delay?: number) {
        let wait = delay
        if (wait === undefined) {
            const base = reconnectDelays[Math.min(attempt, reconnectDelays.length - 1)] ?? 0
            wait = Math.round(base * (1 - RECONNECT_JITTER + 2 * RECONNECT_JITTER * random()))
            attempt += 1
        }
        armReconnect(wait, 'connect')
    }

    function armReconnect(wait: number, reason: TokenReason) {
        reconnectDue = now() + wait
        reconnectTimer = setTimeout(() => {
            reconnectTimer = null
            if (!stopped) {
                open(reason)
            }
        }, wait)
    }

    // The attempt that the back-off waits for comes now, no sooner than RECONNECT_NOW_GAP_MS after the start of the last
    // one, so a loop of calls makes no tight loop of sockets. It never comes later than the back-off had it. `attempt`
    // stays. With no timer there is no wait to end: the socket is open or connecting, the connection waits for a
    // sign-in, or it stopped.
    function reconnectNow() {
        if (stopped || reconnectTimer === null) {
            return
        }
        clearTimeout(reconnectTimer)
        reconnectTimer = null
        const time = now()
        const gapEnd = attemptStartedAt + RECONNECT_NOW_GAP_MS
        // A clock that went back ends the gap: else the wait would last as long as the step of the clock.
        if (time < attemptStartedAt || time >= gapEnd) {
            open('now')
        } else {
            armReconnect(Math.max(0, Math.min(gapEnd, reconnectDue) - time), 'now')
        }
    }

    // The session ended (close 4003, or a second 4002 in sequence): no reconnect. Each queued write with no answer
    // rejects with `closed` and stays in the store for the next sign-in of this user (ruling R-d, plan Correction 4);
    // the other writes and the loads end with `error`. An `Auth` goes to `signedOut` and drops its tokens, and calls no
    // `onSignOut` listener.
    function stopSignedOut(error: FerrobaseError) {
        stopEnded(error, 'The session ended; the write stays in the queue for the next sign-in of this user')
        if (link !== null) {
            void link.sessionEnded(socketSession)
        }
    }

    // The connection stops for good and keeps the store: the queued writes reject with `closed` (`message`), the store
    // closes, and the rest fails with `error`.
    function stopEnded(error: FerrobaseError, message: string, queuedCode = 'closed') {
        endQueuedWrites(new FerrobaseError(queuedCode, message))
        failPermanently(error)
        void core
            ?.close()
            .then(() => options.queue?.close?.())
            .catch((cause: unknown) => report(new FerrobaseError('queue_storage', `The offline queue could not close its storage: ${cause instanceof Error ? cause.message : String(cause)}`)))
    }

    // Ends a call that has no answer with `error`, and its timer.
    function endCall(id: string, call: PendingCall, error: FerrobaseError) {
        calls.delete(id)
        clearTimeout(call.timer)
        call.reject(error)
    }

    // The error of a call that the connection ends with no answer: a sent frame may have run the function.
    function lostCall(call: PendingCall, why: string): FerrobaseError {
        return call.sent
            ? new FerrobaseError('unknown_outcome', `${why}; the function may have run`)
            : new FerrobaseError('offline', `${why}; the call was not sent`)
    }

    // Each call with no answer rejects: its socket closed, or the connection ended. It is not sent again.
    function rejectCalls() {
        for (const [id, call] of [...calls]) {
            endCall(id, call, lostCall(call, 'The connection closed before the server answered the call'))
        }
    }

    // Each `requestToken` with no answer rejects: its socket closed.
    function rejectTokenRequests() {
        for (const request of tokenRequests.values()) {
            request.reject(new FerrobaseError('offline', 'The socket closed before the server answered the token frame'))
        }
        tokenRequests.clear()
    }

    function handleFrame(text: string) {
        const message = parseServerMessage(text)
        if (!message) {
            // A `ready` has the user id and the tag of the user, which must not reach a log: none of its text goes.
            const shown = /"t"\s*:\s*"ready"|"userTag"/.test(text) ? 'a `ready`' : text.slice(0, 200)
            report(new FerrobaseError('invalid_message', `The server sent a frame that is not valid: ${shown}`))
            return
        }
        // A `callResult` has a `seq` too, but it is the commit of a call, which the stream tells before the answer.
        if ('seq' in message && message.t !== 'ready' && message.t !== 'callResult') {
            socketSeq = Math.max(socketSeq, message.seq)
        }
        settleRemoveOnlyFrames(message)
        handleMessage(message)
        inserts.notify()
    }

    // The key of `unanswered` that a server frame answers, or null.
    function answeredKey(message: ServerMessage): string | null {
        switch (message.t) {
            case 'snapshot':
            case 'delta':
                return message.sub
            case 'keyed':
                return `${message.sub}#${message.n}`
            case 'writeResult':
                return message.id
            case 'aggSnapshot':
                return message.agg
            case 'error':
                return message.id === undefined ? null : message.n === undefined ? message.id : `${message.id}#${message.n}`
            default:
                return null
        }
    }

    // A `keys` frame that only removes has no answer when the server takes it. The server reads the frames of a socket
    // in order, so an answer to a frame written after it shows that the server read it: it leaves `unanswered`, and a
    // close 1009 cannot blame it. (A refusal of it comes before such an answer, because the server refuses a frame
    // when it reads it.)
    function settleRemoveOnlyFrames(message: ServerMessage) {
        const key = answeredKey(message)
        if (key === null || !unanswered.has(key)) {
            return
        }
        for (const [earlier, entry] of [...unanswered]) {
            if (earlier === key) {
                return
            }
            if ('keyFrame' in entry && entry.keyFrame.n !== null && entry.keyFrame.added.length === 0) {
                unanswered.delete(earlier)
            }
        }
    }

    function handleMessage(message: ServerMessage) {
        switch (message.t) {
            case 'ready':
                // A ready with no user answers only a share `hello` (2d spec section 14.5), which this connection never
                // sends: it has no user to bind its queue and its rows to, so the connection stops.
                if (message.user === null) {
                    stopEnded(
                        new FerrobaseError('invalid_message', 'The server answered the hello of a user as a share connection; the connection stopped'),
                        'The server gave the connection no user'
                    )
                    break
                }
                readyUser = message.user
                readyAuth = message.auth
                readyTag = message.userTag ?? null
                boundUser ??= message.user.id
                refusedOnce = false
                // The queue of one user never goes out under the token of another (plan Correction 4): the connection
                // stops before any queued write, and the store keeps its entries.
                if (core !== null && message.user.id !== scopeUser) {
                    stopEnded(
                        new FerrobaseError('other_user', 'The server gave the connection another user than the user of the offline queue; the connection stopped'),
                        'The token is of another user; the write stays in the queue of its own user'
                    )
                    break
                }
                // One connection has one user: a token function can name another one at a reconnect, and a write that was
                // made for the user before must not go out as this one. `switchIdentity` starts a new user itself.
                if (connectionUser !== null && message.user.id !== connectionUser) {
                    // The connection stops, but the app can still read it: the local documents of the user before go
                    // first, so that nothing of them is recovered after the `ready` of this one.
                    yjs.sink()?.userChanged()
                    stopEnded(
                        new FerrobaseError('other_user', 'The server gave the connection another user than before the reconnect; the connection stopped'),
                        'The token is of another user; the write stays in the queue of its own user'
                    )
                    break
                }
                connectionUser = message.user.id
                // A restarted server can have a lower number; this is the new base.
                settledSeq = message.seq
                maxFrameBytes = message.limits.maxFrameBytes
                readyLimits = message.limits
                serverKeyLimits = { values: message.limits.keyValues, bytes: message.limits.keySetBytes }
                {
                    // `hello` took one token of the server's bucket.
                    const capacity = Math.max(1, Math.floor(message.limits.rateBurst * RATE_MARGIN))
                    bucket = { capacity, tokens: capacity - 1, perMs: (message.limits.ratePerSecond * RATE_MARGIN) / 1000, last: now() }
                }
                lastSession = message.session
                resumed = message.resumed
                readySeq = message.seq
                readyTime = message.time
                callLimitMs = message.limits.callLimitMs
                readySchema = message.schemaVersion
                clearReloadMarker(builtSchemaVersion(), build(), message.schemaVersion, storageFailed)
                socketSeq = message.seq
                reportRefusal()
                isReady = true
                state = 'open'
                attempt = 0
                reportedTooManyConnections = false
                if (loaded) {
                    sendSubscriptions()
                }
                // A reconnect replays no message (2d spec 9.3): each channel handle subscribes again, with a new id.
                channels.socketReady()
                // Each open Yjs document sends its `state_request` again.
                yjs.sink()?.ready()
                watches.socketReady()
                for (const listener of [...readyListeners]) {
                    callHandler(() => listener(resumed))
                }
                // Every write without an answer goes out again, with its key, in the order that the
                // caller made them: a repeat before a write that was made while the socket was down.
                // With a queue, `drain` sends them: only stored entries, after their order check.
                if (core === null) {
                    adoptInflight(readyTag, message.time, message.limits.writeKeyRetentionSeconds)
                    // Only after an adoption, which reports the expired writes of its own user: an impersonation `ready`
                    // adopts nothing, so the removal waits for a `ready` of the user.
                    if (!droppedExpired && adoptedFor !== null) {
                        droppedExpired = true
                        const expired = (sentUnder: number) => isExpired(sentUnder, message.time, message.limits.writeKeyRetentionSeconds)
                        dropExpiredInflightWrites(options.url, expired, storageFailed)
                    }
                    for (const [wireId, write] of writes) {
                        if (write.seq === null) {
                            sendWrite(wireId, write)
                        }
                    }
                } else {
                    const { maxFrameBytes: frameLimit, writeKeyRetentionSeconds } = message.limits
                    readyRetention = writeKeyRetentionSeconds
                    core.limitsFromReady({ maxFrameBytes: frameLimit, writeKeyRetentionSeconds })
                    drain()
                }
                settleCarriedWrites()
                break
            case 'snapshot': {
                if (keys.answerSub(message.sub, { rows: message.rows, full: true, seq: message.seq, expanded: message.expanded })) {
                    break
                }
                const sub = subByWireId.get(message.sub)
                if (sub) {
                    if (!sub.established && sub.query.orderBy !== undefined) {
                        sub.end = message.until ?? 'open'
                    }
                    sub.established = true
                    sub.answered = true
                    sub.busyRetries = 0
                    unanswered.delete(message.sub)
                    // The rows replace the subscription's rows: the number is the snapshot's.
                    const { expanded, ignored } = message
                    sub.appliedSeq = callHandler(() => {
                        if (ignored !== undefined) {
                            sub.handlers.onSnapshot(message.rows, message.until, expanded, message.seq, ignored)
                        } else if (expanded === undefined) {
                            sub.handlers.onSnapshot(message.rows, message.until)
                        } else {
                            sub.handlers.onSnapshot(message.rows, message.until, expanded, message.seq)
                        }
                    })
                        ? message.seq
                        : null
                    snapshotNoLongerAwaited(message.sub)
                }
                break
            }
            case 'delta': {
                if (keys.answerSub(message.sub, { rows: message.rows, deletes: message.deletes, full: false, seq: message.seq, expanded: message.expanded })) {
                    break
                }
                const sub = subByWireId.get(message.sub)
                if (sub) {
                    sub.answered = true
                    sub.busyRetries = 0
                    unanswered.delete(message.sub)
                    const expanded = message.expanded
                    sub.appliedSeq = callHandler(() =>
                        expanded === undefined ? sub.handlers.onDelta(message.rows, message.deletes) : sub.handlers.onDelta(message.rows, message.deletes, expanded, message.seq)
                    )
                        ? message.seq
                        : null
                    snapshotNoLongerAwaited(message.sub)
                }
                break
            }
            case 'keyed':
                keys.keyed(message)
                break
            case 'change': {
                const part = keys.part(message.sub)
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
                    call(() => handlers.onDelete(message.id, message.seq))
                } else {
                    const { row, expanded } = message
                    const handler = message.event === 'insert' ? handlers.onInsert : handlers.onUpdate
                    // A key part always gets the commit number: its live delete rule reads it (filing.ts).
                    call(() => (part === undefined && expanded === undefined ? handler(row) : handler(row, expanded, message.seq)))
                }
                break
            }
            case 'commit':
                settledSeq = Math.max(settledSeq, message.seq)
                // Every change of this commit came before this frame (see `Subscription.appliedSeq`).
                for (const sub of [...subs.values(), ...keys.parts()]) {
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
                    agg.busyRetries = 0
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
                    // First the earlier writes that this one overtook: their refusals go to the store before this entry
                    // leaves it, so that a crash between the two steps never leaves an overtaken entry to be sent again.
                    rejectOvertakenWrites(write)
                    if (write.entry !== null) {
                        // The server has the write: the entry leaves the store at once; the promise waits for the stream.
                        restoredByKey.delete(write.key)
                        clearStalled(write)
                        void core?.settle(write.entry, null)
                    }
                    if (write.resent && message.seq <= settledSeq) {
                        // A stored answer has the original number, which the new `ready` already covers: wait
                        // for the snapshots or deltas of the resumed subscriptions, as a carried write does.
                        // A resend that the server applied fresh has a higher number: it settles by the stream.
                        write.carried = true
                        settleCarriedWrites()
                    } else {
                        settleWrites()
                    }
                } else if (message.error.code === READ_ONLY) {
                    // The server did not run the write: it goes again after a wait or at the next ready (see READ_ONLY).
                    holdBack(write, READ_ONLY)
                } else if (write.entry !== null && answerKind(message.error.code) === 'refusal') {
                    const { field, reason } = message.error
                    refuseQueued(message.id, write, message.error.code, message.error.message, false, { field, reason })
                } else if (message.error.code === 'rate_limited' || write.entry !== null) {
                    // Not an error for the app: the server did not run the write. It goes out again with its key, inside
                    // its wait limit (a queued write: until it gets an answer that it can keep); a socket that closes
                    // meanwhile sends it after its ready. The later writes wait behind it, so that the server gets the
                    // writes in the order of the app.
                    holdBack(write, message.error.code)
                } else if (RESENT_WRITE_CODES.has(message.error.code) && write.busyRetries < BUSY_RETRY_ATTEMPTS) {
                    // A write with no queue: the server did not keep this refusal with the key, so the write goes again
                    // with its key after a wait that doubles each time, in order before the later writes.
                    write.busyRetries += 1
                    holdBack(write, message.error.code)
                } else {
                    writes.delete(message.id)
                    forgetInflight(write.key)
                    const { code, message: text, field, reason } = message.error
                    write.reject(new FerrobaseError(code, text, undefined, { field, reason }))
                }
                // An answer can free a refused earlier write to go out again (no later write on the wire).
                releaseBehind()
                resendRefusedWrites()
                break
            }
            case 'pong':
                // Any frame starts the keepalive time again; a pong has nothing else to say.
                break
            case 'callResult': {
                const call = calls.get(message.id)
                if (call === undefined) {
                    // The call ended before its answer (a wait that ran out): the answer is nothing.
                    break
                }
                calls.delete(message.id)
                clearTimeout(call.timer)
                if (message.ok) {
                    call.resolve(message.value)
                } else {
                    const { code, message: text, field, reason, seq } = message.error
                    call.reject(new FerrobaseError(code, text, undefined, { field, reason, seq }))
                }
                break
            }
            case 'chready':
                channels.chready(message.id)
                break
            case 'chmsg':
                channels.chmsg(message.id, { data: message.data, from: message.from, at: message.at })
                break
            case 'chgap':
                channels.chgap(message.id, message.dropped)
                break
            case 'chclosed':
                channels.chclosed(message.id, new FerrobaseError(message.code, message.message))
                break
            case 'watching':
                watches.watching(message.id, message.refused)
                break
            case 'changed':
                watches.changed(message.id, message.collections)
                break
            case 'token': {
                const request = tokenRequests.get(message.id)
                tokenRequests.delete(message.id)
                request?.resolve({ token: message.token, expiresAt: message.expiresAt })
                break
            }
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
        stopPageWatch?.()
        stopPageWatch = null
        stopUserWatch?.()
        stopUserWatch = null
        stopKeepalive()
        rejectTokenRequests()
        rejectCalls()
        stopWaiting?.()
        stopWaiting = null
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
        for (const [wireId, write] of [...writes]) {
            // A queued write with no answer stays, with its promise pending: its entry stays in the store for a new app
            // version, and `signOut` decides (spec section 9).
            if (write.entry !== null && write.seq === null) {
                continue
            }
            writes.delete(wireId)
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
        keys.fail(error)
        channels.endAll(error)
        yjs.sink()?.stopped(error)
        watches.endAll(error)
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
        // A close 4005 is not a fault of the protocol: the app learns of it through `onStale` and the status `stale`.
        if (error.code !== 'generation_changed') {
            report(error)
        }
        ws?.close()
    }

    function reportRefusal() {
        if (refusal !== null) {
            const error = refusal
            refusal = null
            report(error)
        }
    }

    // Whether an error of a `sub` or an `agg` sends it again, and after how many doublings of the wait: `rate_limited`
    // always, with the plain wait; `server_busy` (the server stopped the read to free its WAL) at most
    // BUSY_RETRY_ATTEMPTS times in a row, each wait twice the one before. Null: the error goes to the app.
    function retriesFor(target: { busyRetries: number }, code: string): number | null {
        if (code === 'rate_limited') {
            target.busyRetries = 0
            return 0
        }
        if (code !== 'server_busy' || target.busyRetries >= BUSY_RETRY_ATTEMPTS) {
            target.busyRetries = 0
            return null
        }
        target.busyRetries += 1
        return target.busyRetries - 1
    }

    function handleError(message: { code: string; message: string; id?: string; n?: number; limit?: ErrorLimit }) {
        const error = new FerrobaseError(message.code, message.message, message.limit)
        if (message.code === 'unsupported_protocol') {
            failPermanently(error)
            return
        }
        // The close 4005 follows this frame; a proxy may rewrite that close, so the frame stops the connection too.
        if (message.code === 'generation_changed') {
            goStale()
            return
        }
        // The server refused a `call` before it ran it (a bad frame, `rate_limited`, `not_ready`): the answer is an `error`
        // frame with the id of the call, not a `callResult`.
        const call = message.id === undefined ? undefined : calls.get(message.id)
        if (call !== undefined && message.id !== undefined) {
            endCall(message.id, call, error)
            return
        }
        const tokenRequest = message.id === undefined ? undefined : tokenRequests.get(message.id)
        if (tokenRequest !== undefined && message.id !== undefined) {
            tokenRequests.delete(message.id)
            tokenRequest.reject(error)
            return
        }
        // A refusal of a `chsub` or a `chpub`, with the id of the channel subscription.
        if (message.id !== undefined && channels.error(message.id, error)) {
            return
        }
        if (message.id !== undefined && watches.error(message.id, error)) {
            return
        }
        const agg = message.id === undefined ? undefined : aggByWireId.get(message.id)
        const aggRetries = agg ? retriesFor(agg, message.code) : null
        if (agg && aggRetries !== null && message.id !== undefined) {
            // As for a `sub`: not an error for the app. The `agg` goes out again, with a new id, after a wait.
            const wireId = message.id
            unanswered.delete(wireId)
            afterRateRetry(() => {
                if (agg.wireId === wireId && aggByWireId.get(wireId) === agg) {
                    aggByWireId.delete(wireId)
                    sendAgg(agg)
                }
            }, aggRetries)
            return
        }
        if (agg) {
            endAggregate(agg, error)
            return
        }
        if (message.id !== undefined && keys.error(message.id, message.n, error)) {
            return
        }
        const sub = message.id === undefined ? undefined : subByWireId.get(message.id)
        const subRetries = sub ? retriesFor(sub, message.code) : null
        if (sub && subRetries !== null && message.id !== undefined) {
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
            }, subRetries)
            return
        }
        if (sub) {
            endSubscription(sub, error)
            return
        }
        const write = message.id === undefined ? undefined : writes.get(message.id)
        if (write && message.id !== undefined && (write.entry !== null || message.code === READ_ONLY)) {
            // An error frame of a queued write, and a `read_only` of any write, is decided by the rule of a failed
            // `writeResult`.
            if (message.code !== READ_ONLY && answerKind(message.code) === 'refusal') {
                refuseQueued(message.id, write, message.code, message.message)
            } else {
                unanswered.delete(message.id)
                holdBack(write, message.code)
            }
            releaseBehind()
            resendRefusedWrites()
            return
        }
        if (write && message.id !== undefined) {
            writes.delete(message.id)
            unanswered.delete(message.id)
            forgetInflight(write.key)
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

    // The queue: bound to the writes of this connection, and loaded before any write of the app goes in.
    if (core !== null) {
        core.bind({
            onWire: (key) => [...unanswered.values()].some((pending) => 'write' in pending && pending.write.key === key),
            withhold: (key) => {
                const write = [...writes.values()].find((each) => each.key === key)
                if (write === undefined) {
                    return () => undefined
                }
                write.withheld = true
                return () => {
                    write.withheld = false
                    resendRefusedWrites()
                    flushOutbox()
                    drain()
                }
            },
            drop: (key, error) => {
                for (const [wireId, write] of writes) {
                    if (write.key === key) {
                        // A discarded write (held back, or waiting for the socket): the writes behind it go now.
                        writes.delete(wireId)
                        clearStalled(write)
                        rejectAfterStored(write, error)
                        resendRefusedWrites()
                        flushOutbox()
                        drain()
                        inserts.notify()
                        return
                    }
                }
            },
            settled: () => beforeLoad.length === 0 && ![...writes.values()].some((write) => write.entry !== null),
        })
        // The entries of an owner that died, given to this connection: they join `writes` by `n` (spec decision 33;
        // also the adopted entries at or above the number of a `clearOlder`, spec correction 22).
        core.onAdopted(placeAdopted)
        core.start().then((entries) => {
            // A close or a sign-out during the load ended the writes already (`endQueuedWrites`): a restored write made now
            // would never settle, and its overlay would stay on the screen (after a sign-out, the rows of the user who left).
            // A write that the app made after the stop fails now with `offline`.
            if (stopped) {
                loaded = true
                for (const pending of beforeLoad.splice(0)) {
                    pending.run()
                }
                return
            }
            const keys: string[] = []
            for (const entry of entries ?? []) {
                const write = refuseMarked(entry) ? null : restoredWrite(entry)
                if (write !== null) {
                    writes.set(newId('w'), write)
                    keys.push(entry.key)
                }
            }
            loaded = true
            announceRestored(keys)
            for (const pending of beforeLoad.splice(0)) {
                pending.run()
            }
            inserts.notify()
            // A `ready` that came during the load sent no subscription: they go now, before the writes.
            if (isReady) {
                sendSubscriptions()
            }
            drain()
        })
    }

    // Before the first attempt, which can stop the connection at once: a stop ends the watch.
    stopPageWatch = onPageBack(entered(reconnectNow))

    if (userRead === null) {
        open()
    } else {
        // The socket opens when the user of the queue is known, so that the check of `ready` has the user to compare.
        void userRead.then((user) => {
            if (stopped) {
                return
            }
            if (user === null) {
                const error = new FerrobaseError('signed_out', 'No user is signed in and no last user is known: the offline queue has no user')
                endQueuedWrites(error)
                failPermanently(error)
                return
            }
            scopeUser = user
            open()
        })
    }

    const made: Connection = {
        ...(core === null ? {} : { queue: core.api }),
        call(name, args) {
            if (!isReady || socket === null) {
                return Promise.reject(new FerrobaseError('offline', 'No socket of the connection is ready'))
            }
            const id = newId('c')
            let text: string
            try {
                text = JSON.stringify({ t: 'call', id, name, args: args ?? null })
            } catch (cause) {
                return Promise.reject(new FerrobaseError('invalid_message', `The arguments of the call are not JSON: ${cause instanceof Error ? cause.message : String(cause)}`))
            }
            if (tooLarge(text)) {
                return Promise.reject(frameTooLarge('call'))
            }
            return new Promise((resolve, reject) => {
                const call: PendingCall = {
                    resolve,
                    reject,
                    sent: false,
                    timer: setTimeout(() => endCall(id, call, lostCall(call, 'The server did not answer the call in time')), callWaitMs({ callLimitMs })),
                }
                calls.set(id, call)
                // The frame takes a token of the server's bucket, as the other frames do. A close before it goes out ends the
                // call (`rejectCalls`), and the frame leaves the queue with the socket.
                sendPaced({
                    prepare: () => {
                        if (calls.get(id) !== call) {
                            return null
                        }
                        call.sent = true
                        return text
                    },
                })
            })
        },
        // Closed for good (by the server's refusal, or by the app): no socket will ever carry it. `onClose` gets the error
        // after the call returns (see `failLater`), as a subscription does.
        channel: entered((name: string, key: string | null, handlers: ChannelHandlers): ChannelHandle => {
            const failure = permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null)
            if (failure !== null) {
                return channels.failed(handlers, failure, later)
            }
            return channels.open(name, key, handlers)
        }),
        get yjs() {
            // `@ferrobase/client/yjs` declares the members of this type and makes them (see `ConnectionYjs`).
            return yjs.api() as ConnectionYjs
        },
        watch: entered((collections: readonly string[], handlers: WatchHandlers): (() => void) => {
            const failure = permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null)
            if (failure !== null) {
                return watches.failed(handlers, failure, later)
            }
            return watches.open(collections, handlers)
        }),
        get user() {
            return readyUser
        },
        get auth() {
            return readyAuth
        },
        requestToken() {
            if (!isReady || socket === null) {
                return Promise.reject(new FerrobaseError('offline', 'No socket of the connection is ready'))
            }
            const id = newId('tok')
            return new Promise((resolve, reject) => {
                tokenRequests.set(id, { resolve, reject })
                // The frame takes a token of the server's bucket, as the other frames do. A close before it goes out
                // rejects the request (`rejectTokenRequests`), and the frame leaves the queue with the socket.
                sendPaced({ prepare: () => (tokenRequests.has(id) ? JSON.stringify({ t: 'token', id }) : null) })
            })
        },
        reportError(error) {
            report(error)
        },
        onReady(listener) {
            readyListeners.add(listener)
            return () => {
                readyListeners.delete(listener)
            }
        },
        onClose(listener) {
            closeListeners.add(listener)
            return () => {
                closeListeners.delete(listener)
            }
        },
        subscribe: entered((collection, query, handlers) => {
            const searchShape = searchError(query)
            if (searchShape !== null) {
                throw new FerrobaseError('invalid_search', searchShape)
            }
            // Closed for good (by the server's refusal, or by the app): no socket will ever carry it. It fails at
            // once (after the call returns, see `failLater`), as a write does, so that a load does not wait for ever.
            const written = writeWhere(query.where)
            const failure = permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null) ?? written.error
            if (failure) {
                return failLater(handlers.onError, failure)
            }
            const key = nextId++
            const sub: Subscription = {
                collection,
                query,
                where: written.where,
                end: query.orderBy !== undefined && query.search === undefined ? (query.end ?? null) : null,
                handlers,
                wireId: null,
                established: false,
                appliedSeq: null,
                answered: false,
                busyRetries: 0,
            }
            subs.set(key, sub)
            // With a queue, a `sub` waits for the load of the store (`sendSubscriptions`).
            if (isReady && loaded) {
                sendSub(sub)
            }
            return entered(() => {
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
            })
        }),

        subscribeKeys: entered((collection, query, handlers) => {
            const failure = permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null)
            if (failure) {
                const end = failLater((error) => handlers.onError(error), failure)
                return { change: () => {}, end }
            }
            const made = keys.subscribe(collection, query, handlers)
            const wrapper = { change: entered(made.change), end: entered(made.end) }
            shareKeyProbe(wrapper, made)
            return wrapper
        }),

        aggregate: entered((collection, query, handlers) => {
            // Closed for good (by the server's refusal, or by the app): no socket will ever carry it. It fails at
            // once (after the call returns, see `failLater`), as a write does, so that a load does not wait for ever.
            const written = writeWhere(query.where)
            const failure = permanentFailure ?? (stopped ? new FerrobaseError('offline', 'The connection is closed') : null) ?? written.error
            if (failure) {
                return failLater(handlers.onError, failure)
            }
            const key = nextId++
            const agg: LiveAggregate = { collection, query, where: written.where, handlers, wireId: null, established: false, answered: false, busyRetries: 0 }
            aggs.set(key, agg)
            if (isReady && loaded) {
                sendAgg(agg)
            }
            return entered(() => {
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
            })
        }),

        write: entered((ops, options) => {
            if (core !== null) {
                return queued(ops, options).answered
            }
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
            const signingOut = signingOutRefusal()
            if (signingOut !== null) {
                return Promise.reject(signingOut)
            }
            return new Promise<void>((resolve, reject) => {
                const wireId = newId('w')
                const write = pendingWrite(newWriteKey(), ops, null, resolve, reject)
                // A write that is too large for the server fails at once: it would close the socket.
                if (tooLarge(JSON.stringify({ t: 'write', id: wireId, key: write.key, ops }))) {
                    write.reject(frameTooLarge('write'))
                    return
                }
                writes.set(wireId, write)
                write.timer = setTimeout(() => {
                    lapse(wireId, write)
                    inserts.notify()
                }, maxWriteWaitMs)
                if (isReady) {
                    sendWrite(wireId, write)
                }
            })
        }),

        status() {
            return state
        },

        // The app can call close() inside a callback of TanStack DB (a store commit): every handler that it calls runs
        // in a later microtask (the rule of `entered`), so that no handler writes to a store inside that write.
        // With a queue, each queued write with no answer rejects with `closed` and stays in the store for the next
        // connection (plan decision 3).
        close: entered(() => {
            endQueuedWrites(new FerrobaseError('closed', 'The connection was closed; the write stays in the queue for the next connection'))
            shutDown()
            // After the store closed, the storage object lets go what it keeps open with no store (the SQL adapter: the
            // index file and its claim of the directory). A failure of either is reported as `queue_storage`, as the
            // other failures of the storage are; the close of the connection goes on.
            void core
                ?.close()
                .then(() => options.queue?.close?.())
                .catch((error: unknown) => report(new FerrobaseError('queue_storage', `The offline queue could not close its storage: ${error instanceof Error ? error.message : String(error)}`)))
        }),

        reconnectNow: entered(reconnectNow),

        signOut() {
            if (signingOut !== null) {
                return signingOut
            }
            const queue = core
            if (queue === null) {
                made.close()
                signingOut = Promise.resolve()
                return signingOut
            }
            if (!signedOut) {
                signedOut = true
                entered(() => {
                    endQueuedWrites(new FerrobaseError('signed_out', 'The user signed out before the server answered; the write was deleted'))
                    shutDown()
                })()
            }
            // The store goes (the entries, the refused writes, the limits); then the storage object lets go what it
            // keeps open with no store. A failure lets the next call try the delete again.
            const deleting = queue.signOut().then(() => options.queue?.close?.())
            signingOut = deleting
            deleting.catch(() => {
                if (signingOut === deleting) {
                    signingOut = null
                }
            })
            return deleting
        },
    }

    // The refusal of a write while `auth` signs out (final review of 1c, item 7). A listener of the app that was added
    // before `connect` runs before the connection's own, so the connection can still be open then: the write would go
    // out under the user who is signing out, or into the queue that the sign-out deletes.
    function signingOutRefusal(): FerrobaseError | null {
        return auth?.state === 'signingOut' ? new FerrobaseError('signed_out', 'A sign-out is running; the write was not stored or sent') : null
    }

    // The end of the connection by the app (`close`, `signOut`).
    function shutDown() {
        stopped = true
        stopKeepalive()
        rejectTokenRequests()
        rejectCalls()
        stopWaiting?.()
        stopWaiting = null
        stopSignOutHook?.()
        stopSignOutHook = null
        stopPageWatch?.()
        stopPageWatch = null
        stopUserWatch?.()
        stopUserWatch = null
        // A subscription or an aggregate that has no answer yet, and every key subscription, can never be answered
        // now: they end with `closed` (the app ended them; `offline` is for a call after the close), so that their
        // loads do not wait for ever. The adapters end such a load with no rows and no error. A subscription or an
        // aggregate that has its snapshot keeps its rows and gets no error.
        const ended = new FerrobaseError('closed', 'The connection was closed before the server answered')
        for (const [id, sub] of [...subs]) {
            if (sub.established) {
                continue
            }
            subs.delete(id)
            if (sub.wireId !== null) {
                subByWireId.delete(sub.wireId)
                sub.wireId = null
            }
            const onError = sub.handlers.onError
            if (onError) {
                callHandler(() => onError(ended))
            }
        }
        for (const [id, agg] of [...aggs]) {
            if (agg.established) {
                continue
            }
            aggs.delete(id)
            if (agg.wireId !== null) {
                aggByWireId.delete(agg.wireId)
                agg.wireId = null
            }
            const onError = agg.handlers.onError
            if (onError) {
                callHandler(() => onError(ended))
            }
        }
        keys.fail(ended)
        channels.endAll(new FerrobaseError('closed', 'The connection was closed'))
        yjs.sink()?.stopped(new FerrobaseError('closed', 'The connection was closed'))
        watches.endAll(new FerrobaseError('closed', 'The connection was closed'))
        for (const listener of [...closeListeners]) {
            callHandler(listener)
        }
        closeListeners.clear()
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
    }
    if (core !== null) {
        queueLinks.set(made, {
            write: entered((ops: WriteOp[], writeOptions?: WriteOptions, place?: TransactionPlace) => {
                const write = queued(ops, writeOptions, place)
                write.answered.catch(() => {})
                return write
            }),
            restored: {
                list: () => [...restoredByKey.values()].sort((a, b) => a.n - b.n),
                subscribe(listener) {
                    restoredListeners.add(listener)
                    return () => {
                        restoredListeners.delete(listener)
                    }
                },
            },
            shown: () => core.shown(),
            track: (transaction, answered) => core.track(transaction, answered),
        })
    }
    sendStates.set(made, () => ({
        queued: outbox.length,
        timers: (outboxTimer === null ? 0 : 1) + retryTimers.size + (reconnectTimer === null ? 0 : 1),
        deferred: deferred.length,
        keyParts: keys.parts().length,
    }))
    if (auth !== null) {
        // `auth.accessToken()` uses the `token` frame of this connection while its socket is open.
        auth.attach(made)
        // A sign-out deletes the queue of the user (ruling R-d) and closes the connection, with a queue or without (review
        // of Task 16): `close()` removes the hook.
        stopSignOutHook = auth.onSignOut(() => made.signOut())
        // A sign-in of another user stops the connection before any frame of the new token: the socket and the queue are
        // of the user before (review of Task 16).
        const signedIn = auth
        const stopSubscription = signedIn.subscribe(() => {
            const now = signedIn.user?.id
            const mine = scopeUser ?? boundUser
            if (!stopped && now !== undefined && mine !== null && now !== mine) {
                stopEnded(
                    new FerrobaseError('other_user', 'Another user signed in; the connection of the user before stopped'),
                    'Another user signed in; the write stays in the queue of its own user'
                )
            }
        })
        // An impersonation starts or ends (1c spec section 25): the connection connects again with the new token.
        const stopIdentity = link?.onIdentityChange(switchIdentity)
        const stopLost = link?.onUserChanged(() => {
            if (!stopped) {
                stopEnded(
                    new FerrobaseError('user_changed', 'A refresh gave the session of another user; the connection of the user before stopped'),
                    'A refresh gave the session of another user; the write stays in the queue of its own user',
                    'user_changed'
                )
            }
        })
        stopUserWatch = () => {
            stopLost?.()
            stopSubscription()
            stopIdentity?.()
        }
    }
    // The one `call` of `made` takes the names of `R`; at run time the names are strings, and the server checks them.
    return made as Connection<R>
}
