// The overlay of the queue (sync 2c spec section 9, "How a change stays on the screen"): each entry with mutations
// shows as one TanStack DB transaction that is never committed. It stays in the state `pending`, so it shows the change
// and holds no sync transaction back (a transaction in the state `persisting` holds every sync transaction of its
// collections: facts file, S1.0). `@tanstack/offline-transactions` 1.2.1 restores its outbox with the same calls
// (`executor/TransactionExecutor.ts`, `restoreOptimisticState`; `OfflineExecutor.ts`, `cleanupRestorationTransaction`).
//
// This is the only module of client/src that reads `collection._state` for the overlay. The internals of TanStack DB
// that it uses, each one pinned by a facts test (facts file, "Internals of TanStack DB that the overlay uses"):
// `Transaction.applyMutations`, `Transaction.completeWithoutCommit`, `Transaction.touchCollection`,
// `Transaction.rollback({ isSecondaryRollback })`, `collection._state.trackTransaction`,
// `collection._state.recomputeOptimisticState`, `TransactionScope`, and the order fields `Transaction.createdAt` and
// `Transaction.sequenceNumber`.

import { type Transaction, TransactionScope } from '@tanstack/db'
import type { QueueLink, RestoredWrite } from './connection.ts'
import type { StoredMutation } from './queue-storage.ts'

/**
 * A TanStack DB collection of any row type: the type of the collection of a mutation that `Transaction.applyMutations`
 * takes. The general `Collection` takes no collection of another row type (its row type is in the parameters of its
 * functions), so the overlay uses this type.
 */
export type MutationCollection = Parameters<Transaction['applyMutations']>[0][number]['collection']

/** One stored mutation with the collection that shows it. */
export interface ShownMutation {
    type: 'insert' | 'update' | 'delete'
    key: string
    modified: Record<string, unknown>
    original: Record<string, unknown>
    changes: Record<string, unknown>
    collection: MutationCollection
}

/**
 * Where the overlay sorts among the transactions of its collections (DB `Transaction.compareTo`: `createdAt`, then
 * `sequenceNumber`). `of`: the place of that transaction of the app (a live write). `order`: before every transaction
 * of this run, by the entry's number (a restored entry).
 */
export type OverlayPlace = { of: { createdAt: Date; sequenceNumber: number } } | { order: number }

// The overlays have their own scope. A transaction that fails rolls back the `pending` transactions of ITS scope that
// share a row with it (DB `transactions.ts`, `rollbackConflictingTransactions`): a failed write of the app must not
// remove the change of an entry that still waits (facts O5, S1.7).
const overlayScope = new TransactionScope()
let overlays = 0

// The end of each overlay that lives: it ends the subscriptions of the overlay and its count in `link.shown()`.
const endings = new WeakMap<Transaction, () => void>()

/**
 * Shows `mutations` as one overlay: a transaction of the module's own `TransactionScope` that is never committed. It
 * holds one subscription of each collection of the mutations until it ends, and it counts in `link.shown()` until it ends.
 */
export function showQueued(link: QueueLink, mutations: readonly ShownMutation[], place: OverlayPlace): Transaction {
    const number = overlays
    overlays += 1
    const transaction = overlayScope.createTransaction({ autoCommit: false, mutationFn: () => Promise.resolve() })
    if ('of' in place) {
        transaction.createdAt = place.of.createdAt
        transaction.sequenceNumber = place.of.sequenceNumber
    } else {
        // No clock is read: a restored entry sorts below every transaction of this run, by its number.
        transaction.createdAt = new Date(0)
        transaction.sequenceNumber = place.order
    }
    const pending = mutations.map((mutation, index) => ({
        mutationId: `queued-${number}-${index}`,
        type: mutation.type,
        key: mutation.key,
        // The form of `generateGlobalKey` (DB `collection/mutations.ts`; fact S1.10): the collection's id, the type of
        // the key, the key.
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
    transaction.applyMutations(pending)
    const collections = [...new Set(mutations.map((mutation) => mutation.collection))]
    for (const collection of collections) {
        if (collection._state.trackTransaction(transaction)) {
            collection._state.recomputeOptimisticState(true)
        }
    }
    // TanStack DB cleans up a collection with no subscriber, and the overlay with it (facts S1.9, O10): the overlay
    // keeps one subscription of each of its collections.
    const holds = collections.map((collection) => collection.subscribeChanges(() => {}, { includeInitialState: false }))
    const unshown = link.shown()
    endings.set(transaction, () => {
        for (const hold of holds) hold.unsubscribe()
        unshown()
    })
    return transaction
}

// Ends the subscriptions and the count of an overlay, one time. True when the overlay was still live.
function end(transaction: Transaction): boolean {
    const ending = endings.get(transaction)
    if (ending === undefined) {
        return false
    }
    endings.delete(transaction)
    ending()
    return true
}

/** The server accepted the entry: `completeWithoutCommit()`, `touchCollection()`; the subscriptions and the count end. Nothing for an overlay that ended. */
export function dropShown(transaction: Transaction): void {
    if (transaction.state === 'pending') {
        transaction.completeWithoutCommit()
        transaction.touchCollection()
    }
    end(transaction)
}

/** A refusal, a discard, a close: `rollback({ isSecondaryRollback: true })`; the subscriptions and the count end. Nothing for an overlay that ended. */
export function refuseShown(transaction: Transaction): void {
    if (transaction.state === 'pending') {
        // A secondary rollback touches no other transaction on the same rows (facts O2, T3).
        transaction.rollback({ isSecondaryRollback: true })
    }
    end(transaction)
}

/**
 * Shows each restored write of the connection on the registered collections, now and when a collection registers later
 * (spec section 9, "Start", step 3). One overlay for each write and collection, at the place `order` of the write's
 * number; it ends as the write's `settled` does. A write with no mutation shows nothing. When an address registers again
 * (a module hot reload made its collection again), the overlays of that address leave the old collection and show on
 * the new one.
 */
export function createRestorer(link: QueueLink, target: (address: string) => MutationCollection | undefined): { registered(address: string): void; stop(): void } {
    // The writes seen: a write is in `list()` and comes from `subscribe` when it was announced after the restorer started.
    const seen = new WeakSet<RestoredWrite>()
    // The mutations of each address with no registered collection yet, with their write.
    const waiting = new Map<string, Map<RestoredWrite, StoredMutation[]>>()
    // The overlays that live, by address: their write, mutations and collection, so that a new registration moves them.
    const shown = new Map<string, Map<RestoredWrite, { mutations: StoredMutation[]; overlay: Transaction; collection: MutationCollection }>>()

    function show(write: RestoredWrite, address: string, mutations: StoredMutation[], collection: MutationCollection) {
        const overlay = showQueued(
            link,
            mutations.map((mutation) => ({ ...mutation, collection })),
            { order: write.n }
        )
        endWith(overlay, write.settled)
        const live = shown.get(address) ?? new Map()
        live.set(write, { mutations, overlay, collection })
        shown.set(address, live)
        const forget = () => {
            if (live.get(write)?.overlay === overlay) live.delete(write)
        }
        write.settled.then(forget, forget)
    }

    function restore(write: RestoredWrite) {
        if (seen.has(write)) {
            return
        }
        seen.add(write)
        const byAddress = new Map<string, StoredMutation[]>()
        for (const mutation of write.mutations) {
            byAddress.set(mutation.collection, [...(byAddress.get(mutation.collection) ?? []), mutation])
        }
        for (const [address, mutations] of byAddress) {
            const collection = target(address)
            if (collection !== undefined) {
                show(write, address, mutations, collection)
                continue
            }
            const writes = waiting.get(address) ?? new Map<RestoredWrite, StoredMutation[]>()
            writes.set(write, mutations)
            waiting.set(address, writes)
            // A write that settles before its collection registers is never shown.
            const forget = () => {
                writes.delete(write)
                if (writes.size === 0 && waiting.get(address) === writes) waiting.delete(address)
            }
            write.settled.then(forget, forget)
        }
    }

    for (const write of link.restored.list()) restore(write)
    const unsubscribe = link.restored.subscribe(restore)
    return {
        registered(address) {
            const collection = target(address)
            if (collection === undefined) {
                return
            }
            // A new collection of an address that showed overlays: each leaves the old collection (a secondary rollback,
            // which touches nothing else) and shows on the new one.
            for (const [write, live] of [...(shown.get(address) ?? new Map())]) {
                if (live.collection === collection) continue
                refuseShown(live.overlay)
                show(write, address, live.mutations, collection)
            }
            const writes = waiting.get(address)
            if (writes === undefined) {
                return
            }
            waiting.delete(address)
            for (const [write, mutations] of writes) show(write, address, mutations, collection)
        },
        stop() {
            unsubscribe()
            waiting.clear()
        },
    }
}

/** Ends the overlay as `answered` settles: a resolve drops it, a reject refuses it. */
export function endWith(transaction: Transaction, answered: Promise<void>): void {
    answered.then(
        () => dropShown(transaction),
        () => refuseShown(transaction)
    )
}
