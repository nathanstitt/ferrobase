// Wire types of the sync protocol. The Rust side is crates/ferrobase-sync/src/protocol.rs.

/**
 * The protocol version that this client speaks. The client sends exactly this one and never tries a
 * lower one: a server that does not serve it answers `unsupported_protocol`.
 */
export const PROTOCOL_VERSION = 1

export type Scalar = string | number | boolean | null
/** The value of a `json` field: any value that JSON can carry. */
export type JsonValue = Scalar | JsonValue[] | { [key: string]: JsonValue }
/** A row on the wire. A value is a scalar, or for a `json` field any JSON value. */
export type Row = Record<string, JsonValue>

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

export type WriteOp =
    | { op: 'insert'; collection: string; row: Row }
    | { op: 'update'; collection: string; id: string; set: Row }
    | { op: 'delete'; collection: string; id: string }

export type ClientMessage =
    | {
          t: 'hello'
          protocol: number
          userId: string
          bundleId?: string | null
          schemaVersion?: string | null
          /** The `session` of the last `ready`: the server then says whether it is the same session. */
          resume?: string
      }
    /**
     * `orderBy` (1 to 3 terms) makes the sub ordered: its rows are a window. `limit` (1 to 1000) sets the
     * window's end to the first-term value of the limit-th row; `until` gives that end, after the
     * first snapshot. Both need `orderBy`, and a sub has at most one of them. With neither, an ordered
     * sub is an open window: every matching row. `since` (only after a `ready` with `resumed: true`) is
     * the last sequence number that the client applied for the subscription: the server answers with a
     * `delta` from it, or with a `snapshot`. A sub with `since` sends `until` (or neither), never `limit`.
     */
    | { t: 'sub'; id: string; collection: string; where: Expr | null; orderBy?: OrderTerm[]; limit?: number; until?: UntilValue; since?: number }
    | { t: 'unsub'; id: string }
    /** A keepalive: the server answers with `pong`. Sent when no frame came for a while (spec section 10). */
    | { t: 'ping' }
    /** `key`: the write key (16 to 64 of `[A-Za-z0-9_-]`); a write that is sent again with its key applies once. */
    | { t: 'write'; id: string; key: string; ops: WriteOp[] }

export interface ErrorBody {
    code: string
    message: string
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
}

export type ServerMessage =
    | { t: 'ready'; protocol: number; seq: number; schemaVersion: string; session: string; resumed: boolean; limits: WireLimits }
    /** The answer to `ping`. */
    | { t: 'pong' }
    /** `until`: the end of the window of an ordered sub, when it has one; absent for an open window and for a sub with no order. */
    | { t: 'snapshot'; sub: string; rows: Row[]; seq: number; until?: UntilValue }
    /**
     * The answer to a `sub` with `since`: what changed for the subscription after `since`, up to `seq`.
     * The client upserts `rows` and removes each id of `deletes` that the subscription holds (an id that
     * it does not hold is nothing). Both are in `id` order, and no id is in both.
     */
    | { t: 'delta'; sub: string; since: number; seq: number; rows: Row[]; deletes: string[] }
    | { t: 'change'; sub: string; seq: number; event: 'insert'; row: Row }
    | { t: 'change'; sub: string; seq: number; event: 'update'; row: Row }
    | { t: 'change'; sub: string; seq: number; event: 'delete'; id: string }
    | { t: 'commit'; seq: number }
    | { t: 'writeResult'; id: string; ok: true; seq: number }
    | { t: 'writeResult'; id: string; ok: false; error: ErrorBody }
    | { t: 'error'; code: string; message: string; id?: string; supported?: { min: number; max: number } }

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
 * `unsupported_protocol`: the server does not serve the protocol version of this client. The connection
 * stops and does not reconnect: the app must be reloaded or updated.
 */
export type ServerErrorCode =
    | 'invalid_message'
    | 'not_ready'
    | 'unknown_user'
    | 'unknown_collection'
    | 'invalid_expression'
    | 'invalid_order'
    | 'rule_denied'
    | 'invalid_row'
    | 'hook_rejected'
    | 'hook_timeout'
    | 'not_found'
    | 'conflict'
    | 'storage'
    | 'too_many_rows'
    | 'too_many_subscriptions'
    | 'too_many_connections'
    | 'rate_limited'
    | 'unsupported_protocol'

export class FerrobaseError extends Error {
    /**
     * A `ServerErrorCode`, or a code of the client: `offline`, `unknown_outcome`, `frame_too_large` (a write
     * or a `where` whose frame is larger than the server takes, which `ready.limits.maxFrameBytes` tells),
     * `unsupported_expression`
     * (a `where` that the adapter cannot send), `unsupported_order` (an order that the adapter cannot
     * send: a term that is not one field, a `locale` or `custom` text order, or more than 1000 rows).
     */
    readonly code: string

    constructor(code: string, message: string) {
        super(message)
        this.name = 'FerrobaseError'
        this.code = code
    }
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

function parseErrorBody(value: unknown): ErrorBody | null {
    if (!isObj(value) || typeof value.code !== 'string' || typeof value.message !== 'string') {
        return null
    }
    return { code: value.code, message: value.message }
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
            return typeof json.protocol === 'number' &&
                typeof json.seq === 'number' &&
                typeof json.schemaVersion === 'string' &&
                typeof json.session === 'string' &&
                typeof json.resumed === 'boolean' &&
                limits
                ? {
                      t: 'ready',
                      protocol: json.protocol,
                      seq: json.seq,
                      schemaVersion: json.schemaVersion,
                      session: json.session,
                      resumed: json.resumed,
                      limits,
                  }
                : null
        }
        case 'pong':
            return { t: 'pong' }
        case 'commit':
            return typeof json.seq === 'number' ? { t: 'commit', seq: json.seq } : null
        case 'snapshot':
            return parseSnapshot(json)
        case 'delta':
            return typeof json.sub === 'string' &&
                typeof json.since === 'number' &&
                typeof json.seq === 'number' &&
                isRows(json.rows) &&
                isStrings(json.deletes)
                ? { t: 'delta', sub: json.sub, since: json.since, seq: json.seq, rows: json.rows, deletes: json.deletes }
                : null
        case 'change':
            return parseChange(json)
        case 'writeResult':
            return parseWriteResult(json)
        case 'error':
            if (typeof json.code !== 'string' || typeof json.message !== 'string') {
                return null
            }
            return parseError(json, json.code, json.message)
        default:
            return null
    }
}

function parseLimits(value: unknown): WireLimits | null {
    if (!isObj(value)) {
        return null
    }
    const { maxFrameBytes, maxLimit, maxSnapshotRows, maxSubscriptions, writeKeyRetentionSeconds, ratePerSecond, rateBurst } = value
    return typeof maxFrameBytes === 'number' &&
        typeof maxLimit === 'number' &&
        typeof maxSnapshotRows === 'number' &&
        typeof maxSubscriptions === 'number' &&
        typeof writeKeyRetentionSeconds === 'number' &&
        typeof ratePerSecond === 'number' &&
        typeof rateBurst === 'number'
        ? { maxFrameBytes, maxLimit, maxSnapshotRows, maxSubscriptions, writeKeyRetentionSeconds, ratePerSecond, rateBurst }
        : null
}

function parseSnapshot(json: Obj): ServerMessage | null {
    if (typeof json.sub !== 'string' || typeof json.seq !== 'number' || !isRows(json.rows)) {
        return null
    }
    if (json.until === undefined) {
        return { t: 'snapshot', sub: json.sub, rows: json.rows, seq: json.seq }
    }
    const until = json.until
    if (!isObj(until) || !('value' in until) || !isScalarValue(until.value)) {
        return null
    }
    return { t: 'snapshot', sub: json.sub, rows: json.rows, seq: json.seq, until: { value: until.value } }
}

function parseError(json: Obj, code: string, message: string): ServerMessage | null {
    const error: ServerMessage & { t: 'error' } = { t: 'error', code, message }
    if (typeof json.id === 'string') {
        error.id = json.id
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
        return typeof json.id === 'string'
            ? { t: 'change', sub: json.sub, seq: json.seq, event: 'delete', id: json.id }
            : null
    }
    if (json.event === 'insert' && isRow(json.row)) {
        return { t: 'change', sub: json.sub, seq: json.seq, event: 'insert', row: json.row }
    }
    if (json.event === 'update' && isRow(json.row)) {
        return { t: 'change', sub: json.sub, seq: json.seq, event: 'update', row: json.row }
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
