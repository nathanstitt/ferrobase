/**
 * A runner of loads of which only the newest counts: `apply` gets the value of a load, and `fail` its cause, only when no
 * later load started in the meantime. Loads that end out of order (two loads of the refused list, after a refusal and
 * after a dismiss) then cannot show an older list for a moment. A load that throws at once counts as a failed load.
 */
export function latestOnly<T>(apply: (value: T) => void, fail: (cause: unknown) => void): (load: () => Promise<T>) => Promise<void> {
    let newest = 0
    return (load) => {
        newest += 1
        const mine = newest
        const outcome = new Promise<T>((resolve) => resolve(load()))
        return outcome.then(
            (value) => {
                if (mine === newest) apply(value)
            },
            (cause: unknown) => {
                if (mine === newest) fail(cause)
            }
        )
    }
}
