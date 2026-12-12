/** What `settle` needs from a TanStack DB transaction. */
export interface Settleable {
    when(state: 'settled'): Promise<unknown>
}

/** The outcome that a form shows: no message when the last write passed; `field` names the field at fault, if one is. */
export interface Outcome {
    message: string
    field?: string
}

/** The field at fault of a rejection: `FerrobaseError.field` of the client, when the server named one. */
function fieldOf(caught: unknown): string | undefined {
    if (typeof caught !== 'object' || caught === null || !('field' in caught)) return undefined
    return typeof caught.field === 'string' ? caught.field : undefined
}

/**
 * Makes the function that waits for a transaction and shows its outcome through `setOutcome`.
 *
 * With the offline queue (`lib/db.ts`) a transaction settles when its write is stored on the device, so the only
 * rejections here are those of the queue (a full queue, a storage error, a write that the client refuses). A refusal
 * of the server never comes here: the page shows it from `connection.queue.refused()`, with its field.
 *
 * An outcome that arrives late must not undo a newer one: a transaction that succeeds after a newer one was
 * rejected (a slow machine confirms the first write late) would clear that rejection before anyone saw it.
 * A success clears the message only when no newer transaction has begun; a rejection always shows.
 *
 * `onSaving` gets +1 when a transaction starts to wait and -1 when it settled: the page shows the count of changes that
 * are on the screen and not stored yet. A reload or a closed tab before the store loses them.
 */
export function createSettle(setOutcome: (outcome: Outcome) => void, onSaving: (delta: number) => void = () => {}) {
    let latest = 0
    return async (transaction: Settleable): Promise<void> => {
        const mine = ++latest
        onSaving(1)
        try {
            await transaction.when('settled')
            if (mine === latest) setOutcome({ message: '' })
        } catch (caught) {
            setOutcome({ message: caught instanceof Error ? caught.message : String(caught), field: fieldOf(caught) })
        } finally {
            onSaving(-1)
        }
    }
}
