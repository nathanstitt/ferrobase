// A wrapper of a `QueueStorage` that fails, holds or stops its operations on the test's word (plan Task 7): the storage
// steps of the queue become events that a test waits for, and a crash is a step of the test. This module imports nothing
// from npm.

import type { NewEntry, QueueScope, QueueStorage, QueueStore, RefusedWrite, StoredEntry, StoredLimits } from '../src/queue-storage.ts'

export type StorageOp =
    | 'open'
    | 'load'
    | 'add'
    | 'markSent'
    | 'markHeld'
    | 'clearOlder'
    | 'settle'
    | 'dismiss'
    | 'setLimits'
    | 'markClear'
    | 'destroy'

export interface Faults {
    /** The operations that started, in order. */
    readonly log: StorageOp[]
    /** An operation of a name in this set rejects with `new Error('storage fault')` and does not change the store. */
    readonly failing: Set<StorageOp>
    /** An operation of a name in this set waits (before it changes the store) until `release`. */
    readonly held: Set<StorageOp>
    /** Lets the first `count` waiting operations go (all when left out), in order. */
    release(count?: number): void
    /** Resolves when an operation of `name` waits. */
    untilHeld(name: StorageOp): Promise<void>
    /** Resolves when `count` operations of `name` have completed since the wrapper was made. */
    untilDone(name: StorageOp, count: number): Promise<void>
    /**
     * The process dies at the `count`-th operation from now (1 is the next one). `before`: that operation does not change the
     * store. `after`: it changes the store and its promise never settles. Every later operation never changes the store and
     * never settles, and the owner of each store that the wrapper opened counts as dead.
     */
    stopAt(count: number, mode: 'before' | 'after'): void
    /** The process dies now: as `stopAt(1, 'before')` for the next operation, and the owners count as dead at once. */
    kill(): void
    /**
     * The owner loses its place and lives on (a page that came back from the back/forward cache after it lost its lock): the
     * inner store closes, so that another open store of the scope adopts its entries, and the wrapper opens a new inner store
     * for the same owner and uses it from now.
     */
    loseOwnership(): Promise<void>
}

/** A promise that never settles: the operation of a process that died. */
const never = <T>(): Promise<T> => new Promise<T>(() => undefined)

export function faulty(inner: QueueStorage): { storage: QueueStorage; faults: Faults } {
    const log: StorageOp[] = []
    const failing = new Set<StorageOp>()
    const held = new Set<StorageOp>()
    const waiting: { name: StorageOp; go: () => void }[] = []
    const heldWaiters: { name: StorageOp; resolve: () => void }[] = []
    const done = new Map<StorageOp, number>()
    const doneWaiters: { name: StorageOp; count: number; resolve: () => void }[] = []
    const stores = new Set<FaultyStore>()
    let countdown: { left: number; mode: 'before' | 'after' } | null = null
    let dead = false

    function die(): void {
        dead = true
        for (const store of stores) store.inner.close()
    }

    function completed(name: StorageOp): void {
        const count = (done.get(name) ?? 0) + 1
        done.set(name, count)
        for (const waiter of [...doneWaiters]) {
            if (waiter.name === name && count >= waiter.count) {
                doneWaiters.splice(doneWaiters.indexOf(waiter), 1)
                waiter.resolve()
            }
        }
    }

    async function run<T>(name: StorageOp, work: () => Promise<T>): Promise<T> {
        log.push(name)
        if (dead) return never()
        let stop: 'before' | 'after' | null = null
        if (countdown !== null && --countdown.left === 0) {
            stop = countdown.mode
            countdown = null
        }
        if (stop === 'before') {
            die()
            return never()
        }
        if (held.has(name)) {
            await new Promise<void>((go) => {
                waiting.push({ name, go })
                for (const waiter of [...heldWaiters]) {
                    if (waiter.name === name) {
                        heldWaiters.splice(heldWaiters.indexOf(waiter), 1)
                        waiter.resolve()
                    }
                }
            })
            if (dead) return never()
        }
        let result: T
        try {
            if (failing.has(name)) throw new Error('storage fault')
            result = await work()
        } catch (error) {
            completed(name)
            if (stop === 'after') {
                die()
                return never()
            }
            throw error
        }
        completed(name)
        if (stop === 'after') {
            // The step changed the store; the process died before its promise could settle.
            die()
            return never()
        }
        return result
    }

    // A store whose operations go through `run`. Its inner store changes at `loseOwnership`.
    class FaultyStore implements QueueStore {
        private readonly listeners = new Set<(entries: StoredEntry[]) => void>()
        private closed = false

        constructor(
            public inner: QueueStore,
            private readonly scope: QueueScope,
            private readonly owner: string
        ) {
            this.listen()
        }

        private listen(): void {
            this.inner.onAdopted((entries) => {
                for (const listener of [...this.listeners]) listener(entries)
            })
        }

        get mode() {
            return this.inner.mode
        }

        get notices() {
            return this.inner.notices
        }

        get documents() {
            return this.inner.documents
        }

        durable(): Promise<boolean | null> {
            return this.inner.durable()
        }

        load() {
            return run('load', () => this.inner.load())
        }

        add(entry: NewEntry) {
            return run('add', () => this.inner.add(entry))
        }

        markSent(ns: number[], sentUnder: number | null) {
            return run('markSent', () => this.inner.markSent(ns, sentUnder))
        }

        markHeld(n: number, heldFor: string | null) {
            return run('markHeld', () => this.inner.markHeld(n, heldFor))
        }

        clearOlder(n: number, adopted: (entries: StoredEntry[]) => void) {
            return run('clearOlder', () => this.inner.clearOlder(n, adopted))
        }

        settle(n: number, refused: RefusedWrite | null) {
            return run('settle', () => this.inner.settle(n, refused))
        }

        dismiss(key: string) {
            return run('dismiss', () => this.inner.dismiss(key))
        }

        setLimits(limits: StoredLimits) {
            return run('setLimits', () => this.inner.setLimits(limits))
        }

        onAdopted(listener: (entries: StoredEntry[]) => void): () => void {
            this.listeners.add(listener)
            return () => this.listeners.delete(listener)
        }

        markClear() {
            return run('markClear', () => this.inner.markClear())
        }

        // Passed through, as `durable` is: a read at each open, which no test fails or holds.
        clearPending(): Promise<boolean> {
            return this.inner.clearPending()
        }

        destroy() {
            return run('destroy', async () => {
                await this.inner.destroy()
                this.closed = true
                stores.delete(this)
            })
        }

        close(): void {
            this.closed = true
            stores.delete(this)
            this.inner.close()
        }

        async reopen(): Promise<void> {
            if (this.closed) return
            this.inner.close()
            this.inner = await inner.open(this.scope, this.owner)
            this.listen()
        }
    }

    const storage: QueueStorage = {
        open(scope, owner) {
            return run('open', async () => {
                const store = new FaultyStore(await inner.open(scope, owner), scope, owner)
                stores.add(store)
                return store
            })
        },
        // Passed through: the storage's `close` is not a store operation (no `StorageOp`).
        close: async () => {
            await inner.close?.()
        },
    }

    const faults: Faults = {
        log,
        failing,
        held,
        release(count) {
            for (const each of waiting.splice(0, count ?? waiting.length)) each.go()
        },
        untilHeld(name) {
            if (waiting.some((each) => each.name === name)) return Promise.resolve()
            return new Promise((resolve) => heldWaiters.push({ name, resolve }))
        },
        untilDone(name, count) {
            if ((done.get(name) ?? 0) >= count) return Promise.resolve()
            return new Promise((resolve) => doneWaiters.push({ name, count, resolve }))
        },
        stopAt(count, mode) {
            countdown = { left: count, mode }
        },
        kill() {
            die()
        },
        async loseOwnership() {
            for (const store of [...stores]) await store.reopen()
        },
    }
    return { storage, faults }
}
