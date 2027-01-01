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
//    lt lte and or not`, `isNull(field)` and `isUndefined(field)` as the node `{ isNull: field }` (core's
//    cursor uses both, utils/cursor.ts). A hidden field is absent from the client's row and null to the
//    server, so `isNull` and `not(isNull)` of a hidden field do not give the same rows in TanStack DB and on
//    the server; `or(isNull(f), isUndefined(f))` does (README, "Known limits"; tests/rules.test.ts). And
//    `inArray(field, [...])`, which is `Func { name: 'in', args: [PropRef,
//    Value] }` with the array as the Value's `value` (functions.ts, `inArray`, line 325). `not` of
//    `isNull` is `{ f: { _is_null: false } }` in the frame. Every other
//    function, a comparison operand that is not a field or a literal, a nested path, a field name
//    that is not `[a-z][a-z0-9_]*`, a literal that is not a string, a finite number, a boolean or
//    null, and an `inArray` with more than 100 values or with a list that is not a literal array fail
//    with a FerrobaseError (code `unsupported_expression`) that names it: the JSON form of a filter
//    (spec section 5) has none of them. A field that the collection's schema does not have, and a json field,
//    fail the same way. Each operand has a kind: a text, enum or relation field and `id` are text; an int, real
//    or date field is a number; a bool field is a boolean; a literal has the kind of its JavaScript type. A
//    comparison of two kinds (a field with a literal, two fields, two literals, a field with an item of its
//    `inArray` list) fails with the code `kind_mismatch`, which names both operands and the operator: TanStack DB
//    converts two kinds by JavaScript's rules, and the server does not, so the live query would show other rows
//    than the server sends (tests/null-fold.test.ts). The logic has three values (true, false, unknown), as in
//    TanStack DB. A comparison with a null literal is unknown for each row, and a comparison of two
//    literals needs no row: each folds (fold.ts, `constantOf`) to `and` of none (true) or `or` of none
//    (false), by the number of `not` above it, so that the filter keeps the same rows (null spec,
//    section 7.1). The nulls of an `inArray` list are dropped, as TanStack DB drops them. A dropped
//    part would show wrong rows, because the filter narrows what the server sends. A literal that is
//    `undefined` at run time (a variable with no value) is the null literal, in a comparison and in a
//    list: TanStack DB reads both as unknown. An `inArray` list that is `undefined` or null is the empty
//    list, as TanStack DB reads a list that is not an array.
//
// 6. How does an ordered and limited load become a window? (spec section 6, "The adapter"; the real
//    loads are recorded in tests/facts.test.ts, facts B to E.)
//    `translateLoad` gives the demand: the order terms as they are (only bare fields; text in
//    `lexical` order, the collection default that these options set), and the limit. A load with no
//    cursor asks for `offset + limit` rows. An ordered load with a limit is served from a chain of windows
//    (`chainLoad`, lane g194): each window is one `sub` of at most 1000 rows after the end of the one before,
//    and a load (a first load, a cursor page, or a repair) takes references on the windows that hold its
//    rows, and adds a window only when they hold too few. A cursor load (`query/live/ordered-source-loader.ts`, `loadPage`)
//    sends `where AND cursor.whereFrom` with the load's own `limit`, never `whereCurrent`: core loads
//    the tie of the cursor value itself. Its `limit` is the rows still needed, plus the pending
//    optimistic rows (`subscription.ts`, `requestLimitedSnapshot`), so it is not an exact page size,
//    and its `offset` counts rows that the cursor already skips. A repair after a delete
//    (`loadOrderedPrefixRepair`) has `refetch: true` and no cursor; the chain serves it from its live
//    windows (a window is a fixed range, so their rows are the rows of now), and core then unloads the
//    old loads. The adapter never truncates and never calls `invalidateLoadedSubsets`, so core needs no
//    new rows for a repair. After each page core loads the tie of the page's end value (`loadBoundary`):
//    `eq(field, value)`, joined to the query's `where` with `and`. A live window whose range holds
//    that value already holds the tie, so such a load takes a reference on the window and sends no
//    `sub` (`tieOf`). Core calls `unloadSubset` with the exact options object of the load
//    (`subscription.ts`, `releaseAcquisition`), also after a load that failed.

import { BasicIndex, type CollectionConfig, type IR, type LoadSubsetOptions } from '@tanstack/db'
import { type Connection, type QueueLink, queueLinkOf, type SubscriptionHandlers, type SubscriptionQuery, type WindowEnd } from './connection.ts'
import { Filer, type KeyLoad, winnerOf } from './filing.ts'
import { constantOf, foldComparison, foldList } from './fold.ts'
import { checkWriteOps, type ExpandedNode, type Expr, FerrobaseError, type OrderTerm, type Row, type Scalar, type WriteOp } from './protocol.ts'
import type { StoredMutation } from './queue-storage.ts'
import { registryOf } from './registry.ts'
import { type MutationCollection, type PlacedMutation, refuseShown, showTracked } from './restore.ts'
import type { CollectionHandle, CompiledCollection, CompiledField, ExpandPath, InferInsert, InferRow } from './schema.ts'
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

const isNullLiteral = (node: Expr): boolean => 'value' in node && node.value === null

/**
 * The kind of a value in a filter. TanStack DB and the server agree on each comparison of two values of one kind. For
 * two kinds they do not: TanStack DB uses JavaScript's rules, which convert (`'1' > 0`), and the server never finds two
 * kinds equal or ordered, but reads a boolean as the number 0 or 1. So the adapter refuses a comparison of two kinds.
 */
type ValueKind = 'text' | 'number' | 'boolean'

/** The kind of each field type; a json field has none (the server refuses it in a filter). `id` is text. */
const FIELD_KINDS: Readonly<Record<CompiledField['type'], ValueKind | null>> = {
    text: 'text',
    enum: 'text',
    relation: 'text',
    file: 'text',
    yjs: 'text',
    int: 'number',
    real: 'number',
    date: 'number',
    bool: 'boolean',
    json: null,
}

function literalKind(value: Scalar): ValueKind | null {
    switch (typeof value) {
        case 'string':
            return 'text'
        case 'number':
            return 'number'
        case 'boolean':
            return 'boolean'
        default:
            return null
    }
}

/** An operand of a comparison: its node, its kind (null for a null literal), and its name in an error. */
interface Operand {
    node: Expr
    kind: ValueKind | null
    label: string
}

function kindMismatch(operator: string, a: Operand, b: Operand): FerrobaseError {
    return new FerrobaseError(
        'kind_mismatch',
        `A where filter compares ${a.label} with ${b.label} in ${operator}; TanStack DB converts values of two kinds and the server does not, so the live query and the server would keep other rows. Compare a field only with a value of its own kind`
    )
}

/** Two operands of one comparison must be of one kind; a null literal goes with each kind. */
function checkKinds(operator: string, a: Operand, b: Operand): void {
    if (a.kind !== null && b.kind !== null && a.kind !== b.kind) {
        throw kindMismatch(operator, a, b)
    }
}

/** A literal operand. A run-time `undefined` is the null literal: TanStack DB reads both as unknown. */
function literalOperand(value: unknown, operator: string): Operand {
    const literal = value === undefined ? null : value
    if (!isScalar(literal)) {
        throw unsupported(`the literal of type ${typeof literal} in ${operator}`)
    }
    const kind = literalKind(literal)
    return { node: { value: literal }, kind, label: kind === null ? 'null' : `a ${kind} literal` }
}

/** A field operand: a field of the collection's schema, whose kind is known. */
function fieldOperand(node: IR.PropRef, definition: CompiledCollection): Operand {
    const [name] = node.path
    if (node.path.length !== 1 || name === undefined) {
        throw unsupported(`the nested path "${node.path.join('.')}"`)
    }
    if (!FIELD_NAME.test(name)) {
        throw unsupported(`the field "${name}", which is not a name of a field`)
    }
    const type = name === 'id' ? 'text' : definition.fields[name]?.type
    if (type === undefined) {
        throw unsupported(`the field "${name}", which the schema of the collection does not have`)
    }
    const kind = FIELD_KINDS[type]
    if (kind === null) {
        throw unsupported(`the ${type} field "${name}"`)
    }
    return { node: { field: name }, kind, label: `the ${kind} field "${name}"` }
}

function translateOperand(node: Expression, operator: string, definition: CompiledCollection): Operand {
    if (node.type === 'ref') {
        return fieldOperand(node, definition)
    }
    if (node.type === 'val') {
        return literalOperand(node.value, operator)
    }
    throw unsupported(`the function "${node.name}" as an operand of ${operator}`)
}

/**
 * `inArray(field, [...])`: a field and a literal array of at most `MAX_IN_VALUES` scalars, each of the field's kind. A
 * null or `undefined` item is dropped, as TanStack DB drops it. A list that is `undefined` or null is the empty list:
 * TanStack DB reads a list that is not an array as false on a value, and as unknown on a null field.
 */
function translateIn(args: Expression[], definition: CompiledCollection): Expr {
    const [first, second] = args
    if (args.length !== 2 || !first || !second) {
        throw unsupported(`inArray with ${args.length} arguments`)
    }
    if (first.type !== 'ref') {
        throw unsupported('inArray whose first argument is not a field')
    }
    const field = fieldOperand(first, definition)
    const list: unknown = second.type !== 'val' ? undefined : second.value === undefined || second.value === null ? [] : second.value
    if (!Array.isArray(list)) {
        throw unsupported('inArray with a list that is not a literal array')
    }
    const values: readonly unknown[] = list
    if (values.length > MAX_IN_VALUES) {
        throw unsupported(`inArray with ${values.length} values (at most ${MAX_IN_VALUES})`)
    }
    const scalars = values.map((value): Scalar => {
        const literal = literalOperand(value, 'inArray')
        checkKinds('inArray', field, literal)
        return (literal.node as { value: Scalar }).value
    })
    const literals = foldList(scalars).map((value): Expr => ({ value }))
    return { in: [field.node, literals] }
}

/** Translates one node; `negated` is true under an odd number of `not` (spec section 7.1). */
function translateNode(node: Expression, definition: CompiledCollection, negated = false): Expr {
    if (node.type !== 'func') {
        throw unsupported(`a bare ${node.type === 'ref' ? 'field' : 'literal'} as a condition`)
    }
    const [first, second] = node.args
    if (isComparison(node.name)) {
        if (node.args.length !== 2 || !first || !second) {
            throw unsupported(`${node.name} with ${node.args.length} arguments`)
        }
        const a = translateOperand(first, node.name, definition)
        const b = translateOperand(second, node.name, definition)
        checkKinds(node.name, a, b)
        // A comparison with a null literal is unknown for each row, and a comparison of two literals (of one kind) needs no
        // row. The JSON form has neither: each becomes the constant that gives the same rows (fold.ts, `constantOf`).
        if (isNullLiteral(a.node) || isNullLiteral(b.node)) {
            return constantOf(null, negated)
        }
        if ('value' in a.node && 'value' in b.node) {
            return constantOf(foldComparison(node.name, a.node.value, b.node.value), negated)
        }
        return { [node.name]: [a.node, b.node] } as Expr
    }
    switch (node.name) {
        case 'and':
            return { and: node.args.map((part) => translateNode(part, definition, negated)) }
        case 'or':
            return { or: node.args.map((part) => translateNode(part, definition, negated)) }
        case 'not':
            if (node.args.length !== 1 || !first) {
                throw unsupported(`not with ${node.args.length} arguments`)
            }
            return { not: translateNode(first, definition, !negated) }
        case 'in':
            return translateIn(node.args, definition)
        case 'isNull':
        case 'isUndefined':
            if (node.args.length !== 1 || !first || first.type !== 'ref') {
                throw unsupported(`${node.name} of anything but one field`)
            }
            return { isNull: fieldOperand(first, definition).node }
        default:
            throw unsupported(`the operator "${node.name}"`)
    }
}

/**
 * Translates the `where` of a TanStack DB load into a Ferrobase tree; no `where` is null. `definition` is the compiled
 * collection: each field must be in it, and a comparison of two kinds fails with `kind_mismatch`.
 */
export function translateWhere(where: Expression | undefined, definition: CompiledCollection): Expr | null {
    return where ? translateNode(where, definition) : null
}

/** The most rows that one window can ask for: the server's `MAX_LIMIT`. A longer load is a chain of windows. */
const MAX_LIMIT = 1000

/**
 * The most rows that one ordered load can ask for: the rows that the live subscriptions of one connection hold in total
 * (the server's `MAX_CONNECTION_ROWS`). A larger load could never be served; it fails before any `sub`, so it takes no
 * place of the connection's 100 subscriptions.
 */
const MAX_LIST_ROWS = 100_000

function unsupportedOrder(what: string): FerrobaseError {
    return new FerrobaseError('unsupported_order', `An orderBy cannot use ${what}; Ferrobase orders by fields, text in lexical order`)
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
 * Translates a TanStack DB load into the query of its demand (spec section 6, "The adapter"). The `where`, and with a
 * cursor `where AND cursor.whereFrom`. The order terms, which must be bare fields and not use a `locale` or `custom`
 * text order. The limit: the load's own with a cursor (its `offset` is ignored), `offset + limit` without one, and none
 * without `orderBy`. An ordered load with a limit is served from a chain of windows (`chainLoad` in the sync), so its
 * limit can be above the server's 1000. Throws a FerrobaseError: `unsupported_expression` for a filter,
 * `kind_mismatch` for a comparison of two kinds, `unsupported_order` for an order that the server cannot serve.
 */
export function translateLoad(options: LoadSubsetOptions, definition: CompiledCollection): SubscriptionQuery {
    const base = translateWhere(options.where, definition)
    const from = options.cursor ? translateWhere(options.cursor.whereFrom, definition) : null
    const where = from === null ? base : base === null ? from : { and: [base, from] }
    if (!options.orderBy || options.orderBy.length === 0) {
        return { where }
    }
    const orderBy = options.orderBy.map(translateTerm)
    if (options.limit === undefined) {
        return { where, orderBy }
    }
    // Above `MAX_LIMIT` the adapter serves the load from a chain of windows, each of at most `MAX_LIMIT` rows.
    const limit = options.cursor ? options.limit : (options.offset ?? 0) + options.limit
    if (limit > MAX_LIST_ROWS) {
        throw unsupportedOrder(`a list of ${limit} rows (at most ${MAX_LIST_ROWS})`)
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
export function tieOf(options: LoadSubsetOptions, definition: CompiledCollection): { where: Expr | null; field: string; value: Scalar } | null {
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
        return { where: translateWhere(rest, definition), ...tie }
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

/** A condition's value: `null` is unknown. */
type Truth = boolean | null

const COMPARISON_NAMES = ['eq', 'ne', 'lt', 'lte', 'gt', 'gte'] as const

// The three-valued value of a node (spec section 3.1). A node of another kind (an operand, or `user`, which a
// filter never has) is unknown.
function truthOf(node: Expr, row: Readonly<Record<string, Scalar>>): Truth {
    if ('and' in node) {
        const parts = node.and.map((part) => truthOf(part, row))
        return parts.includes(false) ? false : parts.includes(null) ? null : true
    }
    if ('or' in node) {
        const parts = node.or.map((part) => truthOf(part, row))
        return parts.includes(true) ? true : parts.includes(null) ? null : false
    }
    if ('not' in node) {
        const inner = truthOf(node.not, row)
        return inner === null ? null : !inner
    }
    if ('isNull' in node) {
        const value = operandValue(node.isNull, row)
        return value === undefined ? null : value === null
    }
    if ('in' in node) {
        const value = operandValue(node.in[0], row)
        if (value === undefined || value === null) {
            return null
        }
        return truthOf({ or: node.in[1].map((literal): Expr => ({ eq: [{ value }, literal] })) }, row)
    }
    for (const name of COMPARISON_NAMES) {
        if (name in node) {
            const [left, right] = (node as Record<typeof name, [Expr, Expr]>)[name]
            const a = operandValue(left, row)
            const b = operandValue(right, row)
            return a === undefined || b === undefined ? null : foldComparison(name, a, b)
        }
    }
    return null
}

/**
 * Evaluates a translated filter for a row of a few fields, with the three values of the server (spec section 3):
 * true only when the filter is true. A comparison with null is unknown, and `not` of unknown is unknown. It is for
 * the window ranges and the cursors that the adapter makes, and it takes each node that `translateWhere` makes. It
 * orders and compares with the server's rules (fold.ts): text by the bytes of UTF-8, and a boolean as the number 0 or 1.
 */
export function holds(node: Expr, row: Readonly<Record<string, Scalar>>): boolean {
    return truthOf(node, row) === true
}

/** The rows from the start of a term's order through the end value (spec section 6, `window_range`). */
function windowRange(term: OrderTerm, end: Scalar): Expr {
    const field: Expr = { field: term.field }
    const isNull: Expr = { isNull: field }
    if (end === null) {
        return term.nulls === 'first' ? isNull : { and: [] }
    }
    const bound: Expr = term.direction === 'asc' ? { lte: [field, { value: end }] } : { gte: [field, { value: end }] }
    return term.nulls === 'first' ? { or: [isNull, bound] } : bound
}

/**
 * The rows after a term's value `end` in the term's order: the start of the next window of a chain. The same rows as
 * core's cursor (`followsBoundary`, utils/cursor.ts). Null when no row comes after: a null end with nulls last.
 */
export function afterEnd(term: OrderTerm, end: Scalar): Expr | null {
    const field: Expr = { field: term.field }
    const isNull: Expr = { isNull: field }
    if (end === null) {
        return term.nulls === 'first' ? { not: isNull } : null
    }
    const bound: Expr = term.direction === 'asc' ? { gt: [field, { value: end }] } : { lt: [field, { value: end }] }
    return term.nulls === 'last' ? { or: [bound, isNull] } : bound
}

/**
 * The value of a translated cursor (`cursor.whereFrom`) on the first term: core makes `gt(f, v)` or `lt(f, v)`, with
 * `or(…, isNull(f), isUndefined(f))` when nulls are last. Null for any other form: the chain then matches the cursor by
 * its exact form only.
 */
export function cursorValue(from: Expr, term: OrderTerm): { value: Scalar } | null {
    const node = 'or' in from ? from.or[0] : from
    const name = term.direction === 'asc' ? 'gt' : 'lt'
    if (node === undefined || !(name in node)) {
        return null
    }
    const [left, right] = (node as Record<typeof name, [Expr, Expr]>)[name]
    return 'field' in left && left.field === term.field && 'value' in right ? { value: right.value } : null
}

/** The parts of a TanStack DB PendingMutation that become a write, and that the queue keeps to show the change again. */
export interface MutationLike {
    type: 'insert' | 'update' | 'delete'
    key: string | number
    modified: object
    original: object
    changes: object
    collection: MutationCollection
}

/** What a handler reads of its transaction: the mutations, and its place in the order of the collection's transactions. */
export interface HandledTransaction {
    mutations: readonly MutationLike[]
    createdAt: Date
    sequenceNumber: number
}

// A copy of a row of a mutation as the queue keeps it: no key that starts with `$` (TanStack DB's virtual properties),
// no `undefined` value. `_version` stays: the screen shows the row as it was.
function storedRow(value: object): Record<string, unknown> {
    return Object.fromEntries(Object.entries(value).filter(([key, field]) => !key.startsWith('$') && field !== undefined))
}

/** One mutation of a transaction as an entry of the queue keeps it, to show the change again (also after a restart). */
export function storedMutation(address: string, mutation: MutationLike): StoredMutation {
    return {
        collection: address,
        type: mutation.type,
        key: String(mutation.key),
        modified: storedRow(mutation.modified),
        original: storedRow(mutation.original),
        changes: storedRow(mutation.changes),
    }
}

/** What `writeMutations` and the restore need of an adapter: in the config as `utils.ferrobase`. */
export interface AdapterInfo {
    connection: Connection
    address: string
    definition: CompiledCollection
    jsonFields: ReadonlySet<string>
}

// Each `AdapterInfo` that `adapterConfig` made, by itself: `writeMutations` reads `utils.ferrobase` of a collection of
// any kind and takes only an object that is here (fact S1.12; no cast of a value of `utils`).
const adapterInfos = new WeakMap<object, AdapterInfo>()

function adapterInfoOf(collection: MutationCollection): AdapterInfo | undefined {
    const info: unknown = collection.utils.ferrobase
    return typeof info === 'object' && info !== null ? adapterInfos.get(info) : undefined
}

/**
 * A mutation function for `createTransaction`: it sends the mutations of all Ferrobase collections of the transaction as one
 * batch, in the order of the mutations, and gives the queue what it needs to keep them on the screen, also after a restart.
 * With a queue it resolves when the entry is stored; with none, when the server answered.
 *
 * @example
 * const transaction = createTransaction({ mutationFn: writeMutations(connection) })
 * transaction.mutate(() => {
 *     authors.insert(author)
 *     notes.insert({ ...note, author: author.id })
 * })
 */
export function writeMutations(connection: Connection): (params: { transaction: HandledTransaction }) => Promise<void> {
    return ({ transaction }) => {
        const infos = new Map<MutationLike, AdapterInfo>()
        const ops: WriteOp[] = []
        const byCollection = new Map<AdapterInfo, WriteOp[]>()
        for (const mutation of transaction.mutations) {
            const info = adapterInfoOf(mutation.collection)
            if (info === undefined || info.connection !== connection) {
                return Promise.reject(
                    new FerrobaseError('unregistered_collection', 'writeMutations got a mutation of a collection that is not a Ferrobase collection of this connection')
                )
            }
            infos.set(mutation, info)
            const made = toWriteOps(info.address, [mutation])
            ops.push(...made)
            byCollection.set(info, [...(byCollection.get(info) ?? []), ...made])
        }
        const jsonFields = new Set<string>()
        for (const [info, collectionOps] of byCollection) {
            const problem = checkOps(info.address, info.definition, collectionOps) ?? checkWriteOps(collectionOps, info.jsonFields)
            if (problem) {
                return Promise.reject(problem)
            }
            for (const field of info.jsonFields) jsonFields.add(field)
        }
        const link = queueLinkOf(connection)
        const addressOf = (mutation: MutationLike) => infos.get(mutation)?.address ?? ''
        if (link !== undefined) {
            return queueWrite(link, transaction, ops, addressOf, jsonFields)
        }
        if (ops.length === 0) {
            return Promise.resolve()
        }
        // The exact check of each collection ran above; the connection's own check with the union cannot refuse what they passed.
        return connection.write(ops, { jsonFields, mutations: transaction.mutations.map((mutation) => storedMutation(addressOf(mutation), mutation)) })
    }
}

/**
 * Gives `ops` to the queue of `link` with the mutations of `transaction`, and shows them as one overlay at the place of
 * the transaction (2c spec section 9). It runs in the tick of the handler (inside `commit()` of the app's transaction).
 * The result is `stored`: the app's transaction completes when the entry is on the device, and TanStack DB then drops
 * its optimistic state while the overlay shows the same rows at the same place (facts O1, O6). A write that the queue
 * does not take: the overlay is refused first, then the handler rejects and the app's transaction rolls back.
 */
function queueWrite(link: QueueLink, transaction: HandledTransaction, ops: WriteOp[], addressOf: (mutation: MutationLike) => string, jsonFields: ReadonlySet<string>): Promise<void> {
    if (ops.length === 0) {
        // Nothing is shown and nothing is stored; `answered` of the transaction resolves (plan decision 15).
        link.track(transaction, Promise.resolve())
        return Promise.resolve()
    }
    const mutations: StoredMutation[] = []
    const placed: PlacedMutation[] = []
    for (const mutation of transaction.mutations) {
        const kept = storedMutation(addressOf(mutation), mutation)
        mutations.push(kept)
        placed.push({ stored: kept, collection: mutation.collection })
    }
    // The overlay shows before the write goes to the queue, so its end follows `answered` through this promise. It is
    // tracked, so that a collection that registers again (a module hot reload) gets it (`moveShown`).
    let follow: (answered: Promise<void>) => void = () => undefined
    const settled = new Promise<void>((resolve) => {
        follow = resolve
    })
    const tracked = showTracked(link, placed, { of: transaction }, settled)
    const write = link.write(ops, { jsonFields, mutations }, { createdAt: transaction.createdAt, sequenceNumber: transaction.sequenceNumber })
    follow(write.answered)
    link.track(transaction, write.answered)
    write.stored.catch(() => refuseShown(tracked.overlay))
    return write.stored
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
 * The bytes of `text` as UTF-8. A lone surrogate counts 3, the bytes of U+FFFD: server code can write such a text, and
 * the server stores U+FFFD for it. A client write that holds one is refused as a whole frame (`invalid_message`).
 */
function utf8Bytes(text: string): number {
    let bytes = 0
    for (let index = 0; index < text.length; index += 1) {
        const point = text.codePointAt(index) ?? 0
        if (point < 0x80) {
            bytes += 1
        } else if (point < 0x800) {
            bytes += 2
        } else if (point < 0x10000) {
            bytes += 3
        } else {
            bytes += 4
            // The second unit of the pair.
            index += 1
        }
    }
    return bytes
}

/**
 * The first value of a row or a set that the schema refuses, as an `invalid_row` error that names the
 * field: an unknown field, a derived field, null for a field that cannot hold null, an enum value outside the list, a
 * text above the `maxBytes` of its field, or an int or a date that is not an integer in its range. The server checks
 * the same and more; this gives a fast,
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
        if (field.type === 'text' && field.derived === true) {
            return invalid(name, 'is derived: only the server writes it')
        }
        if (value === null) {
            if (field.required || field.default !== undefined) {
                return invalid(name, field.required ? 'cannot be null: it is required' : 'cannot be null: it has a default')
            }
            continue
        }
        if (field.type === 'text' && field.maxBytes !== undefined && typeof value === 'string') {
            const bytes = utf8Bytes(value)
            if (bytes > field.maxBytes) {
                return invalid(name, `is ${bytes} bytes of text; the most is ${field.maxBytes}`)
            }
        }
        if (field.type === 'json' && field.maxBytes !== undefined) {
            // The server counts the JSON text that it stores: that of `JSON.stringify`.
            const bytes = utf8Bytes(JSON.stringify(value) ?? '')
            if (bytes > field.maxBytes) {
                return invalid(name, `is ${bytes} bytes of JSON text; the most is ${field.maxBytes}`)
            }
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
 * as `undefined`) gets its default, or null when it can hold null; a derived field is left out. So the optimistic row is the row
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
        // No row that a user gets holds a derived field, so the optimistic row does not hold one either.
        const derived = field.type === 'text' && field.derived === true
        if (!(name in row) && !derived) {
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
    // The needs of the subset's rows for its expand paths (none without expand).
    filer: Filer
    handlers: SubscriptionHandlers
    // After a pass that threw: the subset subscribed again, and its first answer has not come.
    recovering: FerrobaseError | null
    // The chain whose window this subset is (an ordered load with a limit), else null.
    chain: Chain | null
}

/**
 * Contiguous server windows of one family (the same base `where`, `orderBy` and `expand`), in the order of the first
 * term. The first window starts at `start` (`expr` null: at the start of the order; else the rows of `expr`, a
 * cursor, whose value is `value` when known). Each later window starts after the end of the one before
 * (`afterEnd`), so the windows do not overlap, and their union is the live range from `start` through the end of the
 * last one. Each window is one server subscription of at most `MAX_LIMIT` rows.
 */
interface Chain {
    family: Family
    start: { expr: Expr | null; value: { value: Scalar } | null }
    segments: Subset[]
}

/** The chains of one family. Their loads run one at a time, in order (`busy`); `waiting` counts those not settled. */
interface Family {
    key: string
    base: Expr | null
    orderBy: OrderTerm[]
    first: OrderTerm
    expand: string[]
    chains: Chain[]
    busy: Promise<void>
    waiting: number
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
 * and the holder table, the store and the health of the sync that runs now, so that the key sets of the
 * connection can file rows here.
 */
export interface AdapterLinks {
    readonly tags: WeakMap<object, readonly string[]>
    subscribing: readonly string[] | undefined
    running: {
        held: SubsetRows
        apply(compute: () => CollectionWrite[]): Promise<void>
        stored(id: string): Row | undefined
        report(error: FerrobaseError, failing: boolean): void
    } | null
    // True while the sync's cleanup runs: the store and the holder table are being dropped.
    cleaning: boolean
    // Another collection of the address replaced this one in the registry (a module hot reload): its cleanup
    // tells the registry nothing, because the key sets file into the new collection.
    retired: boolean
}

// The `written` map of each running sync, by its TanStack DB collection (a probe for tests: `writtenSizeOf`).
const writtenMaps = new WeakMap<object, ReadonlyMap<string, unknown>>()

/** How many entries the version rule's map of written rows has now (0 when no sync runs). For tests. */
export function writtenSizeOf(collection: object): number {
    return writtenMaps.get(collection)?.size ?? 0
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
 * A field that a key subscription can use (spec section 9.2): `id`, or a relation field with no field read rule
 * that is the first column of an index.
 */
export function isKeyField(definition: CompiledCollection, field: string): boolean {
    if (field === 'id') {
        return true
    }
    const spec = definition.fields[field]
    return spec?.type === 'relation' && spec.read === undefined && definition.indexes.some((index) => index.fields[0] === field)
}

// `inArray(field, [...])` with text values (a null value matches no row, and is left out); null for any other node.
function keyTerm(node: Expression | undefined): { field: string; values: string[] } | null {
    if (node?.type !== 'func' || node.name !== 'in' || node.args.length !== 2) {
        return null
    }
    const [first, second] = node.args
    const field = first?.type === 'ref' && first.path.length === 1 ? first.path[0] : undefined
    const list: unknown = second?.type === 'val' ? second.value : undefined
    if (field === undefined || !Array.isArray(list)) {
        return null
    }
    const items: readonly unknown[] = list
    if (!items.every((value) => value === null || typeof value === 'string')) {
        return null
    }
    return { field, values: items.filter((value): value is string => typeof value === 'string') }
}

/**
 * The key load of a lazy load (spec section 11.2, the shapes that rc.1.6 makes): a bare `inArray(f, values)` on a
 * key field (`isKeyField`), or `and(w, inArray(f, values))` (the `in` last) with more than 100 values, for which
 * TanStack DB applies `w` on the client. Null for every other load: a load with an order, a limit, an offset or a
 * cursor, and `and(w, in)` with at most 100 values, are plain subscriptions.
 */
export function keyLoadOf(options: LoadSubsetOptions, definition: CompiledCollection): { field: string; values: string[] } | null {
    if ((options.orderBy && options.orderBy.length > 0) || options.limit !== undefined || (options.offset ?? 0) !== 0 || options.cursor) {
        return null
    }
    const where = options.where
    if (where?.type !== 'func') {
        return null
    }
    const bare = keyTerm(where)
    if (bare !== null) {
        return isKeyField(definition, bare.field) ? bare : null
    }
    if (where.name !== 'and' || where.args.length < 2) {
        return null
    }
    const last = keyTerm(where.args[where.args.length - 1])
    return last !== null && last.values.length > MAX_IN_VALUES && isKeyField(definition, last.field) ? last : null
}

/**
 * A key load sends only its values: TanStack DB applies the rest of the `where` (the `w` of `and(w, in)`) on the client.
 * The rest gets the checks of a plain load all the same, with the same errors: a `where` must not pass or fail by the
 * size of its list.
 */
function checkKeyLoadRest(where: Expression | undefined, definition: CompiledCollection): void {
    if (where?.type === 'func' && where.name === 'and') {
        for (const part of where.args.slice(0, -1)) {
            translateNode(part, definition)
        }
    }
}

/**
 * The health of a collection, as the sync reports it: each error that fails now. The reports go out in a
 * microtask, compared by value (code and message), so that a pass never runs TanStack DB's health listeners
 * and one error that two subsets share is one failure.
 */
function healthOf(reportError: (error: FerrobaseError) => void, reportHealthy: (error: FerrobaseError) => void) {
    const wanted = new Map<string, { error: FerrobaseError; count: number }>()
    const shown = new Map<string, FerrobaseError>()
    let queued = false
    let stopped = false
    const keyOf = (error: FerrobaseError) => `${error.code}\n${error.message}`
    function flush() {
        queued = false
        if (stopped) {
            return
        }
        for (const [key, error] of [...shown]) {
            if (!wanted.has(key)) {
                shown.delete(key)
                reportHealthy(error)
            }
        }
        for (const [key, { error }] of wanted) {
            if (!shown.has(key)) {
                shown.set(key, error)
                reportError(error)
            }
        }
    }
    return {
        report(error: FerrobaseError, failing: boolean) {
            const key = keyOf(error)
            const entry = wanted.get(key)
            if (failing) {
                wanted.set(key, { error: entry?.error ?? error, count: (entry?.count ?? 0) + 1 })
            } else if (entry !== undefined) {
                if (entry.count <= 1) {
                    wanted.delete(key)
                } else {
                    wanted.set(key, { error: entry.error, count: entry.count - 1 })
                }
            }
            if (!queued) {
                queued = true
                queueMicrotask(flush)
            }
        },
        stop() {
            stopped = true
        },
    }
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
 * sync, so that the collection can be the target of key sets and can have views.
 */
export function adapterConfig<C extends CollectionHandle>(
    options: FerrobaseCollectionOptions<C>,
    links: AdapterLinks | null
): CollectionConfig<FerrobaseRow<C>, string, RowSchema<C>> & { schema: RowSchema<C> } {
    const { connection, collection: handle } = options
    const address = addressOf(options)
    const definition = handle.compiled
    const registry = registryOf(connection)
    const filing = registry.filing
    const alwaysFetch: readonly string[] = options.alwaysFetchRelations ?? []

    // The expand paths of a load: the collection's `alwaysFetchRelations`, and the paths of the view that the
    // load's subscription came from. The first load of an unordered query runs inside the view's
    // `subscribeChanges`, before its subscription is in `tags` (fact X3): it takes the view that subscribes now.
    function expandOf(load: LoadSubsetOptions): string[] {
        const tagged = load.subscription === undefined ? undefined : links?.tags.get(load.subscription)
        return normalizePaths([...alwaysFetch, ...(tagged ?? links?.subscribing ?? [])])
    }
    const schemaOf = (target: string) => registry.target(target)?.definition
    const jsonFields: ReadonlySet<string> = new Set(Object.keys(definition.fields).filter((name) => definition.fields[name]?.type === 'json'))
    const info: AdapterInfo = { connection, address, definition, jsonFields }
    adapterInfos.set(info, info)
    type T = FerrobaseRow<C>

    // With a queue, the transaction completes when the entry is stored, and an overlay keeps the change on the screen
    // until the answer (2c spec section 9 and decision 28). With no queue, the transaction persists until the answer
    // (spec decision 29: the behaviour of 2a).
    function persist({ transaction }: { transaction: HandledTransaction }): Promise<void> {
        const ops = toWriteOps(address, transaction.mutations)
        const problem = checkOps(address, definition, ops)
        if (problem) {
            return Promise.reject(problem)
        }
        const link = queueLinkOf(connection)
        if (link !== undefined) {
            return queueWrite(link, transaction, ops, () => address, jsonFields)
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
        // Read by `writeMutations` in the mutation function of a transaction (as `mutation.collection.utils.ferrobase`).
        utils: { ferrobase: info },
        sync: {
            // An `update` frame carries the whole visible row: `full` makes TanStack DB replace the stored row
            // (its default, `partial`, merges), so a field that becomes hidden leaves the row.
            rowUpdateMode: 'full',
            sync: ({ collection, begin, write, commit, markReady, reportError, reportHealthy }) => {
                const subsets = new Map<string, Subset>()
                // The last row that this sync wrote for each id (null: a delete): the stored row of the version rule.
                // It is not `collection.get`, because TanStack DB holds sync writes back while a mutation persists,
                // and shows the optimistic row then: a row older than a held write must not replace it. An id that
                // this sync did not write has the row of `collection.base`. An entry is needed only while TanStack DB
                // holds sync writes back (a mutation that persists): when it holds none, `collection.base` has every
                // written row, and the map is cleared (`settleWritten`, at each write and after each commit).
                const written = new Map<string, Row | null>()
                writtenMaps.set(collection, written)
                const storedRow = (id: string): Row | undefined => {
                    if (written.has(id)) {
                        return written.get(id) ?? undefined
                    }
                    return collection.base.get(id) as Row | undefined
                }
                function settleWritten() {
                    if (collection._state.pendingSyncedTransactions.length === 0) {
                        written.clear()
                    }
                }
                // The ids of the rows that the store holds now.
                function storedIds(): string[] {
                    const ids = new Set([...collection.base.keys()].map(String))
                    for (const [id, row] of written) {
                        if (row === null) {
                            ids.delete(id)
                        } else {
                            ids.add(id)
                        }
                    }
                    return [...ids]
                }
                const held = new SubsetRows(storedRow)
                const health = healthOf(reportError, reportHealthy)
                let running = true

                // Writes to the store in one transaction. A row that the store holds is written as an update (also a
                // row that an earlier sync run kept): an insert of it would throw `DuplicateKeySyncError`. When a write
                // throws, the transaction is dropped (a commit with an aborted signal) and the error is thrown again:
                // no transaction stays open.
                function store(writes: CollectionWrite[]): Promise<void> {
                    if (writes.length === 0) {
                        return Promise.resolve()
                    }
                    settleWritten()
                    const now = new Map<string, Row | null>()
                    begin()
                    try {
                        for (const change of writes) {
                            const id = change.type === 'delete' ? change.id : String(change.row.id)
                            const present = now.has(id) ? now.get(id) !== null : storedRow(id) !== undefined
                            if (change.type === 'delete') {
                                if (present) {
                                    write({ type: 'delete', key: change.id })
                                }
                                now.set(id, null)
                            } else {
                                write({ type: present ? 'update' : 'insert', value: change.row as unknown as T })
                                now.set(id, change.row)
                            }
                        }
                    } catch (error) {
                        const abandon = new AbortController()
                        abandon.abort()
                        void Promise.resolve(commit(abandon.signal)).catch(() => undefined)
                        throw error
                    }
                    const committed = commit()
                    for (const [id, row] of now) {
                        written.set(id, row)
                    }
                    settleWritten()
                    const receipt = Promise.resolve(committed).then(() => {
                        if (running) {
                            settleWritten()
                        }
                    })
                    // Many receipts have no caller that awaits them (a sweep, a prune, a frame with no load). TanStack DB
                    // holds the commit while a mutation of the row persists, and a cleanup then rejects it with
                    // `SyncTransactionAbortedError`: that must not be an unhandled rejection. A caller that awaits the
                    // receipt still gets the rejection.
                    receipt.catch(() => undefined)
                    return receipt
                }

                // One change of the holder state and its store writes, together: when the store throws, the
                // holder state goes back, so it never holds a row that the store lacks. It is a store write of the
                // filing (`Filing.write`): an unload that a change callback asks for inside it waits (`Filing.whenIdle`).
                function apply(compute: () => CollectionWrite[]): Promise<void> {
                    return filing.write(() => held.change(compute, store))
                }
                if (links) {
                    links.running = { held, apply, stored: storedRow, report: health.report }
                    links.cleaning = false
                }

                // Each load that holds a subset, by the exact options object that core gives back to `unloadSubset`.
                // A chain load holds one reference on each window of its rows.
                const acquisitions = new Map<LoadSubsetOptions, Subset[]>()
                // Each load that a key set serves.
                const keyLoads = new Map<LoadSubsetOptions, KeyLoad>()
                let nextOwner = 1

                // A new sync run (`reload()`, a start after a cleanup, or a recovery after a pass that threw) finds rows
                // in the store. A kept row that no holder takes leaves: it is a row that no query asks for now. The
                // sweep runs after each pass while rows are kept, and decides for each row:
                // - a row that a holder takes stays, and is no longer kept;
                // - while a subscription of the run has not answered, or a recovery of the connection runs, every row
                //   waits (any subscription can take any row);
                // - a row whose value a key set of this collection needs, and has no answer for yet, waits. A value
                //   that never gets an answer holds back only the rows with that value;
                // - a row with an optimistic change that has not settled is not deleted, and stays kept: the settle of
                //   the change runs the sweep again;
                // - every other row leaves.
                let kept: string[] = storedIds()
                const pending = new Set<Promise<unknown>>()
                function track(ready: Promise<void>): Promise<void> {
                    if (kept.length > 0) {
                        pending.add(ready)
                        const done = () => {
                            pending.delete(ready)
                            sweep()
                        }
                        ready.then(done, done)
                    }
                    return ready
                }
                function hasOptimisticChange(id: string): boolean {
                    return collection._state.optimisticUpserts.has(id) || collection._state.optimisticDeletes.has(id)
                }
                // The transactions whose settle runs the sweep again (each one once).
                const watched = new WeakSet<object>()
                // A kept row with an optimistic change stays kept: when each transaction that changes it settles
                // (it persists, fails, or is rolled back), the sweep looks at the row again.
                function sweepAfterSettle(id: string) {
                    for (const transaction of collection._state.transactions.values()) {
                        if (watched.has(transaction) || !transaction.mutations.some((mutation) => mutation.collection === collection && String(mutation.key) === id)) {
                            continue
                        }
                        watched.add(transaction)
                        const again = () => queueMicrotask(sweep)
                        transaction.when('settled').then(again, again)
                    }
                }
                // A sweep asked for inside a store write or a pass (also the sweep's own write: the end of its pass asks
                // for the sweeps) runs after the outermost of them (`Filing.whenIdle`).
                function sweep() {
                    filing.whenIdle(sweepNow)
                }
                function sweepNow() {
                    if (!running || kept.length === 0 || pending.size > 0 || filing.holdsSweeps) {
                        return
                    }
                    const waiting: string[] = []
                    const ghosts: string[] = []
                    for (const id of kept) {
                        const row = storedRow(id)
                        if (row === undefined || held.holds(id)) {
                            continue
                        }
                        if (hasOptimisticChange(id)) {
                            waiting.push(id)
                            sweepAfterSettle(id)
                            continue
                        }
                        if (filing.waitsFor(address, row)) {
                            waiting.push(id)
                        } else {
                            ghosts.push(id)
                        }
                    }
                    if (ghosts.length === 0) {
                        kept = waiting
                        return
                    }
                    // The write is a pass of the filing, from every caller of the sweep (the end of a pass, a load that
                    // settles, the end of a recovery): when the store refuses it, the filing reports it and recovers.
                    // `kept` changes only after the write, so the ghosts stay kept, and a later sweep (the end of that
                    // recovery) deletes them. The pass is in the store write, so that the sweeps that its end asks for run
                    // after `kept` changed.
                    filing.write(() => {
                        let written = false
                        filing.pass(() => {
                            void store(ghosts.map((id): CollectionWrite => ({ type: 'delete', id })))
                            written = true
                        })
                        if (written) {
                            kept = waiting
                        }
                    })
                }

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

                // A lazy load of a join or an include on a key field goes to the key set of the field and the load's
                // expand paths (spec section 11.2), with no limit of values; every other load is a subscription.
                function loadSubset(loadOptions: LoadSubsetOptions): true | Promise<void> {
                    const keys = links !== null && !links.retired ? keyLoadOf(loadOptions, definition) : null
                    if (keys === null) {
                        return track(subsetLoad(loadOptions))
                    }
                    let load: KeyLoad
                    try {
                        checkKeyLoadRest(loadOptions.where, definition)
                        load = filing.load({ address, field: keys.field, paths: expandOf(loadOptions) }, keys.values, loadOptions.signal)
                    } catch (error) {
                        return Promise.reject(error)
                    }
                    keyLoads.set(loadOptions, load)
                    // The sweep waits for the values of a key load by row (`filing.waitsFor`), not for the load.
                    return load.ready
                }

                function subsetLoad(loadOptions: LoadSubsetOptions): Promise<void> {
                    let query: SubscriptionQuery
                    const expand = expandOf(loadOptions)
                    try {
                        query = translateLoad(loadOptions, definition)
                    } catch (error) {
                        return Promise.reject(error)
                    }
                    if (expand.length > 0) {
                        query = { ...query, expand }
                    }
                    const tie = tieOf(loadOptions, definition)
                    const covering = tie ? coveringWindow({ ...tie, expand }) : undefined
                    if (covering) {
                        covering.refs += 1
                        acquisitions.set(loadOptions, [covering])
                        return covering.ready
                    }
                    const base = translateWhere(loadOptions.where, definition)
                    const from = loadOptions.cursor ? translateWhere(loadOptions.cursor.whereFrom, definition) : null
                    const first = query.orderBy?.[0]
                    if (query.orderBy && first && query.limit !== undefined) {
                        return chainLoad(loadOptions, { base, from, orderBy: query.orderBy, first, expand, need: query.limit })
                    }
                    if (!query.orderBy && from === null) {
                        const whole = wholeChain(base, expand)
                        if (whole) {
                            for (const segment of whole) segment.refs += 1
                            acquisitions.set(loadOptions, whole)
                            return Promise.resolve()
                        }
                    }
                    const owner = String(nextOwner++)
                    // A refetch asks again: a new server subscription that no other load shares (fact E). The key
                    // holds the expand list: two loads with other expands are two subscriptions.
                    const key = loadOptions.refetch ? `${JSON.stringify(query)}#${owner}` : JSON.stringify(query)
                    // A failed subset gets no more updates from the server: a new load does not join it.
                    const existing = subsets.get(key)
                    if (existing && !existing.failure) {
                        existing.refs += 1
                        acquisitions.set(loadOptions, [existing])
                        return existing.ready
                    }
                    let subset: Subset
                    try {
                        subset = openSubset({ key, owner, query, base, from, expand, chain: null })
                    } catch (error) {
                        return Promise.reject(error)
                    }
                    acquisitions.set(loadOptions, [subset])
                    return subset.ready
                }

                // A live window that the chain of a family holds whole, from the start of the order to an open end, for
                // an unordered load of the same `where` and expand (core's full-source read): its segments, else null.
                // Each segment must have its first snapshot, no failure and no recovery, so the chain holds every row.
                function wholeChain(base: Expr | null, expand: string[]): Subset[] | null {
                    const where = JSON.stringify(base)
                    const paths = JSON.stringify(expand)
                    for (const family of families.values()) {
                        if (JSON.stringify(family.base) !== where || JSON.stringify(family.expand) !== paths) {
                            continue
                        }
                        for (const chain of family.chains) {
                            if (chain.start.expr === null && chain.segments.every(healthy) && isOpenTail(chain, family.first)) {
                                return [...chain.segments]
                            }
                        }
                    }
                    return null
                }

                // The families of the ordered loads with a limit, by the JSON of their base `where`, `orderBy` and expand.
                const families = new Map<string, Family>()

                function healthy(segment: Subset): boolean {
                    return segment.established && !segment.ended && segment.failure === null && segment.recovering === null
                }

                // The tail window of the chain has no end, or ends on null with nulls last: it holds every later row.
                function isOpenTail(chain: Chain, first: OrderTerm): boolean {
                    const tail = chain.segments.at(-1)
                    return tail !== undefined && tail.end !== null && (tail.end === 'open' || (tail.end.value === null && first.nulls === 'last'))
                }

                // The distinct ids that `segments` hold, whose stored row `after` (null: every row) holds.
                function heldIds(segments: readonly Subset[], after: Expr | null): Set<string> {
                    const ids = new Set<string>()
                    for (const segment of segments) {
                        for (const id of held.heldBy(segment.owner)) {
                            const row = storedRow(id)
                            if (row !== undefined && (after === null || holds(after, row as Record<string, Scalar>))) {
                                ids.add(id)
                            }
                        }
                    }
                    return ids
                }

                // The chain of `family` whose range holds the start of a load (its cursor `from`, of value `value`;
                // null: the start of the order), and the index of its segment that holds it. Only chains whose
                // segments are all healthy count: a failed or recovering window breaks its chain for new loads.
                function locate(family: Family, from: Expr | null, value: { value: Scalar } | null): { chain: Chain; index: number } | null {
                    const first = family.first
                    for (const chain of family.chains) {
                        if (chain.segments.length === 0 || !chain.segments.every(healthy)) continue
                        if (from === null) {
                            if (chain.start.expr === null) return { chain, index: 0 }
                            continue
                        }
                        // A chain that starts at this cursor: the same form, or the same value (a chain that a split
                        // made starts with `afterEnd`, which is not the form of core's cursor when nulls are last).
                        const sameForm = chain.start.expr !== null && JSON.stringify(chain.start.expr) === JSON.stringify(from)
                        const sameValue = chain.start.value !== null && value !== null && Object.is(chain.start.value.value, value.value)
                        if (sameForm || sameValue) return { chain, index: 0 }
                        if (value === null) continue
                        const point = { [first.field]: value.value }
                        if (chain.start.expr !== null && !holds(chain.start.expr, point)) continue
                        // A null end with nulls last has the range of every row, so the open tail matches here too.
                        const index = chain.segments.findIndex((segment) => segment.end === 'open' || (segment.end !== null && holds(windowRange(first, segment.end.value), point)))
                        if (index >= 0) return { chain, index }
                    }
                    return null
                }

                /**
                 * An ordered load with a limit: `need` rows after its start (spec section 6, "The adapter", and lane
                 * g194). Served from the chain of its family that holds its start, or from a new chain. The load
                 * resolves only when the chain's windows hold at least `need` rows after the start, or the chain's tail
                 * has no end: then core reads the rows from the store. Else the chain grows by one window after its tail
                 * and counts again. So a repair (`refetch`) gets the rows of the live windows, and a new `sub` only for
                 * rows that they lack. A window is a fixed range (spec section 6, "The window"), so the union of a
                 * chain's windows is its live range, and the count is right after each applied frame. A count that a
                 * later frame changes (a delete, a move between two windows) reaches core as a change of a row it
                 * holds, and core repairs again.
                 */
                function chainLoad(loadOptions: LoadSubsetOptions, load: { base: Expr | null; from: Expr | null; orderBy: OrderTerm[]; first: OrderTerm; expand: string[]; need: number }): Promise<void> {
                    const familyKey = JSON.stringify({ where: load.base, orderBy: load.orderBy, expand: load.expand })
                    let family = families.get(familyKey)
                    if (!family) {
                        family = { key: familyKey, base: load.base, orderBy: load.orderBy, first: load.first, expand: load.expand, chains: [], busy: Promise.resolve(), waiting: 0 }
                        families.set(familyKey, family)
                    }
                    // The references of this load: a later `unloadSubset` gives back each. A new window joins it while the
                    // load waits, so an unload in the wait ends that window too.
                    const hold: Subset[] = []
                    acquisitions.set(loadOptions, hold)
                    // With no load of the family in flight, the load runs at once (its `sub` goes out in this call, as a
                    // plain load's does); else it waits for the loads before it.
                    const current = family
                    const run = current.waiting === 0 ? serveChain(current, loadOptions, hold, load) : current.busy.then(() => serveChain(current, loadOptions, hold, load))
                    current.waiting += 1
                    const done = () => {
                        current.waiting -= 1
                    }
                    current.busy = run.then(done, done)
                    return run
                }

                // A load that fails gives back every reference that it took, at once, as a refused plain load ends its
                // subset: else the windows that it opened before the refusal would hold places of the connection until
                // core drops the failed demand.
                async function serveChain(family: Family, loadOptions: LoadSubsetOptions, hold: Subset[], load: { base: Expr | null; from: Expr | null; need: number }): Promise<void> {
                    try {
                        await growChain(family, loadOptions, hold, load)
                    } catch (error) {
                        if (acquisitions.get(loadOptions) === hold) {
                            acquisitions.delete(loadOptions)
                            const taken = [...hold]
                            filing.whenIdle(() => {
                                for (const subset of taken) {
                                    subset.refs -= 1
                                    if (subset.refs <= 0) {
                                        end(subset)
                                    }
                                }
                            })
                        }
                        throw error
                    }
                }

                async function growChain(family: Family, loadOptions: LoadSubsetOptions, hold: Subset[], load: { base: Expr | null; from: Expr | null; need: number }): Promise<void> {
                    const first = family.first
                    const value = load.from === null ? null : cursorValue(load.from, first)
                    const readAhead = loadOptions.cursor !== undefined || loadOptions.refetch === true
                    const need = Math.max(1, load.need)
                    const take = (segment: Subset) => {
                        if (!hold.includes(segment)) {
                            segment.refs += 1
                            hold.push(segment)
                        }
                    }
                    for (;;) {
                        // The demand ended while the load waited: its references are given back.
                        if (acquisitions.get(loadOptions) !== hold || !running) return
                        // A new chain joins its family with its first window.
                        const found = locate(family, load.from, value) ?? { chain: { family, start: { expr: load.from, value }, segments: [] }, index: 0 }
                        const { chain, index } = found
                        const segments = chain.segments.slice(index)
                        // The rows after the start, in every segment: a row that moved before the start can still be held
                        // by a later segment until its delete comes. An id that two segments hold (a move between them)
                        // counts once.
                        const counted = new Set<string>()
                        let last = -1
                        for (const [offset, segment] of segments.entries()) {
                            for (const id of heldIds([segment], load.from)) counted.add(id)
                            last = offset
                            if (counted.size >= need) break
                        }
                        if (counted.size >= need || isOpenTail(chain, first)) {
                            for (const segment of segments.slice(0, last + 1)) take(segment)
                            return
                        }
                        // The segments that the load counted stay while it waits for the new window: another query's
                        // unload cannot split the chain under it.
                        for (const segment of segments) take(segment)
                        const tail = chain.segments.at(-1)
                        // A tail that is not open has an end value (it is healthy, so its first snapshot came).
                        const start = tail === undefined ? chain.start.expr : tail.end === null || tail.end === 'open' ? null : afterEnd(first, tail.end.value)
                        if (tail !== undefined && start === null) {
                            throw new FerrobaseError('internal', 'a window of a chain that is not open has no end value')
                        }
                        const chainRows = readAhead ? heldIds(chain.segments, null).size : 0
                        const limit = Math.min(MAX_LIMIT, Math.max(need - counted.size, chainRows, 1))
                        const where = start === null ? load.base : load.base === null ? start : { and: [load.base, start] }
                        const query: SubscriptionQuery = { where, orderBy: family.orderBy, limit }
                        const owner = String(nextOwner++)
                        const segment = openSubset({
                            key: `chain#${owner}`,
                            owner,
                            query: family.expand.length > 0 ? { ...query, expand: family.expand } : query,
                            base: load.base,
                            from: start,
                            expand: family.expand,
                            chain,
                        })
                        chain.segments.push(segment)
                        if (!family.chains.includes(chain)) {
                            family.chains.push(chain)
                        }
                        // The new window's one reference is this load's.
                        hold.push(segment)
                        await segment.ready
                        // The window ended before its first snapshot (the demand ended, or the app closed the
                        // connection): the load ends with no more rows, as a plain load does.
                        if (segment.ended) return
                    }
                }

                // A new subset for `query`, with its server subscription, in `subsets` under `key`, with one reference.
                // A load with expand: every node's collection must be registered; it throws before any `sub`.
                function openSubset(spec: { key: string; owner: string; query: SubscriptionQuery; base: Expr | null; from: Expr | null; expand: string[]; chain: Chain | null }): Subset {
                    const { key, owner, query, expand } = spec
                    const filer = new Filer(expand, { ...definition, address }, schemaOf)
                    let resolveReady: (receipt: Promise<void>) => void = () => {}
                    let rejectReady: (error: FerrobaseError) => void = () => {}
                    const ready = new Promise<void>((resolve, reject) => {
                        resolveReady = resolve
                        rejectReady = reject
                    })
                    const subset: Subset = {
                        handlers: {
                            onSnapshot: () => {},
                            onDelta: () => {},
                            onInsert: () => {},
                            onUpdate: () => {},
                            onDelete: () => {},
                            onError: () => {},
                        },
                        recovering: null,
                        key,
                        owner,
                        query,
                        base: spec.base,
                        from: spec.from,
                        end: null,
                        ended: false,
                        refs: 1,
                        unsubscribe: () => {},
                        ready,
                        abandon: () => resolveReady(Promise.resolve()),
                        established: false,
                        failure: null,
                        filer,
                        chain: spec.chain,
                    }
                    subsets.set(key, subset)

                    // The subset as the owner of its passes: a pass that throws again during its recovery ends it.
                    const passOwner = {
                        get recovering() {
                            return subset.recovering !== null
                        },
                        fail: (error: FerrobaseError) => fail(subset, error),
                    }

                    // One frame of the subset in one pass: its expanded rows, then its own rows (`own`). The filings
                    // follow the rows that win the version rule against the store, as the store write does.
                    function frame(upserts: readonly Row[], leaves: readonly string[], expanded: readonly ExpandedNode[] | undefined, seq: number | undefined, own: () => CollectionWrite[]) {
                        let receipt: Promise<void> = Promise.resolve()
                        filing.pass(
                            () =>
                                filing.fileLevel({
                                    filer,
                                    upserts: upserts.map((row) => winnerOf(storedRow, row)),
                                    leaves,
                                    expanded,
                                    seq,
                                    write: () => {
                                        receipt = apply(own)
                                        filing.receipt(receipt)
                                    },
                                }),
                            passOwner
                        )
                        return receipt
                    }

                    // The ids that the subset's filer holds and that a snapshot of `rows` does not have.
                    function leavingIds(rows: readonly Row[]): string[] {
                        const ids = new Set(rows.map((row) => String(row.id)))
                        return [...filer.filings.keys()].filter((id) => !ids.has(id))
                    }

                    const handlers: SubscriptionHandlers = {
                        // Also runs after a reconnect: a diff, so the list does not flash.
                        onSnapshot: (rows, until, expanded, seq) => {
                            const receipt = frame(rows, leavingIds(rows), expanded, seq, () => held.applySnapshot(owner, rows))
                            if (!subset.established && query.orderBy) {
                                subset.end = until ?? 'open'
                            }
                            subset.established = true
                            // An answer: a recovery, or the wait after a `ready` (recovery.ts), no longer waits for it.
                            subset.recovering = null
                            filing.recovered(subset)
                            resolveReady(receipt)
                        },
                        // After a reconnect from the last number of the subscription: one commit with the
                        // upserts and the deletes of the ids that this subset holds. A served prefix stays
                        // whole (its window keeps its end), so core needs no `invalidateLoadedSubsets()`.
                        onDelta: (rows, deletes, expanded, seq) => {
                            frame(
                                rows,
                                deletes.filter((id) => filer.filings.has(id)),
                                expanded,
                                seq,
                                () => held.applyDelta(owner, rows, deletes)
                            )
                            filing.recovered(subset)
                        },
                        onInsert: (row, expanded, seq) => {
                            frame([row], [], expanded, seq, () => held.applyInsert(owner, row))
                        },
                        onUpdate: (row, expanded, seq) => {
                            frame([row], [], expanded, seq, () => held.applyUpdate(owner, row))
                        },
                        // An unknown delete is nothing: the subset does not hold the row.
                        onDelete: (id) => {
                            frame([], [id], undefined, undefined, () => held.applyDelete(owner, id))
                        },
                        onError: (error) => {
                            filing.recovered(subset)
                            if (!subset.established && error.code === 'closed') {
                                // The app closed the connection: the load ends with no rows and no error. A rejected
                                // first load fails its live queries, and TanStack DB logs each one as an error.
                                end(subset)
                                return
                            }
                            if (!subset.established) {
                                // A refusal of the first `sub`: the load rejects, and there are no rows.
                                // The rejection comes first, so that `end` cannot resolve the load.
                                rejectReady(error)
                                end(subset)
                                return
                            }
                            // The server ended a subscription whose rows the app shows: nothing updates them
                            // any more. They stay (stale rows that are labelled are better than a false
                            // empty list), also the related rows that they need, until the demand ends. The
                            // collection's health shows the error as a `failureReason`, which its live queries
                            // share. The status stays `ready`.
                            subset.failure = error
                            health.report(error, true)
                        },
                    }
                    subset.handlers = handlers
                    subset.unsubscribe = connection.subscribe(address, query, handlers)
                    return subset
                }

                // The loop guard: a pass of the subset threw again during its recovery. The subscription ends with
                // the error, as when the server ends it; `reload()` cures it.
                function fail(subset: Subset, error: FerrobaseError) {
                    subset.unsubscribe()
                    subset.unsubscribe = () => {}
                    subset.recovering = null
                    subset.handlers.onError?.(error)
                }

                // The recovery after a pass that threw (filing.ts): every held row and every need stays, and every live
                // subset subscribes again with no number. At the end of the recovery, the holders that no live owner
                // has any more let go of their rows (a pass that threw while a subset ended), then the sweep runs.
                const detach = filing.attach({
                    restart(error, wait) {
                        kept = [...new Set([...kept, ...storedIds()])]
                        for (const subset of [...subsets.values()]) {
                            if (subset.failure !== null || subset.ended) {
                                continue
                            }
                            subset.recovering = error
                            wait(subset)
                            subset.unsubscribe()
                            // A window keeps the end of its first snapshot: its chain and the tie loads that it covers
                            // count on that range. Its `limit` would give a new end after inserts in its range.
                            const query = subset.end === null ? subset.query : { ...subset.query, end: subset.end }
                            subset.unsubscribe = connection.subscribe(address, query, subset.handlers)
                        }
                    },
                    awaitAnswers(wait) {
                        for (const subset of [...subsets.values()]) {
                            if (subset.failure === null && !subset.ended) {
                                wait(subset)
                            }
                        }
                    },
                    holders() {
                        return [...subsets.values()].map((subset) => ({
                            filer: subset.filer,
                            rows: held.heldBy(subset.owner).flatMap((id) => {
                                const row = storedRow(id)
                                return row === undefined ? [] : [row]
                            }),
                        }))
                    },
                    prune() {
                        const owners = new Set([...subsets.values()].map((subset) => subset.owner))
                        const dead = held.holders().filter((owner) => !owners.has(owner) && !filing.isHolder(owner))
                        if (dead.length > 0) {
                            void apply(() => dead.flatMap((owner) => held.release(owner)))
                        }
                    },
                    sweep,
                })

                // The one exit of a subset (its demand ends, or the sync run ends): it is ended, its server subscription
                // ends, and a recovery no longer waits for it. `detach()` settles the waits of the run as well.
                function retire(subset: Subset) {
                    subset.ended = true
                    subset.recovering = null
                    subset.unsubscribe()
                    subset.unsubscribe = () => {}
                    filing.recovered(subset)
                }

                // The subset's demand is over: its server subscription ends and its rows leave unless
                // another subset holds them. Runs once for each subset.
                function end(subset: Subset) {
                    if (subset.ended) {
                        return
                    }
                    if (subsets.get(subset.key) === subset) {
                        subsets.delete(subset.key)
                    }
                    leaveChain(subset)
                    retire(subset)
                    // A demand that ends before its first snapshot: core has stopped this acquisition and
                    // ignores its result, but its promise must settle, or `isLoadingSubset` stays true.
                    // The connection drops a late snapshot of the ended subscription, so no row is written.
                    if (!subset.established) {
                        subset.abandon()
                    }
                    // The subset's rows leave first, then the related rows that they needed (at the end of the pass),
                    // so that no row points for a moment to a related row that has left.
                    filing.pass(() => {
                        filing.receipt(apply(() => held.release(subset.owner)))
                        filing.release([...subset.filer.filings.values()].flat())
                    })
                    subset.filer.filings.clear()
                    // The demand for an ended subscription is gone: its failure leaves the collection's
                    // health. When no failure is left, the `failureReason` clears.
                    if (subset.failure) {
                        health.report(subset.failure, false)
                    }
                }

                // Gives back exactly the reference that the load of these options took. A second call,
                // and the options of a load that failed before it held a subset, do nothing.
                // Inside a store write or a pass (an app's change callback ends a subscription) the release runs after the
                // outermost of them (`Filing.whenIdle`), so no release runs in the steps of a pass; the reference leaves
                // the maps at once, so a load of the same options in the same callback takes a new one. A load needs no
                // such wait: it writes to no store (a key load needs its values in the pass that is open, and a sweep
                // that its pass asks for waits too).
                function unloadSubset(unloadOptions: LoadSubsetOptions) {
                    const load = keyLoads.get(unloadOptions)
                    if (load !== undefined) {
                        keyLoads.delete(unloadOptions)
                        filing.whenIdle(() => load.release())
                        return
                    }
                    const taken = acquisitions.get(unloadOptions)
                    if (!taken) {
                        return
                    }
                    acquisitions.delete(unloadOptions)
                    filing.whenIdle(() => {
                        for (const subset of taken) {
                            subset.refs -= 1
                            if (subset.refs <= 0) {
                                end(subset)
                            }
                        }
                    })
                }

                // A window of a chain ends: the chain loses it. The windows after it become a chain of their own, which
                // starts where the ended one ended, so each chain stays contiguous. An empty chain leaves its family.
                function leaveChain(subset: Subset) {
                    const chain = subset.chain
                    if (chain === null) return
                    subset.chain = null
                    const index = chain.segments.indexOf(subset)
                    if (index < 0) return
                    const later = chain.segments.slice(index + 1)
                    chain.segments = chain.segments.slice(0, index)
                    const family = chain.family
                    const next = later[0]
                    if (next !== undefined && subset.end !== null && subset.end !== 'open' && next.from !== null) {
                        const rest: Chain = { family, start: { expr: next.from, value: { value: subset.end.value } }, segments: later }
                        for (const segment of later) segment.chain = rest
                        family.chains.push(rest)
                    }
                    // The family stays (its `busy` orders the loads that wait); `cleanup` clears the families.
                    family.chains = family.chains.filter((candidate) => candidate.segments.length > 0)
                }

                markReady()
                // The loads of a reload come again after this function: the sweep waits for them, and for the key sets.
                if (kept.length > 0) {
                    queueMicrotask(sweep)
                }
                return {
                    loadSubset,
                    unloadSubset,
                    // Core calls no `unloadSubset` before a cleanup (also of `reload()`): the needs of every subset and
                    // every key load of this collection go to 0 here.
                    cleanup: () => {
                        running = false
                        detach()
                        health.stop()
                        if (links) {
                            links.cleaning = true
                        }
                        try {
                            for (const subset of subsets.values()) {
                                retire(subset)
                            }
                            filing.pass(() => {
                                for (const load of keyLoads.values()) {
                                    load.release()
                                }
                                filing.release([...subsets.values()].flatMap((subset) => [...subset.filer.filings.values()].flat()))
                            })
                        } finally {
                            for (const subset of subsets.values()) {
                                subset.filer.filings.clear()
                            }
                            subsets.clear()
                            acquisitions.clear()
                            families.clear()
                            keyLoads.clear()
                            held.clear()
                            written.clear()
                            writtenMaps.delete(collection)
                            if (links) {
                                links.running = null
                                // The key sets that filed rows here lost them: each asks the server again.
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
