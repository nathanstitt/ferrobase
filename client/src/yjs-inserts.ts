// The documents that wait for the write that creates them (offline creation, 2d spec section 13.3).

export interface InsertWaiters {
    /**
     * Null when the document waits for no write; else a promise that resolves when it does not. One promise for each
     * document, so that each socket and each provider that asks adds nothing.
     */
    wait(documentId: string): Promise<void> | null
    /** Called after each step that can answer or end a write, and after the load of the queue. */
    notify(): void
}

export function createInsertWaiters(waits: (documentId: string) => boolean): InsertWaiters {
    const waiting = new Map<string, { promise: Promise<void>; resolve: () => void }>()
    return {
        wait(documentId) {
            if (!waits(documentId)) {
                return null
            }
            let waiter = waiting.get(documentId)
            if (waiter === undefined) {
                let resolve = () => {}
                const promise = new Promise<void>((done) => {
                    resolve = done
                })
                waiter = { promise, resolve }
                waiting.set(documentId, waiter)
            }
            return waiter.promise
        },
        notify() {
            for (const [documentId, waiter] of [...waiting]) {
                if (!waits(documentId)) {
                    waiting.delete(documentId)
                    waiter.resolve()
                }
            }
        },
    }
}
