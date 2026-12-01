// Wire types of the sync protocol. The Rust side is crates/ferrobase-sync/src/protocol.rs.

export type Scalar = string | number | boolean | null
export type Row = Record<string, Scalar>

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
    | { and: Expr[] }
    | { or: Expr[] }
    | { not: Expr }

export type WriteOp =
    | { op: 'insert'; collection: string; row: Row }
    | { op: 'update'; collection: string; id: string; set: Row }
    | { op: 'delete'; collection: string; id: string }

export type ClientMessage =
    | { t: 'hello'; userId: string }
    | { t: 'sub'; id: string; collection: string; where: Expr | null }
    | { t: 'unsub'; id: string }
    | { t: 'write'; id: string; ops: WriteOp[] }

export interface ErrorBody {
    code: string
    message: string
}

export type ServerMessage =
    | { t: 'ready'; seq: number }
    | { t: 'snapshot'; sub: string; rows: Row[]; seq: number }
    | { t: 'change'; sub: string; seq: number; event: 'insert'; row: Row }
    | { t: 'change'; sub: string; seq: number; event: 'update'; row: Row }
    | { t: 'change'; sub: string; seq: number; event: 'delete'; id: string }
    | { t: 'commit'; seq: number }
    | { t: 'writeResult'; id: string; ok: true; seq: number }
    | { t: 'writeResult'; id: string; ok: false; error: ErrorBody }
    | { t: 'error'; code: string; message: string; id?: string }

export class FerrobaseError extends Error {
    readonly code: string

    constructor(code: string, message: string) {
        super(message)
        this.name = 'FerrobaseError'
        this.code = code
    }
}

function isScalarValue(value: unknown): boolean {
    return value === null || typeof value === 'string' || typeof value === 'boolean' || (typeof value === 'number' && Number.isFinite(value))
}

/** The first field of a row or a set whose value the server cannot store, or null when every value is a scalar. */
export function invalidField(row: Record<string, unknown>): string | null {
    for (const [field, value] of Object.entries(row)) {
        if (!isScalarValue(value)) {
            return field
        }
    }
    return null
}

/** An `invalid_row` error for the first operation with a value that is not a string, a finite number, a boolean or null. */
export function checkWriteOps(ops: readonly WriteOp[]): FerrobaseError | null {
    for (const op of ops) {
        const values = op.op === 'insert' ? op.row : op.op === 'update' ? op.set : null
        const field = values === null ? null : invalidField(values)
        if (field !== null) {
            return new FerrobaseError(
                'invalid_row',
                `collection "${op.collection}": field "${field}" must be a string, a finite number, a boolean or null`
            )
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
        case 'ready':
            return typeof json.seq === 'number' ? { t: 'ready', seq: json.seq } : null
        case 'commit':
            return typeof json.seq === 'number' ? { t: 'commit', seq: json.seq } : null
        case 'snapshot':
            return typeof json.sub === 'string' && typeof json.seq === 'number' && isRows(json.rows)
                ? { t: 'snapshot', sub: json.sub, rows: json.rows, seq: json.seq }
                : null
        case 'change':
            return parseChange(json)
        case 'writeResult':
            return parseWriteResult(json)
        case 'error':
            if (typeof json.code !== 'string' || typeof json.message !== 'string') {
                return null
            }
            return typeof json.id === 'string'
                ? { t: 'error', code: json.code, message: json.message, id: json.id }
                : { t: 'error', code: json.code, message: json.message }
        default:
            return null
    }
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
