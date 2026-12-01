/** What `settle` needs from a TanStack DB transaction. */
export interface Settleable {
    isPersisted: { promise: Promise<unknown> }
}

/**
 * Makes the function that waits for a transaction and shows its outcome through `setError`.
 *
 * An outcome that arrives late must not undo a newer one: a transaction that succeeds after a newer one was
 * rejected (a slow machine confirms the first write late) would clear that rejection before anyone saw it.
 * A success clears the message only when no newer transaction has begun; a rejection always shows.
 */
export function createSettle(setError: (message: string) => void) {
    let latest = 0
    return async (transaction: Settleable): Promise<void> => {
        const mine = ++latest
        try {
            await transaction.isPersisted.promise
            if (mine === latest) setError('')
        } catch (caught) {
            setError(caught instanceof Error ? caught.message : String(caught))
        }
    }
}
