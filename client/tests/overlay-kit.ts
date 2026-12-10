// Tools of the facts tests of TanStack DB alone (tests/hold-facts.test.ts, overlay-facts.test.ts,
// overlay-options-facts.test.ts): a collection whose sync the test drives by hand, with no adapter and no server. Also
// the overlay of the facts tests (`showOverlay`, `dropOverlay`, `refuseOverlay`, `restoreProbe`): small adapters over the
// overlay of the queue (client/src/restore.ts), and `testOverlay`, a copy of the first probe for the three facts that the
// queue's overlay cannot show (O5: an overlay of the default scope; O10 and S1.9a: an overlay with no subscription).

import { BasicIndex, type Collection, createCollection, createTransaction, type Transaction, TransactionScope } from '@tanstack/db'
import type { QueueLink } from '../src/connection.ts'
import { dropShown, type OverlayPlace, refuseShown, type ShownMutation, showQueued } from '../src/restore.ts'

/** One stored mutation: what a mutation handler got (`original`, `modified`, `changes`) for the row `key`. */
export type ProbeMutation = Omit<ShownMutation, 'collection'>

/** A stored mutation with the collection that shows it. */
export type PlacedMutation = ShownMutation

/** The place of a test overlay: a place of the queue's overlay, or a transaction of the default scope. */
export type TestPlace = OverlayPlace | { scope: 'default' }

let shownNow = 0
let placed = 0

// The link of the facts tests: no write goes through it; `shown()` counts the overlays that live.
const testLink: QueueLink = {
    write() {
        throw new Error('the facts tests send no write through the queue link')
    },
    restored: { list: () => [], subscribe: () => () => {} },
    shown() {
        shownNow += 1
        let ended = false
        return () => {
            if (!ended) {
                ended = true
                shownNow -= 1
            }
        }
    },
    track() {},
}

/** The overlays of `showOverlay` that live now. */
export const overlaysShown = () => shownNow

/** Shows `mutations` as one overlay of the queue (`showQueued`); with no place, below every transaction of the run, in the order of the calls. */
export function showOverlay(mutations: readonly PlacedMutation[], place?: OverlayPlace): Transaction {
    placed += 1
    return showQueued(testLink, mutations, place ?? { order: placed })
}

/** The server accepted the entry: `dropShown`. */
export const dropOverlay = (transaction: Transaction): void => dropShown(transaction)

/** The server refused the entry: `refuseShown`. */
export const refuseOverlay = (transaction: Transaction): void => refuseShown(transaction)

/** Shows `mutations` on `collection` as one overlay; it ends as `settled` does: a resolve drops it, a reject refuses it. */
export function restoreProbe(collection: Collection, mutations: readonly ProbeMutation[], settled: Promise<void>): Transaction {
    const transaction = showOverlay(mutations.map((mutation) => ({ ...mutation, collection })))
    settled.then(
        () => dropOverlay(transaction),
        () => refuseOverlay(transaction)
    )
    return transaction
}

// The scope of `testOverlay` with no `scope: 'default'`.
const testScope = new TransactionScope()

/**
 * The first probe of Task 1: an overlay with NO subscription of its collections, of its own scope or of the default
 * scope. Only O5 (the default scope), O10 and S1.9a (a collection with an overlay and no subscriber is cleaned up) use it.
 */
export function testOverlay(mutations: readonly PlacedMutation[], place: TestPlace): Transaction {
    placed += 1
    const config = { autoCommit: false, mutationFn: () => Promise.resolve() }
    const transaction = 'scope' in place ? createTransaction(config) : testScope.createTransaction(config)
    if ('of' in place) {
        transaction.createdAt = place.of.createdAt
        transaction.sequenceNumber = place.of.sequenceNumber
    } else if ('order' in place) {
        transaction.createdAt = new Date(0)
        transaction.sequenceNumber = place.order
    }
    const number = placed
    transaction.applyMutations(
        mutations.map((mutation, index) => ({
            mutationId: `test-overlay-${number}-${index}`,
            type: mutation.type,
            key: mutation.key,
            globalKey: `KEY::${JSON.stringify([mutation.collection.id, 'string', mutation.key])}`,
            original: mutation.original,
            modified: mutation.modified,
            changes: mutation.changes,
            metadata: undefined,
            syncMetadata: {},
            optimistic: true,
            createdAt: new Date(0),
            updatedAt: new Date(0),
            collection: mutation.collection,
        }))
    )
    for (const collection of new Set(mutations.map((mutation) => mutation.collection))) {
        if (collection._state.trackTransaction(transaction)) {
            collection._state.recomputeOptimisticState(true)
        }
    }
    return transaction
}

export interface Item {
    id: string
    title: string
    rank: number
    owner?: string
    _version?: number
}

/** The parts of a mutation that a handler of the test reads. */
export interface HandledMutation {
    type: 'insert' | 'update' | 'delete'
    key: unknown
    modified: object
    original: object
    changes: object
    collection: { id: string; _state: object }
}

/** The parts of the transaction that a handler of the test reads: its mutations, and its place in the order. */
export interface HandledTransaction {
    mutations: readonly HandledMutation[]
    createdAt: Date
    sequenceNumber: number
}

/** A mutation handler of the test. */
export type Handler = (context: { transaction: HandledTransaction }) => Promise<void>

/** What the sync function of the collection got; the test calls it. */
interface SyncApi {
    begin(): void
    write(message: { type: 'insert' | 'update'; value: Item } | { type: 'delete'; key: string }): void
    commit(): true | Promise<void>
    truncate(): void
}

function makeCollection(id: string, handler: Handler, gcTime: number | undefined, started: (api: SyncApi) => void) {
    return createCollection<Item, string>({
        id,
        getKey: (item) => item.id,
        startSync: true,
        // A join and an `orderBy` with `limit` read the collection through an index.
        autoIndex: 'eager',
        defaultIndexType: BasicIndex,
        ...(gcTime === undefined ? {} : { gcTime }),
        sync: {
            sync: (params) => {
                started({
                    begin: () => params.begin(),
                    write: (message) => params.write(message),
                    commit: () => {
                        const receipt = params.commit()
                        return receipt === true ? true : receipt.then(() => undefined)
                    },
                    truncate: () => params.truncate(),
                })
                params.markReady()
            },
        },
        onInsert: handler,
        onUpdate: handler,
        onDelete: handler,
    })
}

/** A collection of the probe. */
export type ItemCollection = ReturnType<typeof makeCollection>

export interface Probe {
    collection: ItemCollection
    /** One sync transaction: a row is an upsert, `{ delete }` is a delete. Gives the receipt of `commit()`: `true` when the rows are visible. */
    sync(changes: Array<Item | { delete: string }>): true | Promise<void>
    /** One sync transaction that replaces every synced row. */
    truncate(rows: Item[]): void
    /** The mutation functions that wait (the handler `'waits'`): one for each handler call, oldest first. */
    waits: Array<{ resolve(): void; reject(error: Error): void }>
}

let made = 0

export function probeCollection(name: string, options: { handler?: 'waits' | 'resolves' | Handler; gcTime?: number } = {}): Probe {
    const waits: Probe['waits'] = []
    const running: { api?: SyncApi } = {}
    // The ids that the test wrote and did not delete: a write of one of them is an update.
    const written = new Set<string>()
    const chosen = options.handler ?? 'waits'
    const handler: Handler = (context) => {
        if (typeof chosen === 'function') {
            return chosen(context)
        }
        if (chosen === 'resolves') {
            return Promise.resolve()
        }
        return new Promise<void>((resolve, reject) => {
            waits.push({ resolve, reject })
        })
    }
    made += 1
    const collection = makeCollection(`${name}-${made}`, handler, options.gcTime, (api) => {
        running.api = api
    })
    function api(): SyncApi {
        if (running.api === undefined) {
            throw new Error('the sync of the probe collection did not start')
        }
        return running.api
    }
    return {
        collection,
        waits,
        sync(changes) {
            const sync = api()
            sync.begin()
            for (const change of changes) {
                if ('delete' in change) {
                    sync.write({ type: 'delete', key: change.delete })
                    written.delete(change.delete)
                } else {
                    sync.write({ type: written.has(change.id) ? 'update' : 'insert', value: change })
                    written.add(change.id)
                }
            }
            return sync.commit()
        },
        truncate(rows) {
            const sync = api()
            sync.begin()
            sync.truncate()
            written.clear()
            for (const row of rows) {
                sync.write({ type: 'insert', value: row })
                written.add(row.id)
            }
            sync.commit()
        },
    }
}

export const item = (id: string, title = id, rank = 0): Item => ({ id, title, rank })

/** A promise that the test settles. */
export function deferred() {
    let resolve: () => void = () => {}
    let reject: (error: Error) => void = () => {}
    const promise = new Promise<void>((resolvePromise, rejectPromise) => {
        resolve = resolvePromise
        reject = rejectPromise
    })
    return { promise, resolve, reject }
}

// The one cast of the file: the overlay takes a collection as TanStack DB's general type.
function general(collection: { id: string; _state: object }): Collection {
    return collection as unknown as Collection
}

/** What the queue keeps of the mutations of a transaction (the handler's argument). */
export function stored(mutations: readonly HandledMutation[]): PlacedMutation[] {
    return mutations.map((mutation) => ({
        type: mutation.type,
        key: String(mutation.key),
        modified: { ...mutation.modified },
        original: { ...mutation.original },
        changes: { ...mutation.changes },
        collection: general(mutation.collection),
    }))
}

/**
 * An overlay of one mutation on `collection`, as a restored entry has it: the queue's overlay, or with `test` the
 * first probe (`testOverlay`, no subscription).
 */
export function overlayOf(
    collection: ItemCollection,
    mutation: { type: 'insert' | 'update' | 'delete'; modified: Item; original?: Item; changes?: Partial<Item> },
    place?: OverlayPlace,
    test = false
): Transaction {
    const placedMutation: PlacedMutation = {
        type: mutation.type,
        key: mutation.modified.id,
        modified: { ...mutation.modified },
        original: { ...(mutation.original ?? {}) },
        changes: { ...(mutation.changes ?? mutation.modified) },
        collection: general(collection),
    }
    return test ? testOverlay([placedMutation], place ?? { order: 0 }) : showOverlay([placedMutation], place)
}

/** Each title that the row `id` showed, in order, from its state at the call: the test reads it to see a flicker. */
export function record(collection: ItemCollection, id: string): string[] {
    const seen: string[] = []
    collection.subscribeChanges(
        (changes) => {
            for (const change of changes) {
                if (change.key === id) {
                    seen.push(`${change.type}:${change.value.title}`)
                }
            }
        },
        { includeInitialState: true }
    )
    return seen
}

/** `seen` with no entry that repeats the entry before it. */
export const distinct = (seen: readonly string[]) => seen.filter((entry, index) => entry !== seen[index - 1])

/** The row `id` has a pending write (TanStack DB's virtual property `$hasPendingWrites`). */
export function pendingWrite(collection: ItemCollection, id: string): boolean | undefined {
    return collection.get(id)?.$hasPendingWrites
}
