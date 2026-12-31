// A live aggregate as a read-only TanStack DB collection (spec section 8.8).
//
// TanStack DB (@tanstack/db 1.0.0-rc.1.6) facts that this file depends on; each is proved by
// tests/aggregate-facts.test.ts (facts A-b and A-d, spec section 13):
//
// 1. A collection with no `onInsert`, `onUpdate` and `onDelete` throws `MissingInsertHandlerError`,
//    `MissingUpdateHandlerError` and `MissingDeleteHandlerError` on a write. So an aggregate collection is read-only
//    with no code of ours.
// 2. An eager collection (`syncMode: 'eager'`) stays `loading` until `markReady()`; its `preload()` waits for it. This file
//    calls `markReady()` after the first `aggSnapshot` is committed to the store.
// 3. `fail(error)` before the first ready puts the collection in status `error` (and `preload()` rejects with the error).
//    This file calls it for a refusal of the first `agg`. `reportError(error)` THROWS before the first ready; after it, it sets
//    `health.failureReason` and keeps the status `ready` and the rows. This file calls it only after the first ready.
// 4. A synced commit applies in one transaction: a subscriber sees one batch of changes. An `insert` for a key that the store
//    holds throws, and an `update` for a key that it lacks does too, so this file keeps the keys that it wrote and picks
//    `insert`, `update` or `delete` for each key (the diff). `rowUpdateMode: 'full'` replaces a stored row.

import type { CollectionConfig } from '@tanstack/db'
import type { Connection } from './connection.ts'
import { type AggregateGroup, FerrobaseError, type Measure, type Scalar } from './protocol.ts'
import {
    type CollectionHandle,
    compileFilter,
    type FieldsOf,
    type InferRow,
    type KindOf,
    type ReadRulesOf,
    type RowRefs,
    type SentFieldsOf,
    type FilterExpr,
    type ValueOf,
} from './schema.ts'

type Simplify<T> = { [K in keyof T]: T[K] } & {}

/** The names of the declared fields of a collection (not `id`), but a derived field: no user reads one. */
type FieldName<C extends CollectionHandle> = Extract<keyof SentFieldsOf<C>, string>

/** The fields that a user can aggregate in principle: `id` and each field with no read rule that is not derived. */
type OpenField<C extends CollectionHandle> = Exclude<FieldName<C>, ReadRulesOf<C>>

/** The fields of `OpenField` whose kind is not json, whose value type passes `Test`. */
type FieldsWhere<C extends CollectionHandle, Value> = {
    [K in OpenField<C>]: KindOf<FieldsOf<C>[K]> extends 'json' ? never : ValueOf<FieldsOf<C>[K]> extends Value ? K : never
}[OpenField<C>]

/**
 * A field that a group can use: `id`, or a field with no read rule that is not a json field, and not a field named
 * `key` (a row of an aggregate has a `key` of its own; the server refuses it too). The server refuses a `real` field
 * here (`invalid_aggregate`); the types cannot tell a real field from an int field.
 */
export type GroupField<C extends CollectionHandle> = Exclude<'id' | FieldsWhere<C, unknown>, 'key'>

/** A field that a measure can name: `id`, or a field with no read rule that is not a json field (also one named `key`). */
type MeasureField<C extends CollectionHandle> = 'id' | FieldsWhere<C, unknown>

/** True for a list of measures of which one has the name `key` exactly (a name of type `string` is not one). */
type HasKeyName<M> = M extends readonly (infer X)[] ? (X extends { readonly as: infer A } ? (A extends 'key' ? true : never) : never) : never

/** What the `measures` of the options also must be: nothing more, unless a measure is named `key`; then a type that no list fits. */
type NoMeasureNamedKey<M> = [HasKeyName<M>] extends [never] ? unknown : { readonly 'a measure cannot be named key': never }

/**
 * The `groupBy` of an aggregate: no field, one, or two (the server's `MAX_GROUP_FIELDS`). A tuple, so that a third
 * field is a compile error.
 */
export type GroupFieldList<C extends CollectionHandle> = readonly [] | readonly [GroupField<C>] | readonly [GroupField<C>, GroupField<C>]

/**
 * A measure of an aggregate, as the types know the rules of spec section 8.2: `count` takes no field or any
 * field; `sum` and `avg` take a field whose value is a number (the server refuses a date field, which has the type of an
 * int); `min` and `max` take `id` or any field that is not json. A field with a read rule is never allowed.
 */
export type MeasureOf<C extends CollectionHandle> =
    | { readonly fn: 'count'; readonly field?: MeasureField<C>; readonly as: string }
    | { readonly fn: 'sum' | 'avg'; readonly field: FieldsWhere<C, number>; readonly as: string }
    | { readonly fn: 'min' | 'max'; readonly field: MeasureField<C>; readonly as: string }

/** The value of one measure in a row: `count` is a number, `sum` and `avg` are number or null, `min` and `max` the type of the field or null. */
type MeasureValue<C extends CollectionHandle, X> = X extends { readonly fn: 'count' }
    ? number
    : X extends { readonly fn: 'sum' | 'avg' }
      ? number | null
      : X extends { readonly fn: 'min' | 'max'; readonly field: infer F }
        ? InferRow<C>[F & keyof InferRow<C>] | null
        : never

/**
 * The row of an aggregate collection: `key` (the JSON text of the group's values, the collection's key), each group
 * field with the type that it has in the row of the collection (`null` included for a field that can hold null), and
 * each measure under its `as` name.
 */
export type AggregateRow<C extends CollectionHandle, G extends readonly GroupField<C>[], M extends readonly MeasureOf<C>[]> = Simplify<
    { key: string } & { [K in G[number]]: InferRow<C>[K & keyof InferRow<C>] } & { [X in M[number] as X['as']]: MeasureValue<C, X> }
>

/** The options of `ferrobaseAggregate`. The types of `groupBy` and `measures` give the type of the rows. */
export interface FerrobaseAggregateOptions<C extends CollectionHandle, G extends GroupFieldList<C>, M extends readonly [MeasureOf<C>, ...MeasureOf<C>[]]> {
    connection: Connection
    /** The package that declares the collection, as its directory under `packages/`. Left out for a core collection. */
    package?: string
    /** A collection of the result of `defineSchema`, for example `schema.notes`. */
    collection: C
    /**
     * The filter of the aggregate, written with the filter builder of `@ferrobase/client/schema` over the typed row of the
     * collection. `user`, `session` and `exists` are refused at once with `unsupported_expression`; `session` is also a
     * type error.
     */
    where?: (row: RowRefs<C>) => FilterExpr
    /** At most two fields. Left out: one group, with the key `[]`. */
    groupBy?: G
    /** One to eight measures, each with a name of its own (`as`) that is not `key` and not a group field. */
    measures: M & NoMeasureNamedKey<M>
}

/** The key of a group: the JSON text of its values, which keeps a text, a number, a bool and null apart (`["a,b"]`, `[1]`, `["1"]`, `[null]`). */
function keyOf(values: readonly Scalar[]): string {
    return JSON.stringify(values)
}

type AggregateRowValue = Record<string, Scalar>

function sameRow(a: AggregateRowValue, b: AggregateRowValue): boolean {
    const names = Object.keys(a)
    return names.length === Object.keys(b).length && names.every((name) => Object.hasOwn(b, name) && a[name] === b[name])
}

// The codes of a connection that is closed by the app (`offline`) or stopped for good: the connection reports these.
const CLOSED_CODES: ReadonlySet<string> = new Set(['offline', 'closed', 'unsupported_protocol', 'invalid_url'])

/**
 * The options of a read-only TanStack DB collection with one row for each group of a live aggregate:
 * `createCollection(ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }] }))`.
 *
 * The collection is eager: its sync sends `agg`, calls `markReady()` after the first `aggSnapshot`, and sends `unsub` when
 * TanStack DB cleans the collection up (after the last user, once its `gcTime` has passed). After a reconnect the
 * connection sends the `agg` again and the new snapshot replaces the groups in one transaction (a group that the snapshot
 * lacks leaves, the others are written only when they changed), so the collection is never empty in between. A refusal of
 * the first `agg` makes the status `error`; an error for the live aggregate goes to `health.failureReason`, the groups
 * stay (stale), and the aggregate is not asked for again by itself. To recover, the app calls `await collection.cleanup()`
 * and then `collection.preload()` (TanStack DB 1.0.0-rc.1.6): the sync starts again with a new `agg`, the new snapshot
 * gives the current groups, and `health.failureReason` is clear.
 * A frame that the store does not take after the first ready makes the aggregate start again with a fresh snapshot (the
 * error is reported once); a second failure in a row stops it, with the error in `health.failureReason`.
 *
 * Throws a `FerrobaseError` (`unsupported_expression`, `invalid_expression`) when `where` cannot be sent, and
 * (`invalid_aggregate`) when a group field or a measure is named `key`. The server checks the rest (spec section 8.2)
 * and refuses with `invalid_aggregate`.
 */
export function ferrobaseAggregate<
    C extends CollectionHandle,
    const G extends GroupFieldList<C> = readonly [],
    const M extends readonly [MeasureOf<C>, ...MeasureOf<C>[]] = never,
>(options: FerrobaseAggregateOptions<C, G, M>): CollectionConfig<AggregateRow<C, G, M>, string> {
    const { connection, collection: handle } = options
    const address = options.package === undefined ? handle.name : `${options.package}/${handle.name}`
    const where = options.where === undefined ? null : compileFilter(handle, options.where)
    const groupBy: string[] = [...(options.groupBy ?? [])]
    // A row of an aggregate has a `key` of its own, which a group field or a measure of that name would overwrite.
    // The types refuse both; this refuses them for a caller that defeats the types, before anything is sent.
    if (groupBy.includes('key')) {
        throw new FerrobaseError('invalid_aggregate', 'The field "key" cannot group rows: a row of an aggregate has a key of its own')
    }
    if (options.measures.some((measure) => measure.as === 'key')) {
        throw new FerrobaseError('invalid_aggregate', 'A measure cannot be named "key": a row of an aggregate has a key of its own')
    }
    const measures: Measure[] = options.measures.map((measure) => (measure.field === undefined ? { fn: measure.fn, as: measure.as } : { fn: measure.fn, field: measure.field, as: measure.as }))
    type T = AggregateRow<C, G, M>

    // The row of a group: its key, its group fields and its measures. A group that does not fit the request is not one of this aggregate.
    function rowOf(group: AggregateGroup): AggregateRowValue {
        if (group.key.length !== groupBy.length) {
            throw new FerrobaseError('invalid_message', `The server sent a group with ${group.key.length} key values for an aggregate with ${groupBy.length} group fields`)
        }
        const row: AggregateRowValue = { key: keyOf(group.key) }
        groupBy.forEach((field, index) => {
            row[field] = group.key[index] ?? null
        })
        for (const measure of measures) {
            const value = Object.hasOwn(group.values, measure.as) ? group.values[measure.as] : undefined
            if (value === undefined) {
                throw new FerrobaseError('invalid_message', `The server sent a group with no value for the measure "${measure.as}"`)
            }
            row[measure.as] = value
        }
        return row
    }

    return {
        getKey: (row) => row.key,
        syncMode: 'eager',
        sync: {
            // A stored row is replaced as a whole by the new one.
            rowUpdateMode: 'full',
            sync: ({ begin, write, commit, markReady, reportError, fail }) => {
                // The rows that this sync wrote to the store, by key.
                let held = new Map<string, AggregateRowValue>()
                // The first snapshot is in the store and `markReady()` was called; or `fail()` was called.
                let isReady = false
                let failed = false

                // Brings the store from `held` to `next` in ONE transaction: delete the keys that `next` lacks, insert
                // the new ones, update the ones whose row changed, and leave the others alone, so that a subscriber sees
                // the real differences only. When a write throws, the transaction is dropped and `held` stays as it was.
                function replace(next: Map<string, AggregateRowValue>) {
                    const deletes = [...held.keys()].filter((key) => !next.has(key))
                    const changes = [...next].filter(([key, row]) => {
                        const old = held.get(key)
                        return old === undefined || !sameRow(old, row)
                    })
                    if (deletes.length > 0 || changes.length > 0) {
                        begin()
                        try {
                            for (const key of deletes) {
                                write({ type: 'delete', key })
                            }
                            for (const [key, row] of changes) {
                                write({ type: held.has(key) ? 'update' : 'insert', value: row as unknown as T })
                            }
                        } catch (error) {
                            const abandon = new AbortController()
                            abandon.abort()
                            void Promise.resolve(commit(abandon.signal)).catch(() => undefined)
                            throw error
                        }
                        commit()
                    }
                    held = next
                }

                function problem(cause: unknown): FerrobaseError {
                    if (cause instanceof FerrobaseError) {
                        return cause
                    }
                    const detail = cause instanceof Error ? cause.message : String(cause)
                    return new FerrobaseError('handler_failed', `The collection did not take the groups of the aggregate: ${detail}`)
                }

                // The aggregate on the connection: `start` asks the server for it (a new `agg`), `stop` ends it (`unsub`).
                let end: (() => void) | null = null
                // A fresh snapshot was asked for after a handler failure; cleared when a snapshot applies.
                let refreshing = false
                const query = { where, groupBy, measures }
                // The connection calls `onError` only after `connection.aggregate` returns (never inside a call of the
                // caller), so `start` always gets its handle first.
                function start() {
                    end = connection.aggregate(address, query, handlers)
                }
                function stop() {
                    const ending = end
                    end = null
                    ending?.()
                }

                // A frame of an established aggregate that the store did not take: the store keeps its rows (the
                // transaction was dropped, and `held` with it), but the server's next `aggChange` would build on the
                // groups that it sent and the store never took. So the aggregate starts again: the old one ends, a new
                // `agg` gets a fresh snapshot, which `replace` applies as a diff from the rows of the store. The error
                // is reported once, by the connection (`handler_failed`). When the fresh snapshot fails too, the
                // aggregate stops for good: the error goes to `health.failureReason`, and the app recovers with
                // `cleanup()` and `preload()`.
                function afterFailure(cause: unknown) {
                    stop()
                    if (refreshing) {
                        failed = true
                        reportError(problem(cause))
                        return
                    }
                    refreshing = true
                    start()
                    throw cause
                }

                const handlers = {
                    // The first snapshot, and the snapshot after each reconnect: they replace the groups.
                    onSnapshot: (groups: AggregateGroup[]) => {
                        if (failed) {
                            return
                        }
                        try {
                            replace(new Map(groups.map((group) => [keyOf(group.key), rowOf(group)])))
                        } catch (cause) {
                            if (isReady) {
                                afterFailure(cause)
                                return
                            }
                            // The first snapshot does not fit: the collection fails, and the aggregate ends on the server
                            // too, so that it holds no place there and is not sent again after a reconnect.
                            failed = true
                            stop()
                            fail(problem(cause))
                            return
                        }
                        refreshing = false
                        if (!isReady) {
                            isReady = true
                            markReady()
                        }
                    },
                    onChange: (upserts: AggregateGroup[], deletes: Scalar[][]) => {
                        if (failed) {
                            return
                        }
                        try {
                            const next = new Map(held)
                            for (const key of deletes) {
                                next.delete(keyOf(key))
                            }
                            for (const group of upserts) {
                                next.set(keyOf(group.key), rowOf(group))
                            }
                            replace(next)
                        } catch (cause) {
                            afterFailure(cause)
                        }
                    },
                    onError: (error: FerrobaseError) => {
                        end = null
                        if (refreshing) {
                            // The refresh after a failure was refused: the aggregate is over, with stale numbers, and
                            // its health shows why. A connection that is closed (`offline`) or stopped for good
                            // reports its own error: one report of that is enough.
                            failed = true
                            if (!CLOSED_CODES.has(error.code)) {
                                reportError(error)
                            }
                            return
                        }
                        if (!isReady && !failed && error.code === 'closed') {
                            // The app closed the connection: the collection is ready with no groups and no error. A
                            // failed first load fails its live queries, and TanStack DB logs each one as an error.
                            failed = true
                            isReady = true
                            markReady()
                            return
                        }
                        if (isReady) {
                            // The server ended the aggregate after its snapshot: nothing updates the groups any more.
                            // They stay (labelled stale numbers are better than none), and the collection's health
                            // shows the error. The status stays `ready`.
                            reportError(error)
                        } else if (!failed) {
                            // A refusal of the first `agg`: the collection has no groups and never will.
                            failed = true
                            fail(error)
                        }
                    },
                }
                start()

                return {
                    cleanup: () => {
                        stop()
                        held = new Map()
                    },
                }
            },
        },
    }
}
