// The restore of spike S1 (2c spec section 5, fact 11): a stored change shows again as one TanStack DB transaction in
// the state `persisting`, with the calls that `@tanstack/offline-transactions` uses to restore its outbox. A test tool:
// plan Task 15 moves it to client/src/restore.ts.

import { type Collection, createTransaction, type PendingMutation, type Transaction } from '@tanstack/db'

/** One stored mutation: what a mutation handler got (`original`, `modified`, `changes`) for the row `key`. */
export interface ProbeMutation {
    type: 'insert' | 'update' | 'delete'
    key: string
    modified: Record<string, unknown>
    original: Record<string, unknown>
    changes: Record<string, unknown>
}

/** Shows `mutations` on `collection` as one transaction in the state `persisting`; it settles as `settled` does. */
export function restoreProbe(collection: Collection, mutations: readonly ProbeMutation[], settled: Promise<void>): Transaction {
    const transaction = createTransaction({ autoCommit: false, mutationFn: () => settled })
    const pending: PendingMutation[] = mutations.map((mutation, index) => ({
        mutationId: `probe-${index}`,
        type: mutation.type,
        key: mutation.key,
        // The form of `generateGlobalKey` (DB `collection/mutations.ts`): the collection's id, the type of the key, the key.
        globalKey: `KEY::${JSON.stringify([collection.id, 'string', mutation.key])}`,
        original: mutation.original,
        modified: mutation.modified,
        changes: mutation.changes,
        metadata: undefined,
        syncMetadata: {},
        optimistic: true,
        createdAt: new Date(0),
        updatedAt: new Date(0),
        collection,
    }))
    transaction.applyMutations(pending)
    collection._state.trackTransaction(transaction)
    collection._state.recomputeOptimisticState(true)
    // The result is read through `when('settled')`; this catch keeps a reject from being an unhandled rejection.
    transaction.commit().catch(() => {})
    return transaction
}
