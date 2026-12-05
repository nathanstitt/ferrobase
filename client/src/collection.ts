// TanStack DB (@tanstack/db 1.0.0-rc.1.6) answers, read before writing this file.
// Sources: the package's own source, node_modules/@tanstack/db/src (file and line below), its
// guide node_modules/@tanstack/db/skills/db-core/custom-adapter/SKILL.md, and
// tests/facts.test.ts, which records what `loadSubset` receives from live queries.
//
// 1. What does `sync` receive, and which calls put rows in the collection?
//    `sync({ collection, begin, write, commit, markReady, reportError, fail, reportHealthy, truncate,
//    invalidateLoadedSubsets, metadata })` (types.ts, `SyncConfig.sync`, lines 446-520). Rows enter
//    only through `begin()`, then `write({ type, key?, value })` for each row, then `commit()`.
//    `begin({ snapshot: true })` (line 459) makes a commit replace every synced row; this adapter
//    does not use it. `commit()` returns `true` or a receipt promise that resolves when the rows are
//    visible (line 471). `markReady()` must be called, or live queries never resolve (line 477).
//    `sync` returns `{ cleanup, loadSubset, unloadSubset }` (`SyncConfigRes`, line 432). An `insert`
//    for a key that the synced data holds with a different value throws `DuplicateKeySyncError`, so
//    the adapter writes an `update` for a key it already holds (custom-adapter SKILL.md, "Inserting a
//    different value for an existing synced key"). `rowUpdateMode: 'full'` (line 551) is kept.
//
// 2. How does the adapter report a subscription that the server ends?
//    0.15's `markError` is gone. After the first `markReady()`, `reportError(error)` (line 486) adds
//    a failure to the collection's `health` (`HealthNode.failureReason`, line 856): the status
//    stays `ready` and the rows stay. `reportHealthy(error)` (line 503) removes the failure of that
//    error value; the `failureReason` clears when none is left. `fail(error)` (line 494) means that
//    the adapter stopped; before the first ready it puts the collection in status `error`. The
//    adapter calls `markReady()` at once in `sync`, so a refusal before it is not possible, and it
//    does not call `fail`: a refused first `sub` rejects only its own `loadSubset` promise.
//
// 3. What does `loadSubset` receive, and when must its promise resolve?
//    One `LoadSubsetOptions` (types.ts, line 338): `where`, `orderBy`, `limit`, `offset`, `cursor`,
//    `refetch`, `signal`, `subscription`. It returns `true` or a `Promise<void>` that resolves after
//    the commits that make the subset visible (`LoadSubsetFn`, line 400). Core calls
//    `unloadSubset(options)` with the same options when the demand ends (line 418). A load with
//    `refetch: true` asks again for a demand that the adapter already serves.
//
// 4. How does a mutation handler report failure so that the optimistic change is reverted?
//    `onInsert` / `onUpdate` / `onDelete` receive `{ transaction, collection }`. A throw (a rejected
//    promise) reverts the optimistic state ("This will cause the transaction to rollback",
//    types.ts, `onInsert` doc, line 1017). The handler must not resolve before the server's change is
//    in the sync stream (custom-adapter SKILL.md, "Managing optimistic state duration"); this is why
//    `connection.write` settles on a `commit` sequence number. The app waits for a transaction with
//    `transaction.when('settled')` (transactions.ts, line 407); 0.15's `isPersisted.promise` is gone.
//
// 5. How is a `where` expression shaped, and which operators does the slice translate?
//    A tree of `IR.BasicExpression`: `PropRef { type: 'ref', path }`, `Value { type: 'val', value }`,
//    `Func { type: 'func', name, args }` (query/ir.ts, lines 205, 241, 250). `path` is `['private']`
//    for `note.private`, with no alias (tests/facts.test.ts). The operators of the builder are
//    `eq gt gte lt lte in like ilike and or not isNull isUndefined upper lower length concat add
//    subtract multiply divide coalesce caseWhen` and the aggregates (query/builder/functions.ts,
//    `operators`, line 635); there is no `ne` (it is `not(eq(..))`). The slice translates `eq gt gte
//    lt lte and or not`, `isNull(field)` and `isUndefined(field)` as `eq(field, null)` (core's cursor
//    uses both, utils/cursor.ts; a hidden field is absent from the client's row and null to the
//    server), and `inArray(field, [...])`, which is `Func { name: 'in', args: [PropRef,
//    Value] }` with the array as the Value's `value` (functions.ts, `inArray`, line 325). `not` of
//    an `eq` with null becomes `ne` (`{ f: { _is_null: false } }` in the frame). Every other
//    function, a comparison operand that is not a field or a literal, a nested path, a field name
//    that is not `[a-z][a-z0-9_]*`, a literal that is not a string, a finite number, a boolean or
//    null, and an `inArray` with more than 100 values or with a list that is not a literal array fail
//    with a FerrobaseError (code `unsupported_expression`) that names it: the JSON form of a filter
//    (spec section 5) has none of them. A comparison of two literals and an ordering with null need no
//    row: they fold by the rules of the server (fold.ts) to `and` of none (true) or `or` of none (false). A dropped part would show wrong rows, because the filter narrows what the server sends.
//
// 6. How does an ordered and limited load become a window? (spec section 6, "The adapter"; the real
//    loads are recorded in tests/facts.test.ts, facts B to E.)
//    `translateLoad` gives the `sub`: the order terms as they are (only bare fields; text in
//    `lexical` order, the collection default that these options set), and the limit. A load with no
//    cursor sends `offset + limit`. A cursor load (`query/live/ordered-source-loader.ts`, `loadPage`)
//    sends `where AND cursor.whereFrom` with the load's own `limit`, never `whereCurrent`: core loads
//    the tie of the cursor value itself. Its `limit` is the rows still needed, plus the pending
//    optimistic rows (`subscription.ts`, `requestLimitedSnapshot`), so it is not an exact page size,
//    and its `offset` counts rows that the cursor already skips. A repair after a delete
//    (`loadOrderedPrefixRepair`) has `refetch: true` and makes a new server subscription; core then
//    unloads the old one. After each page core loads the tie of the page's end value (`loadBoundary`):
//    `eq(field, value)`, joined to the query's `where` with `and`. A live window whose range holds
//    that value already holds the tie, so such a load takes a reference on the window and sends no
//    `sub` (`tieOf`). Core calls `unloadSubset` with the exact options object of the load
//    (`subscription.ts`, `releaseAcquisition`), also after a load that failed.

import { BasicIndex, type CollectionConfig, type IR, type LoadSubsetOptions } from '@tanstack/db'
import type { Connection, ExpandedChange, SubscriptionHandlers, SubscriptionQuery, WindowEnd } from './connection.ts'
import { CoveredLoads } from './cover.ts'
import { Expansion, expandNodes } from './expand.ts'
import { compareAsServer, equalAsServer, foldComparison } from './fold.ts'
import { type ExpandedNode, type Expr, FerrobaseError, type OrderTerm, type Row, type Scalar, type UntilValue, type WriteOp } from './protocol.ts'
import { registryOf } from './registry.ts'
import type { CollectionHandle, CompiledCollection, ExpandPath, InferInsert, InferRow } from './schema.ts'
import { type CollectionWrite, SubsetRows } from './subset-rows.ts'

type Expression = IR.BasicExpression

const COMPARISONS = ['eq', 'gt', 'gte', 'lt', 'lte'] as const
type Comparison = (typeof COMPARISONS)[number]

/** The most values that an `inArray` filter can list: the server's limit for `in`. */
const MAX_IN_VALUES = 100

function unsupported(what: string): FerrobaseError {
    return new FerrobaseError(
        'unsupported_expression',
        `A where filter cannot use ${what}; Ferrobase filters allow field and literal comparisons (eq, gt, gte, lt, lte) and inArray with up to ${MAX_IN_VALUES} literals, combined with and, or, not`
    )
}

function isComparison(name: string): name is Comparison {
    return (COMPARISONS as readonly string[]).includes(name)
}

// A literal that JSON carries as it is: NaN and the infinities have no JSON form.
function isScalar(value: unknown): value is Scalar {
    return value === null || typeof value === 'string' || typeof value === 'boolean' || (typeof value === 'number' && Number.isFinite(value))
}

/** The names that a field can have (the server's rule): the JSON form of a filter has no other. */
const FIELD_NAME = /^[a-z][a-z0-9_]*$/

const ORDERINGS: readonly string[] = ['gt', 'gte', 'lt', 'lte']

/** `eq(a, b)` with a null literal on one side as `ne(a, b)`: `not(isNull(f))` is "f is not null", `{ f: { _is_null: false } }`. */
function notOf(inner: Expr): Expr {
    if ('eq' in inner && inner.eq.some((side) => 'value' in side && side.value === null)) {
        return { ne: inner.eq }
    }
    return { not: inner }
}

function translateOperand(node: Expression, operator: string): Expr {
    if (node.type === 'ref') {
        if (node.path.length !== 1 || node.path[0] === undefined) {
            throw unsupported(`the nested path "${node.path.join('.')}"`)
        }
        if (!FIELD_NAME.test(node.path[0])) {
            throw unsupported(`the field "${node.path[0]}", which is not a name of a field`)
        }
        return { field: node.path[0] }
    }
    if (node.type === 'val') {
        if (!isScalar(node.value)) {
            throw unsupported(`the literal of type ${node.value === undefined ? 'undefined' : typeof node.value} in ${operator}`)
        }
        return { value: node.value }
    }
    throw unsupported(`the function "${node.name}" as an operand of ${operator}`)
}

/** `inArray(field, [...])`: a field and a literal array of at most `MAX_IN_VALUES` scalars. */
function translateIn(args: Expression[]): Expr {
    const [first, second] = args
    if (args.length !== 2 || !first || !second) {
        throw unsupported(`inArray with ${args.length} arguments`)
    }
    if (first.type !== 'ref') {
        throw unsupported('inArray whose first argument is not a field')
    }
    const list: unknown = second.type === 'val' ? second.value : undefined
    if (!Array.isArray(list)) {
        throw unsupported('inArray with a list that is not a literal array')
    }
    const values: readonly unknown[] = list
    if (values.length > MAX_IN_VALUES) {
        throw unsupported(
            `inArray with ${values.length} values (at most ${MAX_IN_VALUES}); a join or an include over more keys works when an expansion covers it: add the relation to fetchRelations or alwaysFetchRelations of the parent collection`
        )
    }
    const literals = values.map((value): Expr => {
        if (!isScalar(value)) {
            throw unsupported(`the literal of type ${value === undefined ? 'undefined' : typeof value} in inArray`)
        }
        return { value }
    })
    return { in: [translateOperand(first, 'inArray'), literals] }
}

function translateNode(node: Expression): Expr {
    if (node.type !== 'func') {
        throw unsupported(`a bare ${node.type === 'ref' ? 'field' : 'literal'} as a condition`)
    }
    const [first, second] = node.args
    if (isComparison(node.name)) {
        if (node.args.length !== 2 || !first || !second) {
            throw unsupported(`${node.name} with ${node.args.length} arguments`)
        }
        const a = translateOperand(first, node.name)
        const b = translateOperand(second, node.name)
        // The JSON form has no comparison of two literals and no ordering with null. Neither needs a row, so each folds
        // by the rules of the server: true is an `and` of none, false an `or` of none (an ordering with null is false).
        if ('value' in a && 'value' in b) {
            return foldComparison(node.name, a.value, b.value) ? { and: [] } : { or: [] }
        }
        if (ORDERINGS.includes(node.name) && (('value' in a && a.value === null) || ('value' in b && b.value === null))) {
            return { or: [] }
        }
        return { [node.name]: [a, b] } as Expr
    }
    switch (node.name) {
        case 'and':
            return { and: node.args.map(translateNode) }
        case 'or':
            return { or: node.args.map(translateNode) }
        case 'not':
            if (node.args.length !== 1 || !first) {
                throw unsupported(`not with ${node.args.length} arguments`)
            }
            return notOf(translateNode(first))
        case 'in':
            return translateIn(node.args)
        case 'isNull':
        case 'isUndefined':
            if (node.args.length !== 1 || !first || first.type !== 'ref') {
                throw unsupported(`${node.name} of anything but one field`)
            }
            return { eq: [translateOperand(first, node.name), { value: null }] }
        default:
            throw unsupported(`the operator "${node.name}"`)
    }
}

/** Translates the `where` of a TanStack DB load into a Ferrobase tree; no `where` is null. */
export function translateWhere(where: Expression | undefined): Expr | null {
    return where ? translateNode(where) : null
}

/** The most rows that one window can ask for: the server's `MAX_LIMIT`. */
const MAX_LIMIT = 1000

function unsupportedOrder(what: string): FerrobaseError {
    return new FerrobaseError(
        'unsupported_order',
        `An orderBy cannot use ${what}; Ferrobase orders by fields, text in lexical order, with a limit of at most ${MAX_LIMIT} rows`
    )
}

function describeTerm(expression: Expression): string {
    if (expression.type === 'ref') {
        return `the nested path "${expression.path.join('.')}"`
    }
    return expression.type === 'func' ? `the function "${expression.name}"` : 'a literal'
}

function translateTerm(clause: IR.OrderByClause): OrderTerm {
    const { expression, compareOptions } = clause
    const field = expression.type === 'ref' && expression.path.length === 1 ? expression.path[0] : undefined
    if (field === undefined) {
        throw unsupportedOrder(`${describeTerm(expression)} as an order term`)
    }
    if (compareOptions.stringSort === 'locale' || compareOptions.stringSort === 'custom') {
        throw unsupportedOrder(`the ${compareOptions.stringSort} text order of field "${field}"`)
    }
    return { field, direction: compareOptions.direction, nulls: compareOptions.nulls }
}

/**
 * Translates a TanStack DB load into the query of one server subscription (spec section 6, "The
 * adapter"). The `where`, and with a cursor `where AND cursor.whereFrom`. The order terms, which must
 * be bare fields and not use a `locale` or `custom` text order. The limit: the load's own with a
 * cursor (its `offset` is ignored), `offset + limit` without one, and none without `orderBy`.
 * Throws a FerrobaseError: `unsupported_expression` for a filter, `unsupported_order` for an order or
 * a limit above 1000 that the server cannot serve.
 */
export function translateLoad(options: LoadSubsetOptions): SubscriptionQuery {
    const base = translateWhere(options.where)
    const from = options.cursor ? translateWhere(options.cursor.whereFrom) : null
    const where = from === null ? base : base === null ? from : { and: [base, from] }
    if (!options.orderBy || options.orderBy.length === 0) {
        return { where }
    }
    const orderBy = options.orderBy.map(translateTerm)
    if (options.limit === undefined) {
        return { where, orderBy }
    }
    const limit = options.cursor ? options.limit : (options.offset ?? 0) + options.limit
    if (limit > MAX_LIMIT) {
        throw unsupportedOrder(`a window of ${limit} rows`)
    }
    return { where, orderBy, limit }
}

/** `eq(field, literal)` as its field and value, else null. */
function equality(node: Expression | undefined): { field: string; value: Scalar } | null {
    if (node?.type !== 'func' || node.name !== 'eq' || node.args.length !== 2) {
        return null
    }
    const [left, right] = node.args
    const field = left?.type === 'ref' && left.path.length === 1 ? left.path[0] : undefined
    if (field === undefined || right?.type !== 'val' || !isScalar(right.value)) {
        return null
    }
    return { field, value: right.value }
}

/**
 * The tie that a load asks for (spec section 6, "Tie loads"): a load with no order whose `where` is
 * `eq(f, v)`, or `and(w, eq(f, v))`. Core makes such a load for the rows of a page's end value. Gives
 * the translated `w` (null for none), `f` and `v`; null for any other load, or a `w` that cannot be
 * translated.
 */
export function tieOf(options: LoadSubsetOptions): { where: Expr | null; field: string; value: Scalar } | null {
    const where = options.where
    if ((options.orderBy && options.orderBy.length > 0) || options.cursor || where?.type !== 'func') {
        return null
    }
    const whole = equality(where)
    if (whole) {
        return { where: null, ...whole }
    }
    const [rest, last] = where.args
    const tie = where.name === 'and' && where.args.length === 2 ? equality(last) : null
    if (!tie || !rest) {
        return null
    }
    try {
        return { where: translateWhere(rest), ...tie }
    } catch {
        return null
    }
}

// The value of an operand for a row that holds only some fields: a missing field is null.
function operandValue(node: Expr, row: Readonly<Record<string, Scalar>>): Scalar | undefined {
    if ('field' in node) {
        return row[node.field] ?? null
    }
    if ('value' in node) {
        return node.value
    }
    return undefined
}

// `eq` of two operands for `holds`, by the server's `equal`: null equals null, and a comparison with one null is false.
function equalOperands(left: Expr, right: Expr, row: Readonly<Record<string, Scalar>>): boolean {
    const a = operandValue(left, row)
    const b = operandValue(right, row)
    return a !== undefined && b !== undefined && equalAsServer(a, b)
}

// The order of two operands for `holds`, by the server's `compare`: null when either is null or the kinds differ.
function compareOperands(left: Expr, right: Expr, row: Readonly<Record<string, Scalar>>): number | null {
    const a = operandValue(left, row)
    const b = operandValue(right, row)
    return a === undefined || b === undefined ? null : compareAsServer(a, b)
}

const ORDER_TESTS = {
    lt: (order: number) => order < 0,
    lte: (order: number) => order <= 0,
    gt: (order: number) => order > 0,
    gte: (order: number) => order >= 0,
} as const

/**
 * Evaluates a translated filter for a row of a few fields, as the server does: a comparison with null
 * is false, `eq` with null is "is null", `ne` is not `eq`, and `in` is `eq` with one of its literals. It is
 * for the window ranges and the cursors that the adapter makes, and it takes each node that `translateWhere`
 * makes. It orders and compares with the server's rules (fold.ts): text by the bytes of UTF-8, and a boolean as
 * the number 0 or 1. A node of another kind (`user`, which a filter never has) is false.
 */
export function holds(node: Expr, row: Readonly<Record<string, Scalar>>): boolean {
    if ('and' in node) return node.and.every((part) => holds(part, row))
    if ('or' in node) return node.or.some((part) => holds(part, row))
    if ('not' in node) return !holds(node.not, row)
    if ('eq' in node) return equalOperands(node.eq[0], node.eq[1], row)
    if ('ne' in node) return !equalOperands(node.ne[0], node.ne[1], row)
    if ('in' in node) return node.in[1].some((literal) => equalOperands(node.in[0], literal, row))
    for (const name of ['lt', 'lte', 'gt', 'gte'] as const) {
        if (name in node) {
            const operands = (node as Record<typeof name, [Expr, Expr]>)[name]
            const order = compareOperands(operands[0], operands[1], row)
            return order !== null && ORDER_TESTS[name](order)
        }
    }
    return false
}

/** The rows from the start of a term's order through the end value (spec section 6, `window_range`). */
function windowRange(term: OrderTerm, end: Scalar): Expr {
    const field: Expr = { field: term.field }
    const isNull: Expr = { eq: [field, { value: null }] }
    if (end === null) {
        return term.nulls === 'first' ? isNull : { and: [] }
    }
    const bound: Expr = term.direction === 'asc' ? { lte: [field, { value: end }] } : { gte: [field, { value: end }] }
    return term.nulls === 'first' ? { or: [isNull, bound] } : bound
}

// The parts of a TanStack DB PendingMutation that become a write.
interface MutationLike {
    type: 'insert' | 'update' | 'delete'
    key: string | number
    modified: object
    changes: object
}

// A row that the app reads has keys that are not fields: the server's `_version`, and TanStack DB's
// virtual properties (`$synced`, `$key` and others; a field name never starts with `$`). A write
// never sends them, so that a row read from the collection can be spread into an insert or an update.
// A key whose value is `undefined` is left out too, as `InferInsert` allows (`due: form.due`).
function withoutVersion(value: object): Row {
    return Object.fromEntries(Object.entries(value).filter(([key, field]) => key !== '_version' && !key.startsWith('$') && field !== undefined)) as Row
}

function toWriteOps(collection: string, mutations: readonly MutationLike[]): WriteOp[] {
    const ops: WriteOp[] = []
    for (const mutation of mutations) {
        const id = String(mutation.key)
        switch (mutation.type) {
            case 'insert':
                ops.push({ op: 'insert', collection, row: withoutVersion(mutation.modified) })
                break
            case 'update': {
                const set = withoutVersion(mutation.changes)
                // A change of `_version` alone, or of keys that are all `undefined`, changes nothing on the server.
                if (Object.keys(set).length > 0) {
                    ops.push({ op: 'update', collection, id, set })
                }
                break
            }
            case 'delete':
                ops.push({ op: 'delete', collection, id })
                break
        }
    }
    return ops
}

/** The largest date the server stores, in milliseconds from 1970 (as JavaScript's `Date`); the smallest is its negative. */
const MAX_DATE = 8_640_000_000_000_000

/** The largest int the server stores (`Number.MAX_SAFE_INTEGER`); the smallest is its negative. A larger integer has no exact JavaScript number. */
const MAX_INT = Number.MAX_SAFE_INTEGER

/**
 * The first value of a row or a set that the schema refuses, as an `invalid_row` error that names the
 * field: an unknown field, null for a field that cannot hold null, an enum value outside the list, or
 * an int or a date that is not an integer in its range. The server checks the same and more; this gives a fast,
 * clear error before the write leaves the client.
 */
function schemaProblem(address: string, definition: CompiledCollection, values: Row): FerrobaseError | null {
    const invalid = (field: string, problem: string) => new FerrobaseError('invalid_row', `collection "${address}": field "${field}" ${problem}`)
    for (const [name, value] of Object.entries(values)) {
        if (name === 'id') {
            continue
        }
        const field = definition.fields[name]
        if (field === undefined) {
            return invalid(name, `does not exist (fields: ${['id', ...Object.keys(definition.fields)].join(', ')})`)
        }
        if (value === null) {
            if (field.required || field.default !== undefined) {
                return invalid(name, field.required ? 'cannot be null: it is required' : 'cannot be null: it has a default')
            }
            continue
        }
        if (field.type === 'enum' && (typeof value !== 'string' || !field.values.includes(value))) {
            return invalid(name, `must be one of ${field.values.join(', ')}`)
        }
        if (field.type === 'int' && (typeof value !== 'number' || !Number.isInteger(value) || Math.abs(value) > MAX_INT)) {
            return invalid(name, `must be an integer from ${-MAX_INT} to ${MAX_INT}`)
        }
        if (field.type === 'date' && (typeof value !== 'number' || !Number.isInteger(value) || Math.abs(value) > MAX_DATE)) {
            return invalid(name, `must be a date: an integer of milliseconds from ${-MAX_DATE} to ${MAX_DATE}`)
        }
    }
    return null
}

function checkOps(address: string, definition: CompiledCollection, ops: readonly WriteOp[]): FerrobaseError | null {
    for (const op of ops) {
        const values = op.op === 'insert' ? op.row : op.op === 'update' ? op.set : null
        const problem = values === null ? null : schemaProblem(address, definition, values)
        if (problem) {
            return problem
        }
    }
    return null
}

/**
 * The row of the insert as the server will store it: each field that the insert leaves out (or gives
 * as `undefined`) gets its default, or null when it can hold null. So the optimistic row is the row
 * that the server confirms. Each row gets its own copy of a default, so that a change of a json value
 * in one row changes no other row and not the schema. `_version` is 0 until the server's row replaces it.
 *
 * For an update, TanStack DB gives the stored row (which has a numeric `_version`) with the changes
 * merged in. A field that the update sets to `undefined` then stays `undefined`: the update leaves it
 * out (`toWriteOps` drops it), so it must not become the default or null.
 */
function filledRow(definition: CompiledCollection, value: Record<string, unknown>): Record<string, unknown> {
    const stored = typeof value._version === 'number'
    const row: Record<string, unknown> = stored ? { ...value } : Object.fromEntries(Object.entries(value).filter(([, field]) => field !== undefined))
    for (const [name, field] of Object.entries(definition.fields)) {
        if (!(name in row)) {
            if (field.default !== undefined) {
                // A default is a JSON value. A JSON copy runs on every engine; `structuredClone` is not in all of them.
                row[name] = JSON.parse(JSON.stringify(field.default))
            } else if (!field.required) {
                row[name] = null
            }
        }
    }
    if (typeof row._version !== 'number') {
        row._version = 0
    }
    return row
}

type Simplify<T> = { [K in keyof T]: T[K] } & {}

/**
 * The row of a collection as the app reads it: the fields of the schema, `id`, and the server's
 * `_version`. A write never sends `_version`: the adapter removes it. An optimistic insert holds 0
 * until the server's row arrives.
 */
export type FerrobaseRow<C extends CollectionHandle> = Simplify<InferRow<C> & { readonly _version: number }>

/**
 * A Standard Schema (https://standardschema.dev) for TanStack DB: it gives the collection its insert
 * type (`InferInsert`, where a field with a default or that can hold null can be left out) apart from
 * its row type, and fills the left-out fields into the optimistic row. It never fails: the adapter
 * checks the values when it writes, so that a refusal is a FerrobaseError that reverts the change.
 */
export interface RowSchema<C extends CollectionHandle> {
    readonly '~standard': {
        readonly version: 1
        readonly vendor: 'ferrobase'
        readonly validate: (value: unknown) => { readonly value: FerrobaseRow<C> }
        readonly types?: { readonly input: InferInsert<C>; readonly output: FerrobaseRow<C> }
    }
}

function rowSchema<C extends CollectionHandle>(definition: CompiledCollection): RowSchema<C> {
    return {
        '~standard': {
            version: 1,
            vendor: 'ferrobase',
            // TanStack DB gives an insert's row, or for an update the stored row with the changes merged in.
            validate: (value) => ({ value: filledRow(definition, value as Record<string, unknown>) as FerrobaseRow<C> }),
        },
    }
}

interface Subset {
    key: string
    // The name of the subset's rows in `SubsetRows`: unique, also when a later subset has the same key.
    owner: string
    // The translated load; for a cursor load, `base` is its `where` without the cursor and `from` the cursor.
    query: SubscriptionQuery
    base: Expr | null
    from: Expr | null
    // The window's end from the first snapshot (ordered subsets only).
    end: WindowEnd | null
    // The demand has ended (the last unload, or a refusal of its first `sub`).
    ended: boolean
    refs: number
    unsubscribe: () => void
    ready: Promise<void>
    // Resolves `ready` with no rows: for a demand that ended before its first snapshot.
    abandon: () => void
    // The first snapshot has come: an error now ends rows that the app holds.
    established: boolean
    // The server ended the subscription after its first snapshot with this error; its rows stay until
    // the demand ends.
    failure: FerrobaseError | null
    // The expansion of a subset with `expand` (its nodes, their mirror and holders); null without expand.
    expansion: Expansion | null
    // A subset with `expand` asked for a fresh snapshot (after a frame that a store refused, or after the
    // cleanup of a target); cleared when a snapshot applies.
    refreshing: boolean
}

export interface FerrobaseCollectionOptions<C extends CollectionHandle> {
    connection: Connection
    /** The package that declares the collection, as its directory under `packages/`. Left out for a core collection, such as `users`. */
    package?: string
    /** A collection of the result of `defineSchema`, for example `schema.notes`. */
    collection: C
    /**
     * Expand paths that every load of the collection sends (2b spec section 7.6), for example `['author']`. The
     * related rows go into their own collections, which `createFerrobaseCollection` must have registered on the
     * same connection; else a load rejects with `unregistered_collection`.
     */
    alwaysFetchRelations?: readonly ExpandPath<C>[]
}

/**
 * What the adapter's sync shares with `createFerrobaseCollection`: the expand paths of the views (by the
 * subscription that a view's `subscribeChanges` returned, and of the view whose `subscribeChanges` runs now),
 * and the holder table and the store of the sync that runs now, so that other collections can file rows here.
 */
export interface AdapterLinks {
    readonly tags: WeakMap<object, readonly string[]>
    subscribing: readonly string[] | undefined
    running: { held: SubsetRows; apply(compute: () => CollectionWrite[]): Promise<void> } | null
    // True while the sync's cleanup runs: the store and the holder table are being dropped.
    cleaning: boolean
    // Another collection of the address replaced this one in the registry (a module hot reload): its cleanup
    // tells the registry nothing, because the nodes file into the new collection.
    retired: boolean
}

/** The sorted list of distinct paths. */
export function normalizePaths(paths: readonly string[]): string[] {
    return [...new Set(paths)].sort()
}

/** The address of a collection on the wire: `<package>/<name>`, or `<name>` for a core collection. */
export function addressOf(options: { package?: string; collection: CollectionHandle }): string {
    return options.package === undefined ? options.collection.name : `${options.package}/${options.collection.name}`
}

/**
 * The options of a TanStack DB collection that syncs one Ferrobase collection:
 * `createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))`.
 * The address on the wire is `<package>/<name>`, or `<name>` for a core collection. The rows are
 * `FerrobaseRow<C>` and an insert takes `InferInsert<C>`.
 */
export function ferrobaseCollection<C extends CollectionHandle>(
    options: FerrobaseCollectionOptions<C>
): CollectionConfig<FerrobaseRow<C>, string, RowSchema<C>> & { schema: RowSchema<C> } {
    return adapterConfig(options, null)
}

/**
 * The options of `ferrobaseCollection`; with `links`, also the parts that `createFerrobaseCollection` shares with the
 * sync, so that the collection can be an expand target and can have views.
 */
export function adapterConfig<C extends CollectionHandle>(
    options: FerrobaseCollectionOptions<C>,
    links: AdapterLinks | null
): CollectionConfig<FerrobaseRow<C>, string, RowSchema<C>> & { schema: RowSchema<C> } {
    const { connection, collection: handle } = options
    const address = addressOf(options)
    const definition = handle.compiled
    const registry = registryOf(connection)
    const alwaysFetch: readonly string[] = options.alwaysFetchRelations ?? []

    // The expand paths of a load: the collection's `alwaysFetchRelations`, and the paths of the view that the
    // load's subscription came from. The first load of an unordered query runs inside the view's
    // `subscribeChanges`, before its subscription is in `tags` (fact X3): it takes the view that subscribes now.
    function expandOf(load: LoadSubsetOptions): string[] {
        const tagged = load.subscription === undefined ? undefined : links?.tags.get(load.subscription)
        return normalizePaths([...alwaysFetch, ...(tagged ?? links?.subscribing ?? [])])
    }
    const jsonFields: ReadonlySet<string> = new Set(Object.keys(definition.fields).filter((name) => definition.fields[name]?.type === 'json'))
    type T = FerrobaseRow<C>

    function persist({ transaction }: { transaction: { mutations: readonly MutationLike[] } }): Promise<void> {
        const ops = toWriteOps(address, transaction.mutations)
        const problem = checkOps(address, definition, ops)
        if (problem) {
            return Promise.reject(problem)
        }
        // An update whose keys were all `undefined` sends nothing.
        if (ops.length === 0) {
            return Promise.resolve()
        }
        return connection.write(ops, { jsonFields })
    }

    return {
        schema: rowSchema<C>(definition),
        getKey: (row) => row.id,
        syncMode: 'on-demand',
        // Text orders as JavaScript's `<` does, the order that core can page with a cursor and that is
        // the server's byte order but for open decision 1 (spec section 6, "The adapter"; fact D).
        defaultStringCollation: { stringSort: 'lexical' },
        // An order index, so that core moves a window with a cursor page and prints no warning (fact D).
        autoIndex: 'eager',
        defaultIndexType: BasicIndex,
        onInsert: persist,
        onUpdate: persist,
        onDelete: persist,
        sync: {
            // An `update` frame carries the whole visible row: `full` makes TanStack DB replace the stored row
            // (its default, `partial`, merges), so a field that becomes hidden leaves the row.
            rowUpdateMode: 'full',
            sync: ({ begin, write, commit, markReady, reportError, reportHealthy }) => {
                const subsets = new Map<string, Subset>()
                // The last row that this sync wrote for each id: the stored row of the version rule. It is not
                // `collection.get`, because TanStack DB holds sync writes back while a mutation persists, and
                // shows the optimistic row then: a row older than a held write must not replace it.
                const written = new Map<string, Row>()
                const held = new SubsetRows((id) => written.get(id))

                // Writes to the store in one transaction. When a write throws, the transaction is dropped (a
                // commit with an aborted signal) and the error is thrown again: no transaction stays open.
                function store(writes: CollectionWrite[]): Promise<void> {
                    if (writes.length === 0) {
                        return Promise.resolve()
                    }
                    begin()
                    try {
                        for (const change of writes) {
                            if (change.type === 'delete') {
                                write({ type: 'delete', key: change.id })
                            } else {
                                write({ type: change.type, value: change.row as unknown as T })
                            }
                        }
                    } catch (error) {
                        const abandon = new AbortController()
                        abandon.abort()
                        void Promise.resolve(commit(abandon.signal)).catch(() => undefined)
                        throw error
                    }
                    const committed = commit()
                    for (const change of writes) {
                        if (change.type === 'delete') {
                            written.delete(change.id)
                        } else {
                            written.set(String(change.row.id), change.row)
                        }
                    }
                    return Promise.resolve(committed).then(() => undefined)
                }

                // One change of the holder state and its store writes, together: when the store throws, the
                // holder state goes back, so it never holds a row that the store lacks.
                function apply(compute: () => CollectionWrite[]): Promise<void> {
                    return held.change(compute, store)
                }
                if (links) {
                    links.running = { held, apply }
                    links.cleaning = false
                }

                // Each load that holds a subset, by the exact options object that core gives back to `unloadSubset`.
                const acquisitions = new Map<LoadSubsetOptions, Subset>()
                let nextOwner = 1

                // A live window of this collection that holds the whole tie: the same `where`, the first
                // order term on the tie's field, and the value in its range (after its cursor, at or
                // before its end). Its end is known only from its first snapshot. The newest one wins.
                function coveringWindow(tie: { where: Expr | null; field: string; value: Scalar; expand: string[] }): Subset | undefined {
                    const where = JSON.stringify(tie.where)
                    const row = { [tie.field]: tie.value }
                    for (const subset of [...subsets.values()].reverse()) {
                        const first = subset.query.orderBy?.[0]
                        if (!first || first.field !== tie.field || subset.end === null || subset.failure || JSON.stringify(subset.base) !== where) {
                            continue
                        }
                        // A window covers a tie load only when their expand lists are equal (2b spec section 7.5).
                        if (JSON.stringify(subset.query.expand ?? []) !== JSON.stringify(tie.expand)) {
                            continue
                        }
                        const inRange = subset.end === 'open' || holds(windowRange(first, subset.end.value), row)
                        if (inRange && (subset.from === null || holds(subset.from, row))) {
                            return subset
                        }
                    }
                    return undefined
                }

                // A load that an expansion of the connection answers from the store (2b spec section 7.4): checked
                // before `translateLoad`, so that a covered `inArray` of more than 100 values works. A load with its
                // own expand paths is never covered: the rows it asks for need their own expansion.
                function loadSubset(loadOptions: LoadSubsetOptions): true | Promise<void> {
                    if (covered !== null && expandOf(loadOptions).length === 0 && covered.cover(loadOptions)) {
                        return true
                    }
                    return uncoveredLoad(loadOptions)
                }

                function uncoveredLoad(loadOptions: LoadSubsetOptions): Promise<void> {
                    let query: SubscriptionQuery
                    const expand = expandOf(loadOptions)
                    try {
                        query = translateLoad(loadOptions)
                    } catch (error) {
                        return Promise.reject(error)
                    }
                    if (expand.length > 0) {
                        query = { ...query, expand }
                    }
                    const tie = tieOf(loadOptions)
                    const covering = tie ? coveringWindow({ ...tie, expand }) : undefined
                    if (covering) {
                        covering.refs += 1
                        acquisitions.set(loadOptions, covering)
                        return covering.ready
                    }
                    const owner = String(nextOwner++)
                    // A refetch asks again: a new server subscription that no other load shares (fact E). The key
                    // holds the expand list: two loads with other expands are two subscriptions.
                    const key = loadOptions.refetch ? `${JSON.stringify(query)}#${owner}` : JSON.stringify(query)
                    // A failed subset gets no more updates from the server: a new load does not join it.
                    const existing = subsets.get(key)
                    if (existing && !existing.failure) {
                        existing.refs += 1
                        acquisitions.set(loadOptions, existing)
                        return existing.ready
                    }
                    // A load with expand: every node's collection must be registered. It fails before any `sub`.
                    let nodes: ReturnType<typeof expandNodes> | null = null
                    if (expand.length > 0) {
                        try {
                            nodes = expandNodes(expand, { ...definition, address }, (target) => registry.target(target)?.definition, owner)
                        } catch (error) {
                            return Promise.reject(error)
                        }
                    }
                    let resolveReady: (receipt: Promise<void>) => void = () => {}
                    let rejectReady: (error: FerrobaseError) => void = () => {}
                    const ready = new Promise<void>((resolve, reject) => {
                        resolveReady = resolve
                        rejectReady = reject
                    })
                    const subset: Subset = {
                        key,
                        owner,
                        query,
                        base: translateWhere(loadOptions.where),
                        from: loadOptions.cursor ? translateWhere(loadOptions.cursor.whereFrom) : null,
                        end: null,
                        ended: false,
                        refs: 1,
                        unsubscribe: () => {},
                        ready,
                        abandon: () => resolveReady(Promise.resolve()),
                        established: false,
                        failure: null,
                        expansion: null,
                        refreshing: false,
                    }
                    subsets.set(key, subset)
                    acquisitions.set(loadOptions, subset)
                    if (nodes !== null) {
                        try {
                            subset.expansion = new Expansion(
                                nodes,
                                registry,
                                () => refresh(subset, 'cleanup', null),
                                { address, holder: owner, file: (compute) => apply(() => compute(held)) },
                                () => lend(subset)
                            )
                        } catch (error) {
                            subsets.delete(key)
                            acquisitions.delete(loadOptions)
                            return Promise.reject(error)
                        }
                    }

                    // The root's own frames; for a subset with expand, the mirror follows each one.
                    function onSnapshot(rows: Row[], until?: UntilValue, expanded?: ExpandedNode[]) {
                        let receipt: Promise<void>
                        try {
                            // With expand: the upserts of each collection, the targets first, then the releases (2b spec
                            // section 7.2, fact X5): a row that moves between holders never leaves its store.
                            const receipts = subset.expansion ? subset.expansion.fileSnapshot(rows, expanded, subset.failure === null) : [apply(() => held.applySnapshot(owner, rows))]
                            receipt = Promise.all(receipts).then(() => undefined)
                        } catch (cause) {
                            if (!subset.established) {
                                // The store refused the first rows: the load fails, as a refused `sub` does.
                                const detail = cause instanceof Error ? cause.message : String(cause)
                                rejectReady(
                                    cause instanceof FerrobaseError ? cause : new FerrobaseError('handler_failed', `The collection did not take the rows of the snapshot: ${detail}`)
                                )
                                end(subset)
                            } else {
                                afterFailure(subset, cause)
                            }
                            subset.expansion?.checkCovers()
                            throw cause
                        }
                        if (!subset.established && query.orderBy) {
                            subset.end = until ?? 'open'
                        }
                        subset.established = true
                        subset.refreshing = false
                        resolveReady(receipt)
                        subset.expansion?.checkCovers()
                        // A plain subscription whose rows a live node already covers is given back at its first answer.
                        if (!subset.expansion) {
                            demote()
                        }
                    }

                    // A frame of the root or of a node after the snapshot. For a subset with expand, a frame that a
                    // store refused asks for a fresh snapshot (the holder tables went back with their stores).
                    // After the frame, the covered loads of the nodes' targets check their cover.
                    function guarded(change: () => void) {
                        try {
                            change()
                        } catch (cause) {
                            afterFailure(subset, cause)
                            throw cause
                        } finally {
                            subset.expansion?.checkCovers()
                        }
                    }

                    const handlers: SubscriptionHandlers = {
                        // Also runs after a reconnect: a diff, so the list does not flash.
                        onSnapshot,
                        // After a reconnect from the last number of the subscription: one commit with the
                        // upserts and the deletes of the ids that this subset holds. A served prefix stays
                        // whole (its window keeps its end), so core needs no `invalidateLoadedSubsets()`.
                        // A subscription with expand never resumes, so it never gets a delta.
                        onDelta: (rows, deletes) =>
                            guarded(() => {
                                if (subset.expansion) {
                                    throw new FerrobaseError('invalid_message', 'The server sent a delta for a subscription with expand')
                                }
                                void apply(() => held.applyDelta(owner, rows, deletes))
                            }),
                        // The mirror first: a join of the row's new link value runs inside the store write (fact X5).
                        onInsert: (row) =>
                            guarded(() => {
                                subset.expansion?.rootUpsert(row)
                                void apply(() => held.applyInsert(owner, row))
                            }),
                        onUpdate: (row) =>
                            guarded(() => {
                                subset.expansion?.rootUpsert(row)
                                void apply(() => held.applyUpdate(owner, row))
                            }),
                        onDelete: (id) =>
                            guarded(() => {
                                // With expand, the release waits for the commit's `commit` frame.
                                if (subset.expansion) {
                                    subset.expansion.rootDelete(id)
                                } else {
                                    void apply(() => held.applyDelete(owner, id))
                                }
                            }),
                        onCommit: () => guarded(() => subset.expansion?.flushReleases()),
                        onExpanded: (change: ExpandedChange) =>
                            guarded(() => {
                                void subset.expansion?.applyChange(change)
                            }),
                        onError: (error) => {
                            if (!subset.established) {
                                // A refusal of the first `sub`: the load rejects, and there are no rows.
                                // The rejection comes first, so that `end` cannot resolve the load.
                                rejectReady(error)
                                end(subset)
                                return
                            }
                            // The server ended a subscription whose rows the app shows: nothing updates them
                            // any more. They stay (stale rows that are labelled are better than a false
                            // empty list), also the rows that its nodes filed into other collections, until
                            // the demand ends. The collection's health shows the error as a `failureReason`,
                            // which its live queries share. The status stays `ready`.
                            subset.failure = error
                            subset.refreshing = false
                            subset.expansion?.setLive(false)
                            reportError(error)
                            subset.expansion?.checkCovers()
                        },
                    }
                    subsetHandlers.set(subset, handlers)
                    subset.unsubscribe = connection.subscribe(address, query, handlers)
                    return ready
                }

                // The handlers of each subset, to subscribe again for a fresh snapshot.
                const subsetHandlers = new WeakMap<Subset, SubscriptionHandlers>()

                // A subset with expand asks the server for a fresh snapshot: its subscription ends and a new one
                // starts; the snapshot replaces the root's rows and every node's rows as a diff (no flash).
                // `failure`: a frame that a store refused; `cleanup`: a target collection was cleaned up and its
                // filed rows left with its store.
                function refresh(subset: Subset, reason: 'failure' | 'cleanup', cause: unknown) {
                    const handlers = subsetHandlers.get(subset)
                    if (subset.ended || subset.failure || !subset.expansion || !handlers) {
                        return
                    }
                    if (subset.refreshing) {
                        if (reason === 'cleanup') {
                            return
                        }
                        // A second failure before the fresh snapshot applied: the subscription stops. Its rows stay
                        // (stale) until the demand ends, and the collection's health shows the error. Its loans stop
                        // waiting: each is promoted.
                        const detail = cause instanceof Error ? cause.message : String(cause)
                        subset.unsubscribe()
                        subset.unsubscribe = () => {}
                        subset.refreshing = false
                        subset.failure = new FerrobaseError('handler_failed', `The collections did not take the rows of a subscription with expand again, after a fresh snapshot: ${detail}`)
                        subset.expansion.setLive(false)
                        subset.expansion.checkCovers()
                        reportError(subset.failure)
                        return
                    }
                    // The nodes are not live until the fresh snapshot applies; the loans that they cover wait for it
                    // (the subscription answers again) and are checked when it applies.
                    subset.expansion.setLive(false, true)
                    subset.expansion.checkCovers()
                    subset.refreshing = true
                    subset.unsubscribe()
                    subset.unsubscribe = connection.subscribe(address, subset.query, handlers)
                }

                function afterFailure(subset: Subset, cause: unknown) {
                    if (subset.expansion && subset.established) {
                        refresh(subset, 'failure', cause)
                    }
                }

                // The subset's demand is over: its server subscription ends and its rows leave unless
                // another subset holds them. Runs once for each subset.
                function end(subset: Subset) {
                    if (subset.ended) {
                        return
                    }
                    subset.ended = true
                    if (subsets.get(subset.key) === subset) {
                        subsets.delete(subset.key)
                    }
                    subset.unsubscribe()
                    // A demand that ends before its first snapshot: core has stopped this acquisition and
                    // ignores its result, but its promise must settle, or `isLoadingSubset` stays true.
                    // The connection drops a late snapshot of the ended subscription, so no row is written.
                    if (!subset.established) {
                        subset.abandon()
                    }
                    // The root's rows leave first, then the rows that its nodes filed, so that no parent row
                    // points for a moment to a related row that has left.
                    try {
                        void apply(() => held.release(subset.owner))
                    } finally {
                        subset.expansion?.release()
                    }
                    // The demand for an ended subscription is gone: its failure leaves the collection's
                    // health. When no failure is left, the `failureReason` clears.
                    if (subset.failure) {
                        reportHealthy(subset.failure)
                    }
                }

                // Gives back exactly the reference that the load of these options took. A second call,
                // and the options of a load that failed before it held a subset, do nothing.
                function unloadSubset(unloadOptions: LoadSubsetOptions) {
                    covered?.unload(unloadOptions)
                    const subset = acquisitions.get(unloadOptions)
                    if (!subset) {
                        return
                    }
                    acquisitions.delete(unloadOptions)
                    subset.refs -= 1
                    if (subset.refs <= 0) {
                        end(subset)
                    }
                }

                // Demotion: a load that holds a plain server subscription of its own because no node covered it when it
                // came (for example a join's load after an optimistic write that points to a row that no expansion held
                // yet) becomes a covered loan once a live node covers all its values. The loan takes its reference
                // first; then the load's own reference goes, so the rows never lose their last holder (the node's
                // holder holds them already). A window, a subset with expand, and a subset before its first answer
                // are never demoted.
                function demote() {
                    if (covered === null) {
                        return
                    }
                    for (const [loadOptions, subset] of [...acquisitions]) {
                        if (subset.expansion || subset.query.orderBy || !subset.established || subset.ended) {
                            continue
                        }
                        if (expandOf(loadOptions).length > 0 || !covered.adopt(loadOptions)) {
                            continue
                        }
                        acquisitions.delete(loadOptions)
                        subset.refs -= 1
                        if (subset.refs <= 0) {
                            end(subset)
                        }
                    }
                }

                // A reference on a subset with expand for a covered load of one of its nodes' targets: the subset does
                // not end while the load holds it, as a window does not end while its tie loads hold it.
                function lend(subset: Subset): () => void {
                    subset.refs += 1
                    let returned = false
                    return () => {
                        if (returned) {
                            return
                        }
                        returned = true
                        subset.refs -= 1
                        if (subset.refs <= 0) {
                            end(subset)
                        }
                    }
                }

                // The loads of this collection that expansions cover; only a registered collection can be a target.
                const covered = links
                    ? new CoveredLoads({ address, registry, retired: () => links.retired, promote: uncoveredLoad, reportError, reportHealthy, demote })
                    : null

                markReady()
                return {
                    loadSubset,
                    unloadSubset,
                    cleanup: () => {
                        if (links) {
                            links.cleaning = true
                        }
                        try {
                            // The references of the covered loads go back first: a load is not promoted in a cleanup.
                            covered?.clear()
                            for (const subset of subsets.values()) {
                                subset.ended = true
                                subset.unsubscribe()
                                // The rows that its nodes filed into other collections leave there (a node that files
                                // into this collection finds it cleaning: its rows go with this store).
                                subset.expansion?.release()
                            }
                        } finally {
                            subsets.clear()
                            acquisitions.clear()
                            held.clear()
                            written.clear()
                            if (links) {
                                links.running = null
                                // The nodes of other collections' subscriptions that filed rows here lost them:
                                // each such subscription asks for a fresh snapshot.
                                if (!links.retired) {
                                    registry.cleanedUp(address)
                                }
                                links.cleaning = false
                            }
                        }
                    },
                }
            },
        },
    }
}
