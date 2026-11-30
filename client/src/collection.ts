// TanStack DB (@tanstack/db 0.15.2) answers, read before writing this file.
// Sources: the guide https://tanstack.com/db/latest/docs/guides/collection-options-creator (the
// package ships its text as node_modules/@tanstack/db/skills/db-core/custom-adapter/SKILL.md),
// https://tanstack.com/db/latest/docs/reference/type-aliases/LoadSubsetOptions (its text is the
// `LoadSubsetOptions` type in node_modules/@tanstack/db/dist/esm/types.d.ts, lines 196-300), and a
// probe run that printed what `loadSubset` receives from a live query.
//
// 1. What does `sync` receive, and which calls put rows in the collection?
//    `sync({ collection, begin, write, commit, markReady, markError, truncate, ... })`
//    (types.d.ts `SyncConfig.sync`). Rows enter only through `begin()`, then `write({ type, key?,
//    value })` for each row, then `commit()`. `commit()` returns `true` or a receipt promise that
//    resolves when the rows are visible. `markReady()` must be called, or live queries never resolve.
//    `sync` returns `{ cleanup, loadSubset, unloadSubset }`. An `insert` for a key that the synced
//    data holds with a different value throws `DuplicateKeySyncError`, so the adapter writes an
//    `update` for a key it already holds (custom-adapter SKILL.md, "Common Mistakes").
//
// 2. What does `loadSubset` receive, and when must its promise resolve?
//    One `LoadSubsetOptions`: `where`, `orderBy`, `limit`, `offset`, `cursor`, `signal`,
//    `subscription` (types.d.ts). It returns `true` or a `Promise<void>` that resolves when the rows
//    of that subset are written and committed (LoadSubsetFn doc). Core calls `unloadSubset(options)`
//    with the same options when the demand ends, and calls `loadSubset` again with the same options
//    for a refetch; the old acquisition is released after the new one returns.
//
// 3. How does a mutation handler report failure so that the optimistic change is reverted?
//    `onInsert` / `onUpdate` / `onDelete` receive `{ transaction, collection }`. A throw (a rejected
//    promise) reverts the optimistic state ("This will cause the transaction to rollback",
//    types.d.ts, `onInsert` doc). The handler must not resolve before the server's change is in the
//    sync stream (custom-adapter SKILL.md, "Managing optimistic state duration"); this is why
//    `connection.write` settles on a `commit` sequence number.
//
// 4. How is a `where` expression shaped, and which operators does the slice translate?
//    A tree of `IR.BasicExpression`: `PropRef { type: 'ref', path }`, `Value { type: 'val', value }`,
//    `Func { type: 'func', name, args }` (node_modules/@tanstack/db/dist/esm/query/ir.d.ts). The
//    probe shows `path` is `['private']` for `note.private`, with no alias. The operators of the
//    builder are `eq gt gte lt lte in like ilike and or not isNull isUndefined upper lower length
//    concat add subtract multiply divide coalesce caseWhen` (query/builder/functions.js,
//    `operators`); there is no `ne` (it is `not(eq(..))`). The slice translates `eq gt gte lt lte
//    and or not`. Every other function, a comparison operand that is not a field or a literal, a
//    nested path and a literal that is not a string, number, boolean or null fail with a
//    FerrobaseError (code `unsupported_expression`) that names it. A dropped part would show wrong
//    rows, because the filter narrows what the server sends.

import type { CollectionConfig, IR, LoadSubsetOptions } from '@tanstack/db'
import type { Connection } from './connection.ts'
import { type Expr, FerrobaseError, type Row, type Scalar, type WriteOp } from './protocol.ts'

type Expression = IR.BasicExpression

const COMPARISONS = ['eq', 'gt', 'gte', 'lt', 'lte'] as const
type Comparison = (typeof COMPARISONS)[number]

function unsupported(what: string): FerrobaseError {
    return new FerrobaseError('unsupported_expression', `A where filter cannot use ${what}; Ferrobase filters allow field and literal comparisons (eq, gt, gte, lt, lte) combined with and, or, not`)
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

// The collection's schema (server side) guarantees that a row holds only scalars.
function asRow(value: object): Row {
    return value as Row
}

function toWriteOps(collection: string, mutations: readonly MutationLike[]): WriteOp[] {
    return mutations.map((mutation): WriteOp => {
        const id = String(mutation.key)
        switch (mutation.type) {
            case 'insert':
                return { op: 'insert', collection, row: asRow(mutation.modified) }
            case 'update':
                return { op: 'update', collection, id, set: asRow(mutation.changes) }
            case 'delete':
                return { op: 'delete', collection, id }
        }
    })
}

interface Subset {
    key: string
    refs: number
    rowIds: Set<string>
    unsubscribe: () => void
    ready: Promise<void>
}

export interface FerrobaseCollectionOptions {
    connection: Connection
    collection: string
}

export function ferrobaseCollection<T extends { id: string }>(
    options: FerrobaseCollectionOptions
): CollectionConfig<T, string> {
    const { connection, collection: collectionName } = options

    function persist({ transaction }: { transaction: { mutations: readonly MutationLike[] } }): Promise<void> {
        return connection.write(toWriteOps(collectionName, transaction.mutations))
    }

    return {
        getKey: (row) => row.id,
        syncMode: 'on-demand',
        onInsert: persist,
        onUpdate: persist,
        onDelete: persist,
        sync: {
            rowUpdateMode: 'full',
            sync: ({ begin, write, commit, markReady }) => {
                const subsets = new Map<string, Subset>()
                // Which subsets hold a row. A row stays in the collection while one holds it.
                const owners = new Map<string, Set<string>>()

                function upsert(subset: Subset, row: Row) {
                    const id = String(row.id)
                    const value = row as unknown as T
                    write({ type: owners.has(id) ? 'update' : 'insert', value })
                    const holders = owners.get(id) ?? new Set<string>()
                    holders.add(subset.key)
                    owners.set(id, holders)
                    subset.rowIds.add(id)
                }

                function release(subset: Subset, id: string) {
                    subset.rowIds.delete(id)
                    const holders = owners.get(id)
                    holders?.delete(subset.key)
                    if (holders && holders.size === 0) {
                        owners.delete(id)
                        write({ type: 'delete', key: id })
                    }
                }

                function apply(change: () => void): Promise<void> {
                    begin()
                    change()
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
                    const subset: Subset = { key, refs: 1, rowIds: new Set(), unsubscribe: () => {}, ready }
                    subsets.set(key, subset)
                    subset.unsubscribe = connection.subscribe(collectionName, where, {
                        onSnapshot: (rows) => {
                            // Also runs after a reconnect: a diff, so the list does not flash.
                            const incoming = new Set(rows.map((row) => String(row.id)))
                            resolveReady(
                                apply(() => {
                                    for (const row of rows) {
                                        upsert(subset, row)
                                    }
                                    for (const id of [...subset.rowIds]) {
                                        if (!incoming.has(id)) {
                                            release(subset, id)
                                        }
                                    }
                                })
                            )
                        },
                        onInsert: (row) => void apply(() => upsert(subset, row)),
                        onUpdate: (row) => void apply(() => upsert(subset, row)),
                        onDelete: (id) => void apply(() => release(subset, id)),
                        onError: (error) => {
                            subsets.delete(key)
                            rejectReady(error)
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
                    void apply(() => {
                        for (const id of [...subset.rowIds]) {
                            release(subset, id)
                        }
                    })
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
                        owners.clear()
                    },
                }
            },
        },
    }
}
