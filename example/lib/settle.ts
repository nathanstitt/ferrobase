/** What `settle` needs from a TanStack DB transaction. */
export interface Settleable {
    when(state: 'settled'): Promise<unknown>
}

/**
 * Makes the function that waits for a transaction and shows its outcome through `setError`.
 *
 * With the offline queue (`lib/db.ts`) a transaction settles when its write is stored on the device, so the only
 * rejections here are those of the queue (a full queue, a storage error, a write that the client refuses). A refusal
 * of the server never comes here: the page shows it from `connection.queue.refused()`.
 *
 * An outcome that arrives late must not undo a newer one: a transaction that succeeds after a newer one was
 * rejected (a slow machine confirms the first write late) would clear that rejection before anyone saw it.
 * A success clears the message only when no newer transaction has begun; a rejection always shows.
 *
 * `onSaving` gets +1 when a transaction starts to wait and -1 when it settled: the page shows the count of changes that
 * are on the screen and not stored yet. A reload or a closed tab before the store loses them.
 */
export function createSettle(setError: (message: string) => void, onSaving: (delta: number) => void = () => {}) {
    let latest = 0
    return async (transaction: Settleable): Promise<void> => {
        const mine = ++latest
        onSaving(1)
        try {
            await transaction.when('settled')
            if (mine === latest) setError('')
        } catch (caught) {
            setError(caught instanceof Error ? caught.message : String(caught))
        } finally {
            onSaving(-1)
        }
    }
}
