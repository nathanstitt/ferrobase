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
//    lt lte and or not`, and `inArray(field, [...])`, which is `Func { name: 'in', args: [PropRef,
//    Value] }` with the array as the Value's `value` (functions.ts, `inArray`, line 325). Every other
//    function, a comparison operand that is not a field or a literal, a nested path, a literal that
//    is not a string, number, boolean or null, and an `inArray` with more than 100 values or with a
//    list that is not a literal array fail with a FerrobaseError (code `unsupported_expression`) that
//    names it. A dropped part would show wrong rows, because the filter narrows what the server sends.

import type { CollectionConfig, IR, LoadSubsetOptions } from '@tanstack/db'
import type { Connection } from './connection.ts'
import { type Expr, FerrobaseError, type Row, type Scalar, type WriteOp } from './protocol.ts'
import type { CollectionHandle, CompiledCollection, InferInsert, InferRow } from './schema.ts'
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

function isScalar(value: unknown): value is Scalar {
    return value === null || ['string', 'number', 'boolean'].includes(typeof value)
}

function translateOperand(node: Expression, operator: string): Expr {
    if (node.type === 'ref') {
        if (node.path.length !== 1 || node.path[0] === undefined) {
            throw unsupported(`the nested path "${node.path.join('.')}"`)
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
        throw unsupported(`inArray with ${values.length} values (at most ${MAX_IN_VALUES})`)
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
        return { [node.name]: [translateOperand(first, node.name), translateOperand(second, node.name)] } as Expr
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
            return { not: translateNode(first) }
        case 'in':
            return translateIn(node.args)
        default:
            throw unsupported(`the operator "${node.name}"`)
    }
}

/** Translates the `where` of a TanStack DB load into a Ferrobase tree; no `where` is null. */
export function translateWhere(where: Expression | undefined): Expr | null {
    return where ? translateNode(where) : null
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
    refs: number
    unsubscribe: () => void
    ready: Promise<void>
    // The first snapshot has come: an error now ends rows that the app holds.
    established: boolean
    // The server ended the subscription after its first snapshot with this error; its rows stay until
    // the demand ends.
    failure: FerrobaseError | null
}

export interface FerrobaseCollectionOptions<C extends CollectionHandle> {
    connection: Connection
    /** The package that declares the collection, as its directory under `packages/`. Left out for a core collection, such as `users`. */
    package?: string
    /** A collection of the result of `defineSchema`, for example `schema.notes`. */
    collection: C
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
    const { connection, collection: handle } = options
    const address = options.package === undefined ? handle.name : `${options.package}/${handle.name}`
    const definition = handle.compiled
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
        onInsert: persist,
        onUpdate: persist,
        onDelete: persist,
        sync: {
            // An `update` frame carries the whole visible row: `full` makes TanStack DB replace the stored row
            // (its default, `partial`, merges), so a field that becomes hidden leaves the row.
            rowUpdateMode: 'full',
            sync: ({ begin, write, commit, markReady, reportError, reportHealthy }) => {
                const subsets = new Map<string, Subset>()
                const held = new SubsetRows()

                function apply(writes: CollectionWrite[]): Promise<void> {
                    if (writes.length === 0) {
                        return Promise.resolve()
                    }
                    begin()
                    for (const change of writes) {
                        if (change.type === 'delete') {
                            write({ type: 'delete', key: change.id })
                        } else {
                            write({ type: change.type, value: change.row as unknown as T })
                        }
                    }
                    return Promise.resolve(commit()).then(() => undefined)
                }

                function loadSubset(loadOptions: LoadSubsetOptions): Promise<void> {
                    const where = translateWhere(loadOptions.where)
                    const key = JSON.stringify(where)
                    const existing = subsets.get(key)
                    if (existing) {
                        existing.refs += 1
                        return existing.ready
                    }
                    let resolveReady: (receipt: Promise<void>) => void = () => {}
                    let rejectReady: (error: FerrobaseError) => void = () => {}
                    const ready = new Promise<void>((resolve, reject) => {
                        resolveReady = resolve
                        rejectReady = reject
                    })
                    const subset: Subset = { key, refs: 1, unsubscribe: () => {}, ready, established: false, failure: null }
                    subsets.set(key, subset)
                    subset.unsubscribe = connection.subscribe(address, where, {
                        // Also runs after a reconnect: a diff, so the list does not flash.
                        onSnapshot: (rows) => {
                            subset.established = true
                            resolveReady(apply(held.applySnapshot(key, rows)))
                        },
                        onInsert: (row) => void apply(held.applyInsert(key, row)),
                        onUpdate: (row) => void apply(held.applyUpdate(key, row)),
                        onDelete: (id) => void apply(held.applyDelete(key, id)),
                        onError: (error) => {
                            if (!subset.established) {
                                // A refusal of the first `sub`: the load rejects, and there are no rows.
                                subsets.delete(key)
                                void apply(held.release(key))
                                rejectReady(error)
                                return
                            }
                            // The server ended a subscription whose rows the app shows: nothing updates them
                            // any more. They stay (stale rows that are labelled are better than a false
                            // empty list), and the collection's health shows the error as a
                            // `failureReason`, which its live queries share. The status stays `ready`.
                            subset.failure = error
                            reportError(error)
                        },
                    })
                    return ready
                }

                function unloadSubset(unloadOptions: LoadSubsetOptions) {
                    const key = JSON.stringify(translateWhere(unloadOptions.where))
                    const subset = subsets.get(key)
                    if (!subset) {
                        return
                    }
                    subset.refs -= 1
                    if (subset.refs > 0) {
                        return
                    }
                    subsets.delete(key)
                    subset.unsubscribe()
                    void apply(held.release(key))
                    // The demand for an ended subscription is gone: its failure leaves the collection's
                    // health. When no failure is left, the `failureReason` clears.
                    if (subset.failure) {
                        reportHealthy(subset.failure)
                    }
                }

                markReady()
                return {
                    loadSubset,
                    unloadSubset,
                    cleanup: () => {
                        for (const subset of subsets.values()) {
                            subset.unsubscribe()
                        }
                        subsets.clear()
                        held.clear()
                    },
                }
            },
        },
    }
}
