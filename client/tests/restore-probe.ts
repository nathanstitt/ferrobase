// The overlay of spike S1 (2c spec section 5, fact 11, and section 9): a stored change shows as one TanStack DB
// transaction that is never committed. It stays in the state `pending`, so it shows the change and holds no sync
// transaction back (a transaction in the state `persisting` holds every sync transaction of its collections: facts
// file, S1.0). `@tanstack/offline-transactions` 1.2.1 restores its outbox with the same calls
// (`executor/TransactionExecutor.ts`, `restoreOptimisticState`; `OfflineExecutor.ts`, `cleanupRestorationTransaction`).
// A test tool: plan Task 15 moves it to client/src/restore.ts.
//
// The internals of TanStack DB that the overlay uses, each one pinned by a facts test: `Transaction.applyMutations`,
// `Transaction.completeWithoutCommit`, `Transaction.touchCollection`, `Transaction.rollback({ isSecondaryRollback })`,
// `collection._state.trackTransaction`, `collection._state.recomputeOptimisticState`, `TransactionScope`, and the order
// fields `Transaction.createdAt` and `Transaction.sequenceNumber`.

import { type Collection, createTransaction, type PendingMutation, type Transaction, TransactionScope } from '@tanstack/db'

/** One stored mutation: what a mutation handler got (`original`, `modified`, `changes`) for the row `key`. */
export interface ProbeMutation {
    type: 'insert' | 'update' | 'delete'
    key: string
    modified: Record<string, unknown>
    original: Record<string, unknown>
    changes: Record<string, unknown>
}

/** A stored mutation with the collection that shows it. */
export interface PlacedMutation extends ProbeMutation {
    collection: Collection
}

/**
 * Where the overlay sorts among the transactions of its collections (DB `Transaction.compareTo`: `createdAt`, then
 * `sequenceNumber`). `of`: the place of that transaction of the app (a live write). `order`: before every transaction
 * of this run, by the queue's order number (a restored entry). `scope: 'default'`: a transaction of the default scope
 * with its own place; only the test of the scope uses it.
 */
export type OverlayPlace = { of: { createdAt: Date; sequenceNumber: number } } | { order: number } | { scope: 'default' }

// The overlays have their own scope. A transaction that fails rolls back the `pending` transactions of ITS scope that
// share a row with it (DB `transactions.ts`, `rollbackConflictingTransactions`): it must not reach an overlay.
const overlayScope = new TransactionScope()
let overlays = 0

/** Shows `mutations` as one transaction that stays `pending` until `dropOverlay` or `refuseOverlay` ends it. */
export function showOverlay(mutations: readonly PlacedMutation[], place?: OverlayPlace): Transaction {
    const number = overlays
    overlays += 1
    const config = { autoCommit: false, mutationFn: () => Promise.resolve() }
    const where = place ?? { order: number }
    const transaction = 'scope' in where ? createTransaction(config) : overlayScope.createTransaction(config)
    if ('of' in where) {
        transaction.createdAt = where.of.createdAt
        transaction.sequenceNumber = where.of.sequenceNumber
    } else if ('order' in where) {
        transaction.createdAt = new Date(0)
        transaction.sequenceNumber = where.order
    }
    const pending: PendingMutation[] = mutations.map((mutation, index) => ({
        mutationId: `overlay-${number}-${index}`,
        type: mutation.type,
        key: mutation.key,
        // The form of `generateGlobalKey` (DB `collection/mutations.ts`): the collection's id, the type of the key, the key.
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
    for (const collection of new Set(mutations.map((mutation) => mutation.collection))) {
        if (collection._state.trackTransaction(transaction)) {
            collection._state.recomputeOptimisticState(true)
        }
    }
    return transaction
}

/** The server accepted the entry: the overlay goes and the synced rows show. Nothing when the overlay ended before. */
export function dropOverlay(transaction: Transaction): void {
    if (transaction.state !== 'pending') {
        return
    }
    transaction.completeWithoutCommit()
    transaction.touchCollection()
}

/** The server refused the entry: the overlay goes; no other transaction on its rows is rolled back with it. */
export function refuseOverlay(transaction: Transaction): void {
    if (transaction.state !== 'pending') {
        return
    }
    // The result is read through the state; this catch keeps the reject of `when('settled')` from being unhandled.
    transaction.when('settled').catch(() => {})
    transaction.rollback({ isSecondaryRollback: true })
}

/** Shows `mutations` on `collection` as one overlay; it ends as `settled` does: a resolve drops it, a reject refuses it. */
export function restoreProbe(collection: Collection, mutations: readonly ProbeMutation[], settled: Promise<void>): Transaction {
    const transaction = showOverlay(mutations.map((mutation) => ({ ...mutation, collection })))
    settled.then(
        () => dropOverlay(transaction),
        () => refuseOverlay(transaction)
    )
    return transaction
}
