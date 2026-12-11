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
 * An outcome that arrives late must not undo a newer one: a transaction that succeeds after a newer one was
 * rejected (a slow machine confirms the first write late) would clear that rejection before anyone saw it.
 * A success clears the message only when no newer transaction has begun; a rejection always shows.
 */
export function createSettle(setOutcome: (outcome: Outcome) => void) {
    let latest = 0
    return async (transaction: Settleable): Promise<void> => {
        const mine = ++latest
        try {
            await transaction.when('settled')
            if (mine === latest) setOutcome({ message: '' })
        } catch (caught) {
            setOutcome({ message: caught instanceof Error ? caught.message : String(caught), field: fieldOf(caught) })
        }
    }
}
