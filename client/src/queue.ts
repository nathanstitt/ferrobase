// The core of the offline write queue (sync 2c spec, sections 6 to 9): the entries as the connection holds them, the
// limits, the status, the refused writes, the order of the storage operations, and the pure rules. It has no socket and
// no TanStack DB; connection.ts drives it. It imports nothing from npm.

import { FerrobaseError } from './protocol.ts'
import type { DocumentTable, QueueScope, QueueStorage, QueueStore, RefusedWrite, StoredEntry, StoredLimits, StoredMutation } from './queue-storage.ts'

export { MAX_REFUSED, QUEUE_FORMAT } from './queue-storage.ts'

/** The most writes that the queue holds; a write above it rejects with `queue_full`. */
export const MAX_QUEUE_ENTRIES = 10_000
/** The most bytes that the writes of the queue hold; a write above it rejects with `queue_full`. */
export const MAX_QUEUE_BYTES = 67_108_864
/** A write that was sent with no answer is sent again only while the server keeps its key by this margin; else it ends as `unknown_outcome`. */
export const EXPIRY_MARGIN_MS = 3_600_000
/** The waits before a write that got a transient answer (a code of `TRANSIENT_CODES`) is sent again; the last one repeats. */
export const TRANSIENT_RETRY_DELAYS_MS: readonly number[] = Object.freeze([1000, 2000, 5000, 10_000, 30_000, 60_000])
/** `status().stalled` is set from this attempt of a transient answer, or this many `rate_limited` answers in a row. */
export const STALLED_AFTER = 3
/** The longest wait of a queued write after `rate_limited` answers in a row (the wait doubles from `RATE_RETRY_MS`). */
export const RATE_RETRY_MAX_MS = 30_000
// `server_error` is not here (a ruling for the merge with 3a): a hook that throws throws again, so the write is refused
// and kept in the refused list, where the app can send it again. `hook_timeout` is not here for the same cause: the hook
// limits count CPU time, so the same write runs past the same limit again. `write_conflict` (Ferrobase plan dav-4,
// Task 3e): a row that a guard read changed in each attempt of the server; the server ran nothing and did not keep it
// with the key.
export const TRANSIENT_CODES: ReadonlySet<string> = new Set(['storage', 'server_busy', 'write_conflict'])

/** The frame limit before the first `ready` (the core does not import connection.ts). */
const FIRST_MAX_FRAME_BYTES = 1_048_576

/** The state of the offline write queue (`connection.queue.status()`). */
export interface QueueStatus {
    /** `persistent`: the entries are on the device and survive a reload. `memory`: they are in memory and a reload loses them (`memoryQueue()`, or no usable storage: `queue_unavailable`). */
    mode: 'persistent' | 'memory'
    /** The count of the writes that have no answer of the server yet. */
    entries: number
    /** The size of those writes in bytes. */
    bytes: number
    /** Set while the first write gets a transient answer (`storage`, `server_busy`, `rate_limited`) again and again: from the `STALLED_AFTER`th attempt. The app can show "not saved yet" and offer `discard(key)`. */
    stalled: { key: string; code: string; attempts: number } | null
    /** False when the browser can delete the store under storage pressure (the app can call `navigator.storage.persist()`); null when unknown. */
    durable: boolean | null
}

/**
 * The offline write queue of a connection (`connection.queue`; absent when `connect` got no `queue`). Each write is
 * stored before it is sent, survives a reload and a restart of the app, is sent again in creation order until the
 * server answers, and stays on the screen until then.
 *
 * **What `transaction.when('settled')` means with a queue.** The transaction of a collection write (`collection.insert`,
 * `update`, `delete`, or `createTransaction` with `writeMutations`) settles when the queue took the write: in
 * `persistent` mode when the entry is stored on the device; in `memory` mode when it is in memory, which a reload loses.
 * It never means "the server has the change". It rejects only when the queue does not take the write: `queue_full`,
 * `queue_storage`, `frame_too_large`, or a problem of the ops.
 *
 * **A refusal of the server never comes through `when('settled')`, `isPersisted` or a `catch` around a collection
 * write.** It comes through `onRefused` and `refused()`, and the change leaves the screen then. Code that must have the
 * answer of the server for one write calls `answered(transaction)`. A direct `connection.write(ops)` keeps its promise:
 * it settles with the answer of the server.
 */
export interface WriteQueue {
    /** The current state. The same object until something changes, so it fits `useSyncExternalStore` with `subscribe`. */
    status(): QueueStatus
    /** Calls `listener` after each change of `status()`. The result ends the listening. */
    subscribe(listener: () => void): () => void
    /** The writes that the server refused and that the app did not dismiss, oldest first (at most `MAX_REFUSED`). Also those refused while no screen listened. */
    refused(): Promise<RefusedWrite[]>
    /** Calls `listener` for each write that the server refuses. The result ends the listening. */
    onRefused(listener: (refused: RefusedWrite) => void): () => void
    /** Calls `listener` for each refused write that the list deleted because it held more than `MAX_REFUSED` (the oldest goes). The result ends the listening. */
    onRefusedDropped(listener: (dropped: RefusedWrite) => void): () => void
    /** Removes a refused write from `refused()`. An unknown key resolves. */
    dismiss(key: string): Promise<void>
    /**
     * Removes a write that has no answer and is not on the wire now (for example a stalled one); its change leaves the
     * screen and its `answered` rejects with `discarded`. Rejects with `discard_refused` when the write is on the wire. An
     * unknown key resolves.
     */
    discard(key: string): Promise<void>
    /**
     * The answer of the server for the write of `transaction` (the object that `collection.insert`, `update`, `delete`
     * or `createTransaction` returned): it resolves when the server applied the write and the stream reached its
     * commit, and it rejects with the code of the refusal, or with `discarded`, `signed_out` or `closed`. It resolves
     * for a transaction whose handler ran in this queue and made no op. It REJECTS with `not_queued` for an object that
     * this queue does not know: a transaction of another connection, one that is not committed, one whose own mutation
     * function returned `connection.write(...)`, any other object. The same promise for each call. After a restart no
     * transaction object exists: `refused()` is the record.
     */
    answered(transaction: object): Promise<void>
    /** Resolves when the queue holds no write and no change of the queue is on the screen as a change that waits. For tests and for "all changes saved". */
    whenIdle(): Promise<void>
}

/** One entry as the connection holds it. */
export interface QueueEntry {
    readonly key: string
    readonly ops: string
    readonly mutations: readonly StoredMutation[]
    readonly createdAt: number
    readonly bytes: number
    /** Null until the store gave the number. */
    n: number | null
    sentUnder: number | null
    /** The stored mark of the overtaken rule (`StoredEntry.heldFor`, `QueueCore.markHeld`). */
    heldFor: string | null
}

export type AnswerKind = 'refusal' | 'transient' | 'rate'

/** The refusal of a queued write: the code and message, and the field and the app's reason when the server gave them. */
export interface Refusal {
    code: string
    message: string
    field?: string
    reason?: string
}

/** `rate_limited` is `rate`; the codes of `TRANSIENT_CODES` are `transient`; every other code is a refusal. */
export function answerKind(code: string): AnswerKind {
    if (code === 'rate_limited') return 'rate'
    return TRANSIENT_CODES.has(code) ? 'transient' : 'refusal'
}

/** True when an entry first sent under `sentUnder` must not be sent again at a `ready` of `readyTime`. */
export function isExpired(sentUnder: number, readyTime: number, retentionSeconds: number): boolean {
    return !(readyTime < sentUnder + retentionSeconds * 1000 - EXPIRY_MARGIN_MS)
}

/** The wait before the send after the `attempts`-th transient refusal (1 is the first). */
export function transientDelay(attempts: number): number {
    const last = TRANSIENT_RETRY_DELAYS_MS.length - 1
    return TRANSIENT_RETRY_DELAYS_MS[Math.min(Math.max(attempts, 1) - 1, last)] ?? 60_000
}

export interface QueueDeps {
    storage: QueueStorage
    /**
     * The scope of the store. A promise while the user is not known yet (an `Auth` reads `lastUserId` after `connect`);
     * null from it means that no user is known: the store never opens, and the connection stops with `signed_out`.
     */
    scope: QueueScope | Promise<QueueScope | null>
    owner: string
    now(): number
    report(error: FerrobaseError): void
}

export interface QueueHooks {
    /** True when the write of `key` is on the current socket with no answer. */
    onWire(key: string): boolean
    /**
     * A discard of `key` starts its storage step: the write must not go out from now (a retry, the send queue, a drain).
     * The result gives it back (a failed discard).
     */
    withhold(key: string): () => void
    /** Ends the write of `key` in the connection: its promise rejects with `error`. */
    drop(key: string, error: FerrobaseError): void
    /** True when no write of the queue waits for its settlement. */
    settled(): boolean
}

export interface QueueCore {
    readonly api: WriteQueue
    /**
     * The Yjs documents of the store, after `start`. Each call runs in the order of the storage operations: one that is
     * made before `close` or `signOut` is done before it. Rejects with `queue_storage` when no store is open.
     */
    readonly documents: DocumentTable
    bind(hooks: QueueHooks): void
    /** Opens the store and loads it. The entries in `n` order; null when the open or the load failed (reported one time as `queue_storage`). */
    start(): Promise<QueueEntry[] | null>
    /** The frame limit of the last `ready` that any connection of this scope stored; 1 048 576 before the first. */
    maxFrameBytes(): number
    /** Why a new entry of `bytes` cannot be taken (`queue_full`, or `queue_storage` after a failed start), or null. */
    refusalOf(bytes: number): FerrobaseError | null
    /** A new entry; it counts in the status from now. */
    create(key: string, ops: string, mutations: readonly StoredMutation[]): QueueEntry
    /** Stores the entry. Rejects with `queue_storage` (the entry then leaves the status). */
    store(entry: QueueEntry, sentUnder: number | null): Promise<void>
    markSent(entries: readonly QueueEntry[], sentUnder: number): Promise<void>
    /** Clears the stored `sentUnder` of `entries` (their frames did not leave), then in memory. A failure is reported (`queue_storage`) and rejects; the marks stay. */
    clearSent(entries: readonly QueueEntry[]): Promise<void>
    /** Stores the mark of the overtaken rule of the entry (`StoredEntry.heldFor`; null clears it). Rejects with `queue_storage` (reported one time). */
    markHeld(entry: QueueEntry, heldFor: string | null): Promise<void>
    /**
     * The order over owners (spec decision 33, corrections 21 and 22): `store.clearOlder(entry.n, ...)`, outside the
     * chain (it can wait long, and the owner's own `settle` calls must go on). Each time the store adopts entries below
     * `entry.n`, `adopted` gets them at once as `QueueEntry` values (they count in the status from then), before the call
     * waits for a living owner: the connection takes them at once, each with its own `clearOlder` (Task 11). The adopted
     * entries at or above `entry.n` come through `onAdopted` (Task 14). Resolves when no older entry of a living owner is
     * left. Rejects with `queue_storage` when the store fails (reported one time).
     */
    clearOlder(entry: QueueEntry, adopted: (entries: QueueEntry[]) => void): Promise<void>
    /** Removes the entry from the store; with `refusal`, adds the refused write and calls `onRefused` after the store has it, then `onRefusedDropped` for each write that the store deleted. Never rejects: a failure is reported one time as `queue_storage`, and the entry leaves the status (the store keeps it for the next start). */
    settle(entry: QueueEntry, refusal: Refusal | null): Promise<void>
    /** Stores the limits of a `ready` when they differ from the stored ones. */
    limitsFromReady(limits: StoredLimits): void
    setStalled(stalled: QueueStatus['stalled']): void
    onAdopted(listener: (entries: QueueEntry[]) => void): void
    /** The connection calls it when a write of the queue settled: `whenIdle` checks again. */
    poke(): void
    /** `api.answered(transaction)` gives `answered` from now. The core holds the pair in a `WeakMap`, and adds a `catch` of its own, so that a refusal that no code reads is not an unhandled rejection. */
    track(transaction: object, answered: Promise<void>): void
    /** An overlay of the queue is on the screen until the returned function runs (a second call of it does nothing): `whenIdle` waits for it. */
    shown(): () => void
    /**
     * Deletes the store, after the load and the storage operations that wait. After `close` (or with no store) it opens
     * the scope again to delete it. Rejects when the open or the delete fails.
     */
    signOut(): Promise<void>
    /** Ends the owner, after the storage operations that wait; resolves then. A store that fails to close is reported (`queue_storage`); the promise still resolves. */
    close(): Promise<void>
}

const NOTICE_MESSAGES = {
    queue_format: (count: number) => `A stored queue of another format was deleted; ${count} writes were lost`,
    queue_purged: (count: number) => `The stored queue of another user was deleted; ${count} writes were lost`,
    queue_unavailable: () => 'This platform has no usable storage; the offline queue is in memory and is lost at a reload',
}

function detailOf(error: unknown): string {
    return error instanceof Error ? error.message : String(error)
}

function storageError(what: string, error: unknown): FerrobaseError {
    return new FerrobaseError('queue_storage', `The offline queue could not ${what}: ${detailOf(error)}`)
}

function sameStalled(a: QueueStatus['stalled'], b: QueueStatus['stalled']): boolean {
    if (a === null || b === null) return a === b
    return a.key === b.key && a.code === b.code && a.attempts === b.attempts
}

export function createQueue(deps: QueueDeps): QueueCore {
    const { storage, scope, owner, now, report } = deps
    let store: QueueStore | null = null
    let failed = false
    let hooks: QueueHooks | null = null
    let chain: Promise<unknown> = Promise.resolve()
    const live = new Set<QueueEntry>()
    const texts = new WeakMap<QueueEntry, string>()
    let bytes = 0
    let limits: StoredLimits | null = null
    let refusedList: RefusedWrite[] = []
    let status: QueueStatus = Object.freeze({ mode: 'persistent', entries: 0, bytes: 0, stalled: null, durable: null })
    const changeListeners = new Set<() => void>()
    const refusedListeners = new Set<(refused: RefusedWrite) => void>()
    const droppedListeners = new Set<(dropped: RefusedWrite) => void>()
    const adoptedListeners = new Set<(entries: QueueEntry[]) => void>()
    const tracked = new WeakMap<object, Promise<void>>()
    let shownCount = 0
    let idleWaiters: (() => void)[] = []
    // Settles when `start` ended (with the load, or with its failure).
    let started: Promise<unknown> = Promise.resolve()

    /** Runs `work` after every storage operation that the core started before. */
    function serial<T>(work: () => Promise<T>): Promise<T> {
        const result = chain.then(work)
        chain = result.then(
            () => undefined,
            () => undefined
        )
        return result
    }

    /** Calls each listener; one that throws is reported as `handler_failed` and the next one runs. */
    function callEach<T>(listeners: Iterable<(value: T) => void>, value: T): void {
        for (const listener of [...listeners]) {
            try {
                listener(value)
            } catch (error) {
                report(new FerrobaseError('handler_failed', `A listener of the offline queue threw: ${detailOf(error)}`))
            }
        }
    }

    function setStatus(change: Partial<QueueStatus>): void {
        const next = { ...status, ...change }
        if (
            next.mode === status.mode &&
            next.entries === status.entries &&
            next.bytes === status.bytes &&
            next.durable === status.durable &&
            sameStalled(next.stalled, status.stalled)
        ) {
            return
        }
        status = Object.freeze(next)
        callEach(changeListeners, undefined)
        checkIdle()
    }

    function count(entry: QueueEntry): void {
        if (live.has(entry)) return
        live.add(entry)
        bytes += entry.bytes
        setStatus({ entries: live.size, bytes })
    }

    function uncount(entry: QueueEntry): void {
        if (!live.delete(entry)) return
        bytes -= entry.bytes
        setStatus({ entries: live.size, bytes })
    }

    function checkIdle(): void {
        if (idleWaiters.length === 0) return
        if (live.size !== 0 || shownCount !== 0 || !(hooks?.settled() ?? true)) return
        const waiters = idleWaiters
        idleWaiters = []
        for (const resolve of waiters) resolve()
    }

    /** The stored entries as `QueueEntry` values; a `mutations` text that does not parse gives none (one report). */
    function fromStore(stored: readonly StoredEntry[]): QueueEntry[] {
        let unreadable = 0
        const entries = stored.map((each) => {
            let mutations: readonly StoredMutation[] = []
            try {
                const parsed: unknown = JSON.parse(each.mutations)
                if (Array.isArray(parsed)) mutations = parsed
                else unreadable += 1
            } catch {
                unreadable += 1
            }
            const entry: QueueEntry = { key: each.key, ops: each.ops, mutations, createdAt: each.createdAt, bytes: each.bytes, n: each.n, sentUnder: each.sentUnder, heldFor: each.heldFor }
            texts.set(entry, each.mutations)
            return entry
        })
        if (unreadable > 0) {
            report(new FerrobaseError('queue_storage', `The stored mutations of ${unreadable} writes cannot be read; the writes are sent and not shown`))
        }
        return entries
    }

    function find(key: string): QueueEntry | undefined {
        for (const entry of live) if (entry.key === key) return entry
        return undefined
    }

    function refusalFor(entry: QueueEntry, refusal: Refusal): RefusedWrite {
        let ops: RefusedWrite['ops'] = []
        try {
            const parsed: unknown = JSON.parse(entry.ops)
            if (Array.isArray(parsed)) ops = parsed
        } catch {
            ops = []
        }
        const refused: RefusedWrite = { key: entry.key, ops, code: refusal.code, message: refusal.message, createdAt: entry.createdAt, refusedAt: now() }
        if (refusal.field !== undefined) refused.field = refusal.field
        if (refusal.reason !== undefined) refused.reason = refusal.reason
        return refused
    }

    const api: WriteQueue = {
        status: () => status,
        subscribe(listener) {
            changeListeners.add(listener)
            return () => changeListeners.delete(listener)
        },
        // After the load: a list read before it would look like an empty one.
        refused: () => started.then(() => serial(async () => refusedList.map((each) => ({ ...each })))),
        onRefused(listener) {
            refusedListeners.add(listener)
            return () => refusedListeners.delete(listener)
        },
        onRefusedDropped(listener) {
            droppedListeners.add(listener)
            return () => droppedListeners.delete(listener)
        },
        dismiss(key) {
            return serial(async () => {
                if (store !== null) {
                    try {
                        await store.dismiss(key)
                    } catch (error) {
                        throw storageError('dismiss a refused write', error)
                    }
                }
                refusedList = refusedList.filter((each) => each.key !== key)
            })
        },
        async discard(key) {
            const entry = find(key)
            if (entry === undefined) return
            if (hooks?.onWire(key)) throw new FerrobaseError('discard_refused', 'The write is on the wire; wait for the answer of the server')
            // From the check on, the write does not go out: else the server could apply it while the app reads `discarded`.
            const giveBack = hooks?.withhold(key) ?? (() => undefined)
            try {
                await serial(async () => {
                    const n = entry.n
                    if (store !== null && n !== null) {
                        try {
                            await store.settle(n, null)
                        } catch (error) {
                            throw storageError('discard a write', error)
                        }
                    }
                })
            } catch (error) {
                giveBack()
                throw error
            }
            uncount(entry)
            hooks?.drop(key, new FerrobaseError('discarded', 'The app discarded this write before the server took it'))
        },
        answered(transaction) {
            return (
                tracked.get(transaction) ??
                Promise.reject(
                    new FerrobaseError(
                        'not_queued',
                        'This queue has no write of this object: a transaction of another connection, one that is not committed, or one whose mutation function did not use the queue'
                    )
                )
            )
        },
        whenIdle() {
            // Before the load ended the core does not know the stored entries: it checks after `start`.
            return started.then(
                () =>
                    new Promise<void>((resolve) => {
                        idleWaiters.push(resolve)
                        checkIdle()
                    })
            )
        },
    }

    function documentStep<T>(work: (table: DocumentTable) => Promise<T>): Promise<T> {
        const run = () =>
            serial(async () => {
                try {
                    if (store === null) throw new Error('the store is not open')
                    return await work(store.documents)
                } catch (error) {
                    throw storageError('use the local documents', error)
                }
            })
        // With an open store the step takes its place in the chain now, before a `close` that follows.
        return store === null ? started.then(run) : run()
    }

    const documents: DocumentTable = {
        get: (id) => documentStep((table) => table.get(id)),
        change: (id, next) => documentStep((table) => table.change(id, next)),
        recoverable: () => documentStep((table) => table.recoverable()),
    }

    /** Opens the store and loads it (`start`). */
    async function begin(): Promise<QueueEntry[] | null> {
        let opened: QueueStore
        const known = await scope
        if (known === null) {
            // No user: the connection stops with `signed_out` and reports it; this is no failure of the storage.
            failed = true
            return null
        }
        try {
            const first = await serial(() => storage.open(known, owner))
            // A sign-out whose delete failed left its mark (`signOut`): the scope goes before any of its entries is
            // loaded or sent, whoever opens it now.
            if (await serial(() => first.clearPending())) {
                await serial(() => first.destroy())
                opened = await serial(() => storage.open(known, owner))
            } else {
                opened = first
            }
        } catch (error) {
            failed = true
            report(storageError('open its store; writes are refused until a restart', error))
            return null
        }
        store = opened
        for (const notice of opened.notices) report(new FerrobaseError(notice.code, NOTICE_MESSAGES[notice.code](notice.entries)))
        const durable = await opened.durable().catch(() => null)
        setStatus({ mode: opened.mode, durable })
        // An entry is taken once. The store can give an entry to `onAdopted` while the load waits (an owner died and the
        // store moved its entries to this owner), and the load then reads it as this owner's too. The entries adopted
        // before the load ended join the loaded ones by `n`; each `n` that the core took is not taken again.
        const taken = new Set<number>()
        let early: StoredEntry[] | null = []
        opened.onAdopted((stored) => {
            if (early !== null) {
                early.push(...stored)
                return
            }
            const fresh = stored.filter((each) => !taken.has(each.n))
            if (fresh.length === 0) return
            for (const each of fresh) taken.add(each.n)
            const entries = fromStore(fresh)
            for (const entry of entries) count(entry)
            callEach(adoptedListeners, entries)
        })
        let loaded: Awaited<ReturnType<QueueStore['load']>>
        try {
            loaded = await serial(() => opened.load())
        } catch (error) {
            early = null
            failed = true
            report(storageError('read its store; writes are refused until a restart', error))
            return null
        }
        limits = loaded.limits
        refusedList = loaded.refused
        const byN = new Map<number, StoredEntry>()
        for (const each of [...loaded.entries, ...early]) if (!byN.has(each.n)) byN.set(each.n, each)
        early = null
        for (const n of byN.keys()) taken.add(n)
        const entries = fromStore([...byN.values()].sort((a, b) => a.n - b.n))
        for (const entry of entries) count(entry)
        return entries
    }

    return {
        api,
        documents,
        bind(next) {
            hooks = next
        },
        start() {
            const run = begin()
            started = run.catch(() => undefined)
            return run
        },
        maxFrameBytes: () => limits?.maxFrameBytes ?? FIRST_MAX_FRAME_BYTES,
        refusalOf(size) {
            if (failed) return new FerrobaseError('queue_storage', 'The offline queue cannot use its store; the write was not stored')
            if (live.size >= MAX_QUEUE_ENTRIES || bytes + size > MAX_QUEUE_BYTES) {
                return new FerrobaseError('queue_full', 'The offline queue holds 10000 writes or 64 MiB; the write was not stored')
            }
            return null
        },
        create(key, ops, mutations) {
            const text = JSON.stringify(mutations)
            const entry: QueueEntry = { key, ops, mutations, createdAt: now(), bytes: ops.length + text.length, n: null, sentUnder: null, heldFor: null }
            texts.set(entry, text)
            count(entry)
            return entry
        },
        async store(entry, sentUnder) {
            const target = store
            if (failed || target === null) {
                uncount(entry)
                throw new FerrobaseError('queue_storage', 'The offline queue cannot use its store; the write was not stored')
            }
            try {
                await serial(async () => {
                    const n = await target.add({
                        key: entry.key,
                        ops: entry.ops,
                        mutations: texts.get(entry) ?? JSON.stringify(entry.mutations),
                        createdAt: entry.createdAt,
                        sentUnder,
                        bytes: entry.bytes,
                    })
                    entry.n = n
                    entry.sentUnder = sentUnder
                })
            } catch (error) {
                uncount(entry)
                throw storageError('store the write', error)
            }
        },
        async markSent(entries, sentUnder) {
            const target = store
            if (target === null) throw new FerrobaseError('queue_storage', 'The offline queue cannot use its store')
            try {
                await serial(async () => {
                    const ns = entries.flatMap((entry) => (entry.n === null ? [] : [entry.n]))
                    await target.markSent(ns, sentUnder)
                    for (const entry of entries) if (entry.sentUnder === null) entry.sentUnder = sentUnder
                })
            } catch (error) {
                const failure = storageError('mark writes as sent', error)
                report(failure)
                throw failure
            }
        },
        async clearSent(entries) {
            const target = store
            if (target === null) throw new FerrobaseError('queue_storage', 'The offline queue cannot use its store')
            try {
                await serial(async () => {
                    const ns = entries.flatMap((entry) => (entry.n === null ? [] : [entry.n]))
                    await target.markSent(ns, null)
                    for (const entry of entries) entry.sentUnder = null
                })
            } catch (error) {
                const failure = storageError('clear the marks of writes that were not sent', error)
                report(failure)
                throw failure
            }
        },
        async clearOlder(entry, adopted) {
            const target = store
            const n = entry.n
            if (target === null || n === null) throw new FerrobaseError('queue_storage', 'The offline queue cannot use its store')
            try {
                await target.clearOlder(n, (stored) => {
                    const entries = fromStore(stored)
                    for (const each of entries) count(each)
                    adopted(entries)
                })
            } catch (error) {
                const failure = storageError('read the entries of other tabs', error)
                report(failure)
                throw failure
            }
        },
        async settle(entry, refusal) {
            const target = store
            const refused = refusal === null ? null : refusalFor(entry, refusal)
            let dropped: RefusedWrite[]
            try {
                dropped = await serial(async () => {
                    const n = entry.n
                    if (target === null) throw new Error('the store is not open')
                    if (n === null && refused === null) return []
                    return target.settle(n ?? -1, refused)
                })
            } catch (error) {
                report(storageError('remove a settled write', error))
                // The connection holds the write no longer: it leaves the status, so that `whenIdle` can resolve. The
                // store keeps the entry, and the next start loads it again.
                uncount(entry)
                return
            }
            uncount(entry)
            if (refused !== null) {
                const gone = new Set(dropped.map((each) => each.key))
                refusedList = [...refusedList.filter((each) => each.key !== refused.key), refused].filter((each) => !gone.has(each.key))
                callEach(refusedListeners, refused)
            }
            for (const each of dropped) callEach(droppedListeners, each)
            checkIdle()
        },
        limitsFromReady(next) {
            if (limits !== null && limits.maxFrameBytes === next.maxFrameBytes && limits.writeKeyRetentionSeconds === next.writeKeyRetentionSeconds) return
            limits = { ...next }
            const target = store
            if (target === null) return
            serial(() => target.setLimits(next)).catch((error) => report(storageError('store the limits of the server', error)))
        },
        setStalled(stalled) {
            setStatus({ stalled })
        },
        onAdopted(listener) {
            adoptedListeners.add(listener)
        },
        poke() {
            checkIdle()
        },
        track(transaction, answered) {
            answered.catch(() => undefined)
            tracked.set(transaction, answered)
        },
        shown() {
            shownCount += 1
            let ended = false
            return () => {
                if (ended) return
                ended = true
                shownCount -= 1
                checkIdle()
            }
        },
        async markHeld(entry, heldFor) {
            const target = store
            try {
                await serial(async () => {
                    const n = entry.n
                    if (target === null || n === null) throw new Error('the store is not open')
                    await target.markHeld(n, heldFor)
                    entry.heldFor = heldFor
                })
            } catch (error) {
                const failure = storageError('store the wait of a write', error)
                report(failure)
                throw failure
            }
        },
        signOut() {
            // After the load: a destroy before it would make the load fail (a false report).
            // A failure is `queue_storage`, reported as the other failures of the storage are; the next call tries again.
            return started.then(() =>
                serial(async () => {
                    const known = await scope
                    // A store that `close` ended (or never opened) is opened again, so that the sign-out deletes the scope.
                    // With no known user no store was opened, and there is no scope to delete.
                    const target = store ?? (known === null ? null : await storage.open(known, owner))
                    if (target === null) {
                        return
                    }
                    store = null
                    // The mark first: when the delete fails, the next open deletes the scope before it loads an entry,
                    // so no write of this user goes out after the sign-out, whoever signs in next. A mark that fails
                    // leaves it to the delete; a delete that fails is reported below.
                    await target.markClear().catch(() => undefined)
                    await target.destroy()
                }).catch((error: unknown) => {
                    const failure = storageError('delete the store at sign-out', error)
                    report(failure)
                    throw failure
                })
            )
        },
        close() {
            return serial(async () => {
                const closing = store
                store = null
                closing?.close()
            }).catch((error) => report(storageError('close its store', error)))
        },
    }
}
