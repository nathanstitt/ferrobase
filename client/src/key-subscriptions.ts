// Key subscriptions of the connection (2b spec sections 9, 11.2 and 12): a set of values on one or more server
// subscriptions (`sub` with `keys`), changed by `keys` frames. The connection owns the socket, the send queue and
// the bookkeeping of unanswered frames; it gives them to this module through a KeyContext, and routes to it each
// server frame of a key subscription.
import { type ClientMessage, type ExpandedNode, FerrobaseError, type Row, type ServerMessage } from './protocol.ts'
import { isUlid } from './id.ts'
import type { KeyChange } from './key-ledger.ts'

/** The most values of one `add` of a key subscription: a `keys` frame, and the first `sub`, carry at most this many (2b spec section 14). */
export const KEY_ADD_CHUNK = 500

/** The most values of one key subscription on the server. A key set with more values gets a second key subscription (2b spec section 14). */
export const MAX_KEY_VALUES = 10_000

/** The most bytes of value text of one key subscription on the server. A key set with more gets a second key subscription (2b spec section 14). */
export const MAX_KEY_SET_BYTES = 1_048_576

/**
 * What a key subscription asks the server for (2b spec section 9): the rows of a collection whose `field` is one
 * of the values of the set. `field` is `id`, or an indexed relation field with no field read rule. `expand` asks
 * for the related rows of each path, as for a `SubscriptionQuery` of the connection.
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
 * What a key subscription calls. As for the `SubscriptionHandlers` of the connection, a row handler writes to the store before it
 * returns; one that throws is reported (`handler_failed`) and the subscription then has no sequence number (its
 * next `sub` asks for a snapshot).
 *
 * The caller owns the key ledger (`KeyLedger`) and calls its `flush`; the connection tells it when each frame is
 * written (`onSent`) and when each answer arrives (`onRows`).
 */
export interface KeyHandlers {
    /** An answer for some values: see {@link KeyRows}. The caller calls `ledger.answered(values, n)` here. */
    onRows(frame: KeyRows): void
    /** A row that joined the set's rows. `expanded`: its related rows, when the server computed them, as of `seq`. */
    onInsert(row: Row, expanded: ExpandedNode[] | undefined, seq: number): void
    /** A row of the set's rows that changed (also one whose key value moved to another value of the set). */
    onUpdate(row: Row, expanded: ExpandedNode[] | undefined, seq: number): void
    /** A row that left the set's rows; `seq` is the number of its commit. */
    onDelete(id: string, seq: number): void
    /**
     * A `sub` or `keys` frame that adds `values` was written to the socket with the number `n`. The numbers of one
     * key subscription rise. The caller calls `ledger.sent(values, n)` here.
     *
     * The one handler that runs at once, also inside a call of the caller into the connection (`change`, `subscribe`,
     * `write`, ...): the number must be in the ledger before any answer of the frame can come, and an answer comes only
     * in a later task. It must only record the number: it must not write to a store or call into the connection.
     */
    onSent(values: string[], n: number): void
    /**
     * The server refused values for good (a `keys` frame refused with a code that is not transient, or
     * `frame_too_large` from the client; `too_many_rows` only for a frame or a `sub` of one value, as the connection
     * splits a larger one): `values` are the values of that frame that the subscription still had.
     * They are not on the server. The subscription stays, with its other values. `rate_limited` and `storage` do
     * not come here: the connection sends those values again. A value that is not a ULID is never sent: it comes
     * here at the end of the tick of its `change` (or of the `onReset` that gave it), with a local `invalid_keys`.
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
 * A `keys` frame of a key part (internal to the connection): made at the end of a tick, written when the queue
 * reaches it. It waits for an answer (a `keyed` or an `error` with its `n`) while it is in `KeyPart.frames`. A frame
 * with no `add` has no answer when the server takes it: it leaves `frames` when a later frame of the part is
 * answered. Its `remove` is chosen at the write (see `writeKeysFrame`).
 */
export interface KeyFrame {
    // The values put in the frame. At the write, those whose place is still this frame go out.
    adds: string[]
    since: number | undefined
    // The number that the frame got when it was written; null before.
    n: number | null
    // The values that it added, as it was written (values that a later change took out are not in it).
    added: string[]
    // A frame that sends again one half of the removes of a refused frame: it removes exactly those of these values
    // whose remove state is still this frame, and no other remove. Undefined for every other frame.
    removes?: string[]
    // The values that it removed, as it was written.
    removed: string[]
    // How many times the values of this frame went again after `storage` (see STORAGE_RETRY_ATTEMPTS).
    storageRetries?: number
}

// Where a value of a key part was last put: the part's `sub`, or a `keys` frame. Null after a close, until the
// next `ready` sends the part again.
type KeyPlace = 'sub' | KeyFrame | null

// What the client knows of the remove of a value that the server may hold under the part's current wire id: 'send'
// (it goes in the next frame of the part), 'wait' (refused with `rate_limited`: it goes again after the wait), a
// frame that is not written yet (one half of the removes of a refused frame: see `KeyFrame.removes`), or the `n` of
// the written frame that carried it, until the server's answer to that frame or to a later one shows that it is
// done. A value that the caller adds again while it has a state goes in the `remove` and the `add` of one frame: the
// server applies `remove` first, so the value is new again and gets its `keyed` (else the server, which still holds
// it, would not list it). No value stays on the server with no count: a refused remove goes again (in halves when
// the frame only removed), and a refused remove of one value ends the key subscription.
type RemoveState = 'send' | 'wait' | KeyFrame | number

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

/**
 * One server subscription of a key set (internal to the connection). INVARIANT: a value is in at most one part of
 * its key set, and a part sends its `keys` frames only after its `sub` with the current wire id (the queue is in
 * order, and a frame checks it).
 */
export interface KeyPart {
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
    // How many times the `sub` went again after `storage` since its last answer (see STORAGE_RETRY_ATTEMPTS).
    subStorageRetries: number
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
    // The values of the current tick (or of an `onReset`) that are not ULIDs: never sent, refused at the end of the tick.
    invalid: string[]
    // The parts whose values or removes changed in the current tick, and whether the end of the tick is queued.
    touched: Set<KeyPart>
    flushQueued: boolean
    // An answer of a `sub` came (on any socket): an error that ends the key subscription then is also reported.
    established: boolean
    ended: boolean
    // The server refused a `sub` of this key subscription with `too_many_rows`: from then on each `sub` carries one
    // value, and the other values go in `keys` frames (see `subRefusedForRows`).
    oneValueSubs: boolean
}

// The wire ids of key subscriptions start with this letter. An answer to a frame of a key subscription that the
// client no longer holds (it ended, its `sub` was sent again with a new id, or an older socket carried it) is nothing.
const KEY_ID_PREFIX = 'k'

/**
 * How many times the client sends one `sub` or `keys` frame of a key subscription again after `storage` or
 * `server_busy`. The first wait is RATE_RETRY_MS, and each later wait is twice the one before. After the last attempt
 * the values of the frame are refused (`onKeysError`) until the next `ready`. `rate_limited` has no bound: it heals.
 */
export const STORAGE_RETRY_ATTEMPTS = 5

/**
 * The one table of transient codes of a key subscription (2b spec section 11.2): after an error with one of these
 * codes (on its `sub` or on a `keys` frame), the connection sends the same values again after RATE_RETRY_MS, and no
 * load fails (`storage` and `server_busy` at most STORAGE_RETRY_ATTEMPTS times for one frame). Every other code is
 * final for the values, and the loads, that wait on it (the filing reads this table too). A closed socket is no
 * error: the values go again at the next `ready`. `server_busy`: the server stopped the read to free its WAL (spec
 * section 8.10).
 */
export const TRANSIENT_KEY_CODES: ReadonlySet<string> = new Set(['rate_limited', 'storage', 'server_busy'])

// The transient codes that have the bound STORAGE_RETRY_ATTEMPTS.
const BOUNDED_KEY_CODES: ReadonlySet<string> = new Set(['storage', 'server_busy'])

// The codes of a `keys` error after which the frame's `remove` is applied (2b spec section 9.4): the server
// refused the frame after its check (a stopped read is a failed query, as `storage`). After any other code the
// server changed nothing.
const REMOVE_APPLIED_CODES: ReadonlySet<string> = new Set(['too_many_rows', 'storage', 'server_busy'])

// A `too_many_rows` about the rows of one answer: fewer values in one frame cure it (2b spec section 8).
function cureByHalves(error: FerrobaseError): boolean {
    return error.code === 'too_many_rows' && error.limit === 'answer'
}

// A refusal for a limit that fewer values in a frame do not cure: the values of the frame are refused at once. A
// `too_many_rows` with no limit (a server that does not name it) is taken as such a limit, so that no split runs.
function refusesOnlyValues(error: FerrobaseError): boolean {
    return (error.code === 'too_many_rows' && error.limit !== 'answer') || (error.code === 'invalid_keys' && error.limit === 'connection')
}

// The bytes of a value in UTF-8, as the server counts its set. Every value of a part is a ULID (`isUlid` checked it
// before it went in): its UTF-8 bytes are its characters.
function textBytes(value: string): number {
    return value.length
}

/** A frame of a key subscription in the connection's map of frames that wait for an answer. */
export type KeyUnanswered = { keyPart: KeyPart } | { keyFrame: KeyFrame; part: KeyPart }

/** What the connection gives to its key subscriptions. */
export interface KeyContext {
    /** Puts a paced frame in the send queue; `prepare` gives its text when the queue reaches it, or null when it is void. */
    sendPaced(prepare: () => string | null): void
    /** Sends a frame at once (an `unsub`). */
    send(message: ClientMessage): void
    /** The frames of the current socket that wait for an answer: the first of them is the one that a close 1009 blames. */
    unanswered: { set(key: string, entry: KeyUnanswered): void; delete(key: string): void }
    /** The wire ids whose first answer the carried writes wait for. */
    awaitedSnapshots: { add(wireId: string): void; delete(wireId: string): void }
    /** The answer of `wireId` came, or it will never come: the carried writes settle when no answer is awaited. */
    snapshotNoLongerAwaited(wireId: string): void
    /** Settles the carried writes when no answer is awaited. */
    settleCarriedWrites(): void
    /** Runs a handler of the caller; false when it threw (the failure is reported). */
    /**
     * Calls a handler of the caller; a handler that throws is reported. Inside a call of the caller into the connection
     * the handler runs later (see `callHandler` in connection.ts), unless `now`: only `onSent` runs at once.
     */
    callHandler(call: () => void, now?: boolean): boolean
    /** Reports an error to the app. */
    report(error: FerrobaseError): void
    /** True when the frame is larger than the server takes. */
    tooLarge(text: string): boolean
    /** The error of a frame that is too large to send. */
    frameTooLarge(what: string): FerrobaseError
    /** A new wire id with the prefix; never used before on the connection. */
    newId(prefix: string): string
    /** Runs `then` after RATE_RETRY_MS, unless the socket closes first. */
    afterRateRetry(then: () => void, retries?: number): void
    /** The state of the current socket. */
    readonly socket: {
        /** The socket has its `ready`. */
        readonly isReady: boolean
        /** The `ready` had `resumed: true`. */
        readonly resumed: boolean
        /** The `seq` of the `ready`. */
        readonly readySeq: number
        /** The highest `seq` of a frame of the socket. */
        readonly socketSeq: number
    }
    /** The most values and value bytes of one server subscription. */
    keyLimits: { values: number; bytes: number }
}

/** The answer to the `sub` of a key part: a `snapshot` (full) or a `delta`. */
export interface KeySubAnswer {
    rows: Row[]
    deletes?: string[]
    full: boolean
    seq: number
    expanded?: ExpandedNode[]
}

/** The key subscriptions of one connection, as the connection drives them. */
export interface KeySubscriptions {
    /** A new key subscription (the connection checked that it is not closed for good). */
    subscribe(collection: string, query: KeyQuery, handlers: KeyHandlers): KeySubscription
    /** The key part of a wire id, or undefined. */
    part(wireId: string): KeyPart | undefined
    /** Every key part, for the `appliedSeq` of a commit. */
    parts(): KeyPart[]
    /** A `snapshot` or `delta` for `wireId`: true when it was for a key part. */
    answerSub(wireId: string, answer: KeySubAnswer): boolean
    /** A `keyed` frame. */
    keyed(message: ServerMessage & { t: 'keyed' }): void
    /** An `error` with the id `wireId`: true when it was for a key subscription (also one that the client no longer holds). */
    error(wireId: string, n: number | undefined, error: FerrobaseError): boolean
    /** A close 1009 blames this unanswered frame: true when it was a frame of a key part that is still current. */
    refusedFrame(wireId: string, entry: KeyUnanswered): boolean
    /** The socket closed: each part keeps its values, which of them were live, and its `appliedSeq`, for the next `ready`. */
    close(): void
    /** A `ready`: the key subscriptions with expand (`expanding`) or without it are sent again. */
    ready(expanding: boolean): void
    /** The connection stopped for good: every key subscription ends with `onError`. */
    fail(error: FerrobaseError): void
}

// The key subscription behind each handle that `subscribe` gave (and each wrapper of one, see `shareKeyProbe`).
const keyProbes = new WeakMap<KeySubscription, KeyedSubscription>()

/** For the tests (not exported from the package): whether each value of a key subscription is live now. */
export function keyValuesLive(handle: KeySubscription): Map<string, boolean> | undefined {
    const owner = keyProbes.get(handle)
    if (owner === undefined) {
        return undefined
    }
    return new Map(owner.parts.flatMap((part) => [...part.values].map(([value, entry]): [string, boolean] => [value, entry.live])))
}

/** A wrapper of a handle gives the same probe as the handle. */
export function shareKeyProbe(wrapper: KeySubscription, handle: KeySubscription): void {
    const owner = keyProbes.get(handle)
    if (owner !== undefined) {
        keyProbes.set(wrapper, owner)
    }
}

/** Makes the key subscriptions of a connection. */
export function createKeySubscriptions(context: KeyContext): KeySubscriptions {
    const keyed = new Set<KeyedSubscription>()
    const keyPartByWireId = new Map<string, KeyPart>()

    // A `since` that the connection may send: on a resumed socket any number; else only one that came from a frame
    // of the current socket (2b spec section 12).
    function validSince(since: number | undefined): number | undefined {
        if (since === undefined) {
            return undefined
        }
        const { resumed, readySeq, socketSeq } = context.socket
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
            subStorageRetries: 0,
        }
        owner.parts.push(part)
        return part
    }

    // True when the part can take the value with no risk of passing the server's limits of its set. The server set
    // can still hold each value whose remove is not yet in a written frame ('send', 'wait', or a half not yet
    // written): such a frame can come after the frame that adds this value, so those count. A remove in a written
    // frame does not: the server applies it before every later frame. The value's own remove does not count either:
    // its frame removes it first.
    function fits(part: KeyPart, value: string, bytes: number): boolean {
        let count = part.values.size + 1
        let size = part.bytes + bytes
        for (const [removed, state] of part.removes) {
            if (typeof state !== 'number' && removed !== value) {
                count += 1
                size += textBytes(removed)
            }
        }
        return count <= context.keyLimits.values && size <= context.keyLimits.bytes
    }

    // Puts a value into a part of the set: the part whose server subscription may still hold it (so that one frame
    // removes and adds it), else the first part that has room, else a new part.
    function placeValue(owner: KeyedSubscription, value: string, since: number | undefined, live = false, into?: KeyPart): KeyPart {
        const bytes = textBytes(value)
        const room = (candidate: KeyPart) => fits(candidate, value, bytes)
        const part =
            into ?? owner.parts.find((candidate) => candidate.removes.has(value) && room(candidate)) ?? owner.parts.find(room) ?? newKeyPart(owner)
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
                    context.unanswered.delete(`${wireId}#${frame.n}`)
                }
            }
        }
        part.frames = []
    }

    // Sends the part's `sub` with a new wire id, then `keys` frames for the values that it cannot carry. Every frame
    // of the old wire id is void. On a resumed socket the values that were live go in the `sub` with the part's
    // number as `since`; else the `sub` takes the first group of values with one `since`.
    function startKeyPart(part: KeyPart) {
        // A value of the old `sub` or of a void `keys` frame goes again with the `since` that it went with.
        for (const entry of part.values.values()) {
            if (entry.place === 'sub') {
                entry.since ??= part.subSince
            } else if (entry.place !== null) {
                entry.since ??= entry.place.since
            }
        }
        forgetKeyFrames(part)
        if (part.wireId !== null) {
            keyPartByWireId.delete(part.wireId)
            context.awaitedSnapshots.delete(part.wireId)
            context.unanswered.delete(part.wireId)
        }
        part.removes.clear()
        part.answered = false
        part.waiting = false
        part.subN = null
        part.subAdded = []
        const since = context.socket.resumed && part.appliedSeq !== null ? part.appliedSeq : undefined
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
        part.subValues = firstValues.slice(0, part.owner.oneValueSubs ? 1 : KEY_ADD_CHUNK)
        part.subSince = subSince
        const remaining: [number | undefined, string[]][] = [[subSince, firstValues.slice(part.subValues.length)], ...rest]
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
        const wireId = context.newId(KEY_ID_PREFIX)
        part.wireId = wireId
        keyPartByWireId.set(wireId, part)
        context.awaitedSnapshots.add(wireId)
        context.sendPaced(() => writeKeySub(part, wireId))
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
        if (context.tooLarge(text)) {
            endKeyed(owner, context.frameTooLarge('key subscription'))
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
        context.unanswered.set(wireId, { keyPart: part })
        context.callHandler(() => owner.handlers.onSent(values, n), true)
        return text
    }

    // Makes the `keys` frames that add values: each group of one `since` in chunks of KEY_ADD_CHUNK. The removes
    // are not put in a frame here: each frame takes them when it is written (see `writeKeysFrame`).
    function makeKeysFrames(part: KeyPart, groups: readonly (readonly [number | undefined, string[]])[]) {
        for (const [since, values] of groups) {
            for (let start = 0; start < values.length; start += KEY_ADD_CHUNK) {
                const frame: KeyFrame = { adds: values.slice(start, start + KEY_ADD_CHUNK), since, n: null, added: [], removed: [] }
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
        const queued = part.frames.filter((frame) => frame.n === null && frame.adds.length === 0 && frame.removes === undefined).length
        for (let count = Math.ceil(waiting / KEY_ADD_CHUNK) - queued; count > 0; count -= 1) {
            queueKeysFrame(part, { adds: [], since: undefined, n: null, added: [], removed: [] })
        }
    }

    function queueKeysFrame(part: KeyPart, frame: KeyFrame) {
        part.frames.push(frame)
        const wireId = part.wireId
        context.sendPaced(() => writeKeysFrame(part, frame, wireId))
    }

    // The text of a `keys` frame at its write, or null when the frame is void. It is written only behind the `sub` of
    // the part's current wire id (the order rule of 2b spec section 17, item 7). It adds the values whose place is
    // still this frame, and removes: each of those values that the server may still hold (the server applies
    // `remove` first, so the value is new again and its `keyed` lists it), then the removes that wait, up to
    // KEY_ADD_CHUNK values in all. A half of a refused frame (`KeyFrame.removes`) removes only its own values.
    function writeKeysFrame(part: KeyPart, frame: KeyFrame, wireId: string | null): string | null {
        const owner = part.owner
        const index = part.frames.indexOf(frame)
        if (wireId === null || part.wireId !== wireId || keyPartByWireId.get(wireId) !== part || index < 0 || part.subN === null) {
            return null
        }
        const added = frame.adds.filter((value) => part.values.get(value)?.place === frame)
        const remove = added.filter((value) => part.removes.has(value))
        if (frame.removes !== undefined) {
            remove.push(...frame.removes.filter((value) => part.removes.get(value) === frame))
        } else {
            const removing = new Set(remove)
            for (const [value, state] of part.removes) {
                if (remove.length >= KEY_ADD_CHUNK) {
                    break
                }
                if (state === 'send' && !removing.has(value)) {
                    remove.push(value)
                }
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
        frame.removed = remove
        for (const value of remove) {
            part.removes.set(value, n)
        }
        if (context.tooLarge(text)) {
            part.frames.splice(index, 1)
            keyFrameRefused(part, frame, context.frameTooLarge('keys frame'))
            return null
        }
        for (const value of added) {
            const entry = part.values.get(value)
            if (entry) {
                entry.n = n
            }
        }
        context.unanswered.set(`${wireId}#${n}`, { keyFrame: frame, part })
        if (added.length > 0) {
            context.callHandler(() => owner.handlers.onSent(added, n), true)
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
            context.unanswered.delete(`${wireId}#${read.n}`)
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
        part.subStorageRetries = 0
        part.owner.established = true
        context.unanswered.delete(wireId)
        const n = part.subN ?? 0
        const values = part.subAdded
        const ok = context.callHandler(() => part.owner.handlers.onRows(keyRows(values, answer, n)))
        part.appliedSeq = ok ? answer.seq : null
        if (ok) {
            markLive(part, values, n)
        }
        context.snapshotNoLongerAwaited(wireId)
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
        if (context.callHandler(() => part.owner.handlers.onRows(keyRows(message.values, message, message.n)))) {
            markLive(part, message.values, message.n)
        } else {
            part.appliedSeq = null
        }
    }

    // An `error` with the wire id of a key part. With `n` it answers that `keys` frame, and the subscription stays.
    // With no `n` it is about the `sub`: `rate_limited` and `storage` send the `sub` again after a wait;
    // `too_many_rows` with `limit: "answer"` sends it again with one value; a limit that fewer values in a frame do
    // not cure (`too_many_rows` for the subscription, the connection or with no limit, `invalid_keys` for the
    // connection) refuses the values of the part's server subscription; any other code ends the key subscription.
    function keyPartError(part: KeyPart, wireId: string, n: number | undefined, error: FerrobaseError) {
        if (n === undefined) {
            if (cureByHalves(error)) {
                subRefusedForRows(part, error)
                return
            }
            if (refusesOnlyValues(error)) {
                partRefused(part, error)
                return
            }
            if (!TRANSIENT_KEY_CODES.has(error.code)) {
                // The server has ended this server subscription: it needs no `unsub`; the other parts get one.
                part.subN = null
                endKeyed(part.owner, error)
                return
            }
            const bounded = BOUNDED_KEY_CODES.has(error.code)
            const retries = bounded ? part.subStorageRetries : 0
            if (bounded) {
                if (retries >= STORAGE_RETRY_ATTEMPTS) {
                    part.subStorageRetries = 0
                    partRefused(part, error)
                    return
                }
                part.subStorageRetries += 1
            }
            // The server did not take the `sub`, so it holds no value of this wire id, and it answers each `keys`
            // behind it with an error: they are void.
            forgetKeyFrames(part)
            keyPartByWireId.delete(wireId)
            context.unanswered.delete(wireId)
            part.wireId = null
            part.removes.clear()
            part.waiting = true
            // The old id stays awaited until the `sub` goes again, as for a plain subscription (carried writes wait).
            context.afterRateRetry(() => {
                context.awaitedSnapshots.delete(wireId)
                if (part.waiting && !part.owner.ended && part.owner.parts.includes(part)) {
                    startKeyPart(part)
                } else {
                    context.settleCarriedWrites()
                }
            }, retries)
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
                context.unanswered.delete(`${wireId}#${n}`)
            }
        } else {
            frame = settleKeyFrames(part, wireId, n)
        }
        if (frame !== undefined) {
            keyFrameRefused(part, frame, error)
        }
    }

    // The server refused the part's `sub` with `too_many_rows`: the rows of one answer pass the server's limit (2b spec
    // section 20). That is about the answer, not the key subscription: it stays. The server holds nothing for the
    // wire id, and the frames behind the `sub` are void. From now on each `sub` of the key subscription carries one
    // value, and the other values go in `keys` frames, which go again in halves when they are refused for rows. When
    // the refused `sub` carried one value, only that value is refused (`onKeysError`).
    function subRefusedForRows(part: KeyPart, error: FerrobaseError) {
        const owner = part.owner
        owner.oneValueSubs = true
        part.subN = null
        const carried = part.subAdded.filter((value) => part.values.get(value)?.place === 'sub')
        if (carried.length === 1) {
            for (const value of carried) {
                takeValue(part, value)
            }
            context.callHandler(() => owner.handlers.onKeysError(error, carried))
            if (owner.ended) {
                return
            }
            if (part.values.size === 0) {
                dropKeyPart(part)
                return
            }
        }
        startKeyPart(part)
    }

    // The server refused the part's server subscription for a limit that a split does not cure: its `sub`, or the
    // subscription after its answer (a dependent collection past its row limit). The server holds nothing for the
    // wire id, and the frames behind it are void. Only the values of that server subscription are refused
    // (`onKeysError`): of a refused `sub`, the values that it carried; of an answered one, all its values. The values
    // of the part that the `sub` did not carry go again in a new `sub`. The other parts of the key set stay.
    function partRefused(part: KeyPart, error: FerrobaseError) {
        const owner = part.owner
        part.subN = null
        const refused = part.answered ? [...part.values.keys()] : part.subAdded.filter((value) => part.values.get(value)?.place === 'sub')
        for (const value of refused) {
            takeValue(part, value)
        }
        if (refused.length > 0) {
            context.callHandler(() => owner.handlers.onKeysError(error, refused))
        }
        if (owner.ended) {
            return
        }
        if (part.values.size === 0) {
            dropKeyPart(part)
            return
        }
        startKeyPart(part)
    }

    // The server refused the written `keys` frame `frame` (or the client did, for a frame too large to send). After
    // `too_many_rows` and `storage` its removes are done (2b spec section 9.4); after any other code nothing
    // changed: a removed value goes in a later frame again ('wait' until the retry, for `rate_limited`). A frame that
    // only removed is refused for a cause that the frame itself may hold (all its values are ULIDs, so not one of
    // them): its removes go again in two halves, and a refused remove of one value ends the key subscription, so that
    // no value stays on the server with no count. `rate_limited` and `storage` send its values again after a wait;
    // any other code refuses them for good.
    function keyFrameRefused(part: KeyPart, frame: KeyFrame, error: FerrobaseError) {
        const applied = REMOVE_APPLIED_CODES.has(error.code)
        const retry = TRANSIENT_KEY_CODES.has(error.code)
        const waiting: string[] = []
        const pending: string[] = []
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
                part.removes.set(value, 'send')
                pending.push(value)
            }
        }
        const retries = frame.storageRetries ?? 0
        const bounded = BOUNDED_KEY_CODES.has(error.code)
        if (retry && bounded && retries >= STORAGE_RETRY_ATTEMPTS) {
            // The storage of the server failed for this frame again and again: its values are refused until the next
            // `ready`, so that their loads settle.
            keysFailed(part, frame, error)
            return
        }
        if (retry) {
            const wireId = part.wireId
            context.afterRateRetry(() => retryKeysFrame(part, frame, wireId, waiting, bounded ? retries + 1 : 0), bounded ? retries : 0)
            return
        }
        if (frame.added.length === 0 && !applied) {
            removesRefused(part, frame, pending, error)
            return
        }
        if (cureByHalves(error) && addsInHalves(part, frame)) {
            return
        }
        keysFailed(part, frame, error)
    }

    // A frame refused with `too_many_rows`: the rows of its answer pass the server's limit, not the rows of each
    // value. Its values that the part still has from it go again in two halves, with its `since`; false when it
    // added one value or none (that value is refused for good).
    function addsInHalves(part: KeyPart, frame: KeyFrame): boolean {
        const values = frame.added.filter((value) => part.values.get(value)?.place === frame)
        if (values.length <= 1) {
            return false
        }
        const middle = Math.ceil(values.length / 2)
        for (const half of [values.slice(0, middle), values.slice(middle)]) {
            const again: KeyFrame = { adds: half, since: frame.since, n: null, added: [], removed: [] }
            for (const value of half) {
                const entry = part.values.get(value)
                if (entry) {
                    entry.place = again
                    entry.n = null
                }
            }
            queueKeysFrame(part, again)
        }
        scheduleKeyFlush(part.owner, part)
        return true
    }

    // A frame that only removed was refused, and the server changed nothing: `pending` are its values that the caller
    // did not add again meanwhile. They go again in two halves of the frame's removes; when the frame removed one
    // value, the key subscription ends (`onError`): the client cannot take that value off the server.
    function removesRefused(part: KeyPart, frame: KeyFrame, pending: readonly string[], error: FerrobaseError) {
        if (pending.length === 0) {
            scheduleKeyFlush(part.owner, part)
            return
        }
        if (frame.removed.length <= 1) {
            endKeyed(part.owner, error)
            return
        }
        const middle = Math.ceil(frame.removed.length / 2)
        const pendingSet = new Set(pending)
        for (const half of [frame.removed.slice(0, middle), frame.removed.slice(middle)]) {
            const values = half.filter((value) => pendingSet.has(value))
            if (values.length === 0) {
                continue
            }
            const again: KeyFrame = { adds: [], since: undefined, n: null, added: [], removes: values, removed: [] }
            for (const value of values) {
                part.removes.set(value, again)
            }
            queueKeysFrame(part, again)
        }
    }

    // Sends again the values of a refused frame that the part still has from it, and its removes that still wait.
    function retryKeysFrame(part: KeyPart, frame: KeyFrame, wireId: string | null, waiting: readonly string[], storageRetries: number) {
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
            const again: KeyFrame = { adds, since: frame.since, n: null, added: [], removed: [], storageRetries }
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

    // The values of a frame that the server refused for good leave the part, and the caller learns of them. Its
    // removes that wait go in the next frame.
    function keysFailed(part: KeyPart, frame: KeyFrame, error: FerrobaseError) {
        const owner = part.owner
        scheduleKeyFlush(owner, part)
        if (frame.added.length === 0) {
            return
        }
        const values = frame.added.filter((value) => part.values.get(value)?.place === frame)
        for (const value of values) {
            takeValue(part, value)
        }
        context.callHandler(() => owner.handlers.onKeysError(error, values))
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
            context.unanswered.delete(wireId)
            context.snapshotNoLongerAwaited(wireId)
            if (part.subN !== null) {
                context.send({ t: 'unsub', id: wireId })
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
        context.callHandler(() => owner.handlers.onError(error))
        if (owner.established) {
            context.report(error)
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
        owner.invalid = []
        owner.touched.clear()
        const resumed = context.socket.resumed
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
            context.report(error)
            stopKeyed(owner)
            context.callHandler(() => owner.handlers.onError(error))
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
        const unique: string[] = []
        for (const value of new Set(wanted)) {
            if (isUlid(value)) {
                unique.push(value)
            } else {
                owner.invalid.push(value)
                scheduleKeyFlush(owner)
            }
        }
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
        // A value that some part may still hold on the server goes first, so that it finds room in that part (one
        // frame removes and adds it) before a new value of the tick takes the room.
        const mayHold = (value: string) => owner.parts.some((part) => part.removes.has(value))
        const adds = [...owner.adds].sort(([a], [b]) => Number(mayHold(b)) - Number(mayHold(a)))
        owner.adds.clear()
        const invalid = owner.invalid
        owner.invalid = []
        const touched = owner.touched
        owner.touched = new Set()
        if (owner.ended) {
            return
        }
        if (invalid.length > 0) {
            const refusal = new FerrobaseError('invalid_keys', `A value of the key field "${owner.query.field}" is not a ULID: the client did not send it`)
            context.callHandler(() => owner.handlers.onKeysError(refusal, invalid))
            if (owner.ended) {
                return
            }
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
            if (!context.socket.isReady || part.waiting) {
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

    return {
        subscribe(collection, query, handlers) {
            const owner: KeyedSubscription = {
                collection,
                query,
                handlers,
                parts: [],
                partOf: new Map(),
                nextN: 1,
                adds: new Map(),
                invalid: [],
                touched: new Set(),
                flushQueued: false,
                established: false,
                ended: false,
                oneValueSubs: false,
            }
            keyed.add(owner)
            const handle: KeySubscription = {
                change(change, since) {
                    if (owner.ended) {
                        return
                    }
                    // A remove applies at once; an add waits for the end of the tick. A value that is removed and added
                    // again is never cancelled out: its remove and its add go in one frame.
                    for (const value of change.remove) {
                        const invalidAt = owner.invalid.indexOf(value)
                        if (invalidAt >= 0) {
                            owner.invalid.splice(invalidAt, 1)
                        } else if (!owner.adds.delete(value)) {
                            removeKeyValue(owner, value)
                        }
                    }
                    for (const value of change.add) {
                        if (isUlid(value)) {
                            owner.adds.set(value, since?.(value))
                        } else {
                            owner.invalid.push(value)
                        }
                    }
                    scheduleKeyFlush(owner)
                },
                end() {
                    if (!owner.ended) {
                        stopKeyed(owner)
                    }
                },
            }
            keyProbes.set(handle, owner)
            return handle
        },

        part(wireId) {
            return keyPartByWireId.get(wireId)
        },

        parts() {
            return [...keyed].flatMap((owner) => owner.parts)
        },

        answerSub(wireId, answer) {
            const part = keyPartByWireId.get(wireId)
            if (part === undefined) {
                return false
            }
            answerKeyPart(part, wireId, answer)
            return true
        },

        keyed(message) {
            const part = keyPartByWireId.get(message.sub)
            if (part) {
                applyKeyed(part, message)
            }
        },

        error(wireId, n, error) {
            const part = keyPartByWireId.get(wireId)
            if (part) {
                keyPartError(part, wireId, n, error)
                return true
            }
            // An answer to a frame of a key subscription that the client no longer holds is nothing.
            return wireId.startsWith(KEY_ID_PREFIX)
        },

        refusedFrame(wireId, entry) {
            if ('keyPart' in entry) {
                if (keyPartByWireId.get(wireId) !== entry.keyPart) {
                    return false
                }
                endKeyed(
                    entry.keyPart.owner,
                    new FerrobaseError('frame_too_large', 'The server closed the connection because this key subscription was larger than it takes in one frame')
                )
                return true
            }
            if (!entry.part.frames.includes(entry.keyFrame)) {
                return false
            }
            entry.part.frames.splice(entry.part.frames.indexOf(entry.keyFrame), 1)
            if (entry.keyFrame.added.length === 0) {
                // The socket goes with the frame, and its server sets with it: the removes need not go again.
                context.report(new FerrobaseError('frame_too_large', 'The server closed the connection because a keys frame that only removes was larger than it takes in one frame'))
                return true
            }
            keyFrameRefused(
                entry.part,
                entry.keyFrame,
                new FerrobaseError('frame_too_large', 'The server closed the connection because this keys frame was larger than it takes in one frame')
            )
            return true
        },

        close() {
            keyPartByWireId.clear()
            for (const owner of keyed) {
                for (const part of owner.parts) {
                    part.wireId = null
                    part.answered = false
                    part.frames = []
                    part.removes.clear()
                }
            }
        },

        ready(expanding) {
            for (const owner of [...keyed]) {
                if ((owner.query.expand !== undefined && owner.query.expand.length > 0) === expanding) {
                    resendKeyed(owner)
                }
            }
        },

        fail(error) {
            const failed = [...keyed]
            keyed.clear()
            keyPartByWireId.clear()
            for (const owner of failed) {
                owner.ended = true
                for (const part of owner.parts) {
                    part.wireId = null
                }
                const onError = owner.handlers.onError
                context.callHandler(() => onError(error))
            }
        },
    }
}
