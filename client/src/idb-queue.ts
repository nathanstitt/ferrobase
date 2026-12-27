// The queue storage of a browser (sync 2c spec, sections 8 and 10): IndexedDB for the entries, Web Locks for the owners,
// and a BroadcastChannel for the news of the owners of a scope. This is the only module of the client that reads
// `indexedDB`, `navigator` and `BroadcastChannel`, and it reads them only inside functions. It imports nothing from npm.
//
// Each open store holds the shared lock of its scope and the exclusive lock of its owner until it closes. An owner whose
// lock another store gets is dead (or was dropped from the back/forward cache): its entries become that store's.

import { memoryQueue } from './memory-queue.ts'
import type { WriteOp } from './protocol.ts'
import {
    MAX_REFUSED,
    type DocumentTable,
    type NewEntry,
    QUEUE_FORMAT,
    type QueueNotice,
    type QueueScope,
    type QueueStorage,
    type QueueStore,
    type RefusedWrite,
    type StoredEntry,
    type StoredLimits,
} from './queue-storage.ts'
import { DOCUMENT_STORE, idbDocuments } from './yjs/idb-store.ts'

// Version 2 added the object store of the Yjs documents.
const DATABASE_VERSION = 2

const PREFIX = 'ferrobase-queue'
const databaseName = (format: number, scope: QueueScope) => `${PREFIX}-v${format}:${scope.server}:${scope.user}`
const scopeLock = (scope: QueueScope) => `${PREFIX}:${scope.server}:${scope.user}`
const ownerLock = (scope: QueueScope, owner: string) => `${scopeLock(scope)}:${owner}`

/**
 * The lock releases of the stores of this page that closed. An `open` waits for them first, so that its query of the
 * held locks does not see an owner of this page that has just closed as a living one.
 */
const releasing = new Set<Promise<unknown>>()

function closedError(): Error {
    return new Error('the queue store is closed')
}

function request<T>(req: IDBRequest<T>): Promise<T> {
    return new Promise((resolve, reject) => {
        req.onsuccess = () => resolve(req.result)
        req.onerror = () => reject(req.error ?? new Error('an IndexedDB request failed with no error'))
    })
}

/** Runs `body` in one transaction and resolves with its result at `oncomplete`; rejects at `onabort`. */
async function inTransaction<T>(db: IDBDatabase, stores: string[], mode: IDBTransactionMode, body: (tx: IDBTransaction) => Promise<T>): Promise<T> {
    const tx = mode === 'readwrite' ? db.transaction(stores, mode, { durability: 'strict' }) : db.transaction(stores, mode)
    const finished = new Promise<void>((resolve, reject) => {
        tx.oncomplete = () => resolve()
        tx.onabort = () => reject(tx.error ?? new Error('an IndexedDB transaction aborted with no error'))
    })
    finished.catch(() => undefined)
    let result: T
    try {
        result = await body(tx)
    } catch (error) {
        try {
            tx.abort()
        } catch {
            // The transaction ended already: its own error is the one that `finished` gives.
        }
        await finished.catch(() => undefined)
        throw error
    }
    await finished
    return result
}

function openDatabase(name: string, make: boolean): Promise<IDBDatabase> {
    return new Promise((resolve, reject) => {
        const req = make ? indexedDB.open(name, DATABASE_VERSION) : indexedDB.open(name)
        req.onupgradeneeded = (event) => {
            if (!make) return
            const db = req.result
            if (event.oldVersion < 1) {
                const entries = db.createObjectStore('entries', { keyPath: 'n', autoIncrement: true })
                entries.createIndex('owner', 'owner')
                const refused = db.createObjectStore('refused', { keyPath: 'key' })
                refused.createIndex('refusedAt', 'refusedAt')
                db.createObjectStore('meta')
            }
            db.createObjectStore(DOCUMENT_STORE, { keyPath: 'id' })
        }
        req.onsuccess = () => {
            const db = req.result
            // A delete of the database (destroy, a purge) of another store waits for this connection: close it.
            db.onversionchange = () => db.close()
            resolve(db)
        }
        req.onerror = () => reject(req.error ?? new Error(`the open of ${name} failed with no error`))
    })
}

function deleteDatabase(name: string): Promise<void> {
    return new Promise((resolve, reject) => {
        const req = indexedDB.deleteDatabase(name)
        req.onsuccess = () => resolve()
        req.onerror = () => reject(req.error ?? new Error(`the delete of ${name} failed with no error`))
    })
}

async function countEntries(db: IDBDatabase): Promise<number> {
    if (!db.objectStoreNames.contains('entries')) return 0
    return inTransaction(db, ['entries'], 'readonly', (tx) => request(tx.objectStore('entries').count()))
}

/** Holds the lock `name` until `release`; resolves when it is granted. `released` settles when the lock is free again. */
function hold(name: string, mode: LockMode): Promise<{ release: () => void; released: Promise<unknown> }> {
    return new Promise((resolve, reject) => {
        const released: Promise<unknown> = navigator.locks.request(
            name,
            { mode },
            () =>
                new Promise<void>((free) => {
                    resolve({ release: () => free(), released })
                })
        )
        released.catch(reject)
    })
}

function field(record: Record<string, unknown>, name: string): unknown {
    return record[name]
}

function asRecord(value: unknown): Record<string, unknown> {
    if (typeof value !== 'object' || value === null) throw new Error('the queue store holds a record of another form')
    return Object.fromEntries(Object.entries(value))
}

function textOf(record: Record<string, unknown>, name: string): string {
    const value = field(record, name)
    if (typeof value !== 'string') throw new Error(`the queue store has no text in ${name}`)
    return value
}

function numberOf(record: Record<string, unknown>, name: string): number {
    const value = field(record, name)
    if (typeof value !== 'number') throw new Error(`the queue store has no number in ${name}`)
    return value
}

function toEntry(value: unknown): StoredEntry {
    const record = asRecord(value)
    const sentUnder = field(record, 'sentUnder')
    const heldFor = field(record, 'heldFor')
    return {
        key: textOf(record, 'key'),
        ops: textOf(record, 'ops'),
        mutations: textOf(record, 'mutations'),
        createdAt: numberOf(record, 'createdAt'),
        sentUnder: sentUnder === null ? null : numberOf(record, 'sentUnder'),
        bytes: numberOf(record, 'bytes'),
        n: numberOf(record, 'n'),
        owner: textOf(record, 'owner'),
        heldFor: heldFor === null ? null : textOf(record, 'heldFor'),
    }
}

interface StoredRefusal {
    refused: RefusedWrite
    at: number
}

function toRefused(value: unknown): StoredRefusal {
    const record = asRecord(value)
    const ops = field(record, 'ops')
    if (!Array.isArray(ops)) throw new Error('the queue store has no ops in a refused write')
    const writeOps: WriteOp[] = ops
    const refused: RefusedWrite = {
        key: textOf(record, 'key'),
        ops: writeOps,
        code: textOf(record, 'code'),
        message: textOf(record, 'message'),
        createdAt: numberOf(record, 'createdAt'),
        refusedAt: numberOf(record, 'refusedAt'),
    }
    const [fieldAtFault, reason] = [field(record, 'field'), field(record, 'reason')]
    if (typeof fieldAtFault === 'string') refused.field = fieldAtFault
    if (typeof reason === 'string') refused.reason = reason
    return { refused, at: numberOf(record, 'at') }
}

/** Oldest first: by `refusedAt`, then by the order of the settles. */
function inRefusalOrder(list: StoredRefusal[]): StoredRefusal[] {
    return [...list].sort((a, b) => a.refused.refusedAt - b.refused.refusedAt || a.at - b.at)
}

interface Waiter {
    n: number
    adopted(entries: StoredEntry[]): void
    resolve(): void
    reject(error: Error): void
    /** The owners for which this call made its NEW lock request (one for each owner). */
    asked: Set<string>
    busy: boolean
    again: boolean
}

/**
 * The waits before a store asks again for the lock of an owner whose page went into the back/forward cache while a
 * `clearOlder` waits for it (the last one repeats). The `hidden` message comes at `pagehide`, before the page is in the
 * cache: a request made then can be queued before the page enters the cache, and Chromium never grants such a request
 * (facts S3.3b, S3.3d; in this task 5 of 10 runs). A request made after the page is in the cache is granted at once.
 */
const RENEW_DELAYS_MS = [100, 500, 2000, 5000]

/** `hidden`: the owner's page fired `pagehide`; `persisted` is true when it goes into the back/forward cache. `shown`: it came back. */
type Message = { type: 'owner' | 'settled' | 'shown'; owner: string } | { type: 'hidden'; owner: string; persisted: boolean }

function asMessage(data: unknown): Message | null {
    if (typeof data !== 'object' || data === null) return null
    const record = asRecord(data)
    const type = field(record, 'type')
    const owner = field(record, 'owner')
    if (typeof owner !== 'string') return null
    if (type === 'owner' || type === 'settled' || type === 'shown') return { type, owner }
    if (type === 'hidden') return { type, owner, persisted: field(record, 'persisted') === true }
    return null
}

class IdbStore implements QueueStore {
    readonly mode = 'persistent'
    readonly documents: DocumentTable = idbDocuments(async (mode, body) => {
        this.guard()
        return inTransaction(this.db, [DOCUMENT_STORE], mode, (tx) => body(tx.objectStore(DOCUMENT_STORE)))
    })
    private closed = false
    private channel: BroadcastChannel | null = null
    private readonly listeners = new Set<(entries: StoredEntry[]) => void>()
    /**
     * The one queued request of this store for the lock of each other owner that it learned of: granted when that owner
     * dies. A store never has two requests for one owner: a `clearOlder` replaces the request with a NEW one.
     */
    private readonly watched = new Map<string, AbortController>()
    private readonly waiters = new Set<Waiter>()
    /** The timers that ask again for the lock of an owner whose page is in the back/forward cache (`renew`). */
    private readonly renewals = new Map<string, ReturnType<typeof setTimeout>>()
    /** Tells the other stores of the scope that this page is going away (`pagehide`). */
    private readonly hide = (event: Event) => {
        const persisted = 'persisted' in event && event.persisted === true
        this.channel?.postMessage({ type: 'hidden', owner: this.owner, persisted })
    }
    /** Tells the other stores of the scope that this page came back from the back/forward cache (`pageshow`). */
    private readonly show = (event: Event) => {
        if ('persisted' in event && event.persisted === true) this.channel?.postMessage({ type: 'shown', owner: this.owner })
    }

    constructor(
        private readonly name: string,
        private readonly scope: QueueScope,
        readonly owner: string,
        private readonly db: IDBDatabase,
        private readonly holds: { release: () => void; released: Promise<unknown> }[],
        readonly notices: readonly QueueNotice[]
    ) {
        // A delete of the database by another store of the scope (its `destroy`: a sign-out) ends this store: its calls
        // reject with the closed error, as in the memory and SQL storages. A purge or a format change never deletes a
        // database that an open store holds.
        db.onversionchange = () => this.end()
    }

    /** Listens on the channel, watches each living owner of the scope, and tells the others of this owner. */
    async start(): Promise<void> {
        const channel = new BroadcastChannel(scopeLock(this.scope))
        this.channel = channel
        channel.onmessage = (event: MessageEvent) => {
            const message = asMessage(event.data)
            if (message === null || message.owner === this.owner) return
            if (message.type === 'owner') this.watch(message.owner)
            else if (message.type === 'hidden') this.renew(message.owner, message.persisted, 0)
            else if (message.type === 'shown') this.stopRenewal(message.owner)
            else for (const waiter of [...this.waiters]) void this.recheck(waiter)
        }
        if (typeof addEventListener === 'function') {
            addEventListener('pagehide', this.hide)
            addEventListener('pageshow', this.show)
        }
        const prefix = `${scopeLock(this.scope)}:`
        const snapshot = await navigator.locks.query()
        for (const lock of snapshot.held ?? []) {
            const name = lock.name ?? ''
            if (name.startsWith(prefix)) this.watch(name.slice(prefix.length))
        }
        channel.postMessage({ type: 'owner', owner: this.owner })
    }

    private guard(): void {
        if (this.closed) throw closedError()
    }

    /**
     * Queues a request for the lock of `other`: when it is granted, that owner died and its entries become this store's.
     * With `fresh`, a request queued before is aborted and a NEW one takes its place: Chromium grants a new request at
     * once for the lock of a page in its back/forward cache and drops that page (facts S3.3c, S3.3e), but not a request
     * that was queued before the page went into the cache (S3.3b, S3.3d); a new request behind that old one of the
     * same page would wait with it (seen in Task 9).
     */
    private watch(other: string, fresh = false): void {
        if (this.closed || other === this.owner) return
        const queued = this.watched.get(other)
        if (queued !== undefined) {
            if (!fresh) return
            queued.abort()
        }
        const abort = new AbortController()
        this.watched.set(other, abort)
        navigator.locks
            .request(ownerLock(this.scope, other), { signal: abort.signal }, async () => {
                if (this.closed || abort.signal.aborted) return
                this.stopRenewal(other)
                await this.takeOver(other)
            })
            .then(
                () => {
                    if (this.watched.get(other) === abort) this.watched.delete(other)
                    for (const waiter of [...this.waiters]) void this.recheck(waiter)
                },
                () => undefined
            )
    }

    /**
     * The page of `other` fired `pagehide`. When it goes into the back/forward cache and a `clearOlder` of this store
     * waits for it, the call's request (queued while that page lived) is never granted and Chromium does not drop the
     * page (facts S3.3b, S3.3d): a NEW request takes its place, which Chromium grants at once and drops the cached page
     * (S3.3c, S3.3e). The message comes before the page is in the cache, so the store asks again after each wait of
     * `RENEW_DELAYS_MS` until the lock is granted, no call waits for that owner, or the page came back (`shown`). A page
     * that unloads releases its lock, and the queued request gets it.
     */
    private renew(other: string, persisted: boolean, attempt: number): void {
        this.stopRenewal(other)
        if (this.closed || !persisted || ![...this.waiters].some((waiter) => waiter.asked.has(other))) return
        this.watch(other, true)
        const delay = RENEW_DELAYS_MS[Math.min(attempt, RENEW_DELAYS_MS.length - 1)] ?? 5000
        this.renewals.set(
            other,
            setTimeout(() => {
                this.renewals.delete(other)
                this.renew(other, true, attempt + 1)
            }, delay)
        )
    }

    private stopRenewal(other: string): void {
        const timer = this.renewals.get(other)
        if (timer === undefined) return
        clearTimeout(timer)
        this.renewals.delete(other)
    }

    /**
     * Gives every entry of `other` to this owner, and hands them on: to a waiting `clearOlder` with an entry below its
     * number (spec corrections 21 and 22), else to the `onAdopted` listeners. The caller holds `other`'s lock.
     */
    private async takeOver(other: string): Promise<void> {
        const moved = await this.move(other)
        if (moved.length === 0) return
        const waiter = [...this.waiters].find((each) => moved.some((entry) => entry.n < each.n))
        if (waiter === undefined) {
            this.adopt(moved)
            return
        }
        const below = moved.filter((entry) => entry.n < waiter.n)
        const above = moved.filter((entry) => entry.n >= waiter.n)
        waiter.adopted(below)
        if (above.length > 0) this.adopt(above)
        void this.recheck(waiter)
    }

    /** Gives every entry of `other` to this owner in one transaction; resolves with them in `n` order. */
    private move(other: string): Promise<StoredEntry[]> {
        return inTransaction(this.db, ['entries'], 'readwrite', async (tx) => {
            const store = tx.objectStore('entries')
            const records = (await request(store.index('owner').getAll(other))).map(asRecord)
            const moved: StoredEntry[] = []
            for (const record of records) {
                const updated = { ...record, owner: this.owner }
                store.put(updated)
                moved.push(toEntry(updated))
            }
            return moved.sort((a, b) => a.n - b.n)
        })
    }

    private adopt(entries: StoredEntry[]): void {
        for (const listener of [...this.listeners]) listener(entries.map((entry) => ({ ...entry })))
    }

    async durable(): Promise<boolean | null> {
        this.guard()
        if (!('storage' in navigator) || typeof navigator.storage.persisted !== 'function') return null
        return navigator.storage.persisted()
    }

    async load(): Promise<{ entries: StoredEntry[]; refused: RefusedWrite[]; limits: StoredLimits | null }> {
        this.guard()
        const all = await inTransaction(this.db, ['entries'], 'readonly', (tx) => request(tx.objectStore('entries').getAll()))
        const others = new Set(all.map((record) => toEntry(record).owner).filter((owner) => owner !== this.owner))
        for (const other of others) {
            // A lock that comes with `ifAvailable` is of a dead owner (or of a page that the cache then drops).
            await navigator.locks.request(ownerLock(this.scope, other), { ifAvailable: true }, async (lock) => {
                if (lock !== null) await this.move(other)
            })
        }
        return inTransaction(this.db, ['entries', 'refused', 'meta'], 'readonly', async (tx) => {
            const mine = await request(tx.objectStore('entries').index('owner').getAll(this.owner))
            const refused = await request(tx.objectStore('refused').getAll())
            const limits: unknown = await request(tx.objectStore('meta').get('limits'))
            return {
                entries: mine.map(toEntry).sort((a, b) => a.n - b.n),
                refused: inRefusalOrder(refused.map(toRefused)).map((each) => each.refused),
                limits: limits === undefined ? null : toLimits(limits),
            }
        })
    }

    async add(entry: NewEntry): Promise<number> {
        this.guard()
        const record = {
            owner: this.owner,
            key: entry.key,
            ops: entry.ops,
            mutations: entry.mutations,
            createdAt: entry.createdAt,
            sentUnder: entry.sentUnder,
            bytes: entry.bytes,
            heldFor: null,
        }
        const key = await inTransaction(this.db, ['entries'], 'readwrite', (tx) => request(tx.objectStore('entries').add(record)))
        if (typeof key !== 'number') throw new Error('the queue store gave no number for an entry')
        return key
    }

    async markSent(ns: number[], sentUnder: number | null): Promise<void> {
        this.guard()
        await inTransaction(this.db, ['entries'], 'readwrite', async (tx) => {
            const store = tx.objectStore('entries')
            for (const n of ns) {
                const found: unknown = await request(store.get(n))
                if (found === undefined) continue
                const record = asRecord(found)
                if (sentUnder === null || field(record, 'sentUnder') === null) store.put({ ...record, sentUnder })
            }
        })
    }

    async markHeld(n: number, heldFor: string | null): Promise<void> {
        this.guard()
        await inTransaction(this.db, ['entries'], 'readwrite', async (tx) => {
            const store = tx.objectStore('entries')
            const found: unknown = await request(store.get(n))
            if (found !== undefined) store.put({ ...asRecord(found), heldFor })
        })
    }

    clearOlder(n: number, adopted: (entries: StoredEntry[]) => void): Promise<void> {
        if (this.closed) return Promise.reject(closedError())
        return new Promise((resolve, reject) => {
            const waiter: Waiter = { n, adopted, resolve, reject, asked: new Set(), busy: false, again: false }
            this.waiters.add(waiter)
            void this.recheck(waiter)
        })
    }

    /**
     * Reads the older entries of other owners for `waiter` (spec decision 33, corrections 21 to 23). For each owner of
     * one, the call makes one NEW lock request (a request queued before does not count: facts S3.3b, S3.3d), which takes
     * the place of the store's request for that owner. With none left, the call resolves. Its requests stay only as the
     * store's one request for each living owner (the watch of `start`): no request of a call is left over (correction 23).
     */
    private async recheck(waiter: Waiter): Promise<void> {
        if (waiter.busy) {
            waiter.again = true
            return
        }
        waiter.busy = true
        try {
            do {
                waiter.again = false
                if (!this.waiters.has(waiter)) return
                const older = await inTransaction(this.db, ['entries'], 'readonly', (tx) =>
                    request(tx.objectStore('entries').getAll(IDBKeyRange.upperBound(waiter.n, true)))
                )
                const owners = new Set(older.map((record) => toEntry(record).owner).filter((owner) => owner !== this.owner))
                // An owner that holds no older entry now is no longer asked for: its renewals end (`renew` checks `asked`).
                for (const owner of [...waiter.asked]) {
                    if (!owners.has(owner)) waiter.asked.delete(owner)
                }
                if (owners.size === 0) {
                    this.waiters.delete(waiter)
                    waiter.resolve()
                    return
                }
                for (const owner of owners) {
                    if (waiter.asked.has(owner)) continue
                    waiter.asked.add(owner)
                    this.watch(owner, true)
                }
            } while (waiter.again)
        } catch (error) {
            this.waiters.delete(waiter)
            waiter.reject(error instanceof Error ? error : new Error(String(error)))
        } finally {
            waiter.busy = false
        }
    }

    async settle(n: number, refused: RefusedWrite | null): Promise<RefusedWrite[]> {
        this.guard()
        const dropped = await inTransaction(this.db, ['entries', 'refused', 'meta'], 'readwrite', async (tx) => {
            tx.objectStore('entries').delete(n)
            if (refused === null) return []
            const meta = tx.objectStore('meta')
            const counted: unknown = await request(meta.get('refusedCount'))
            const at = (typeof counted === 'number' ? counted : 0) + 1
            meta.put(at, 'refusedCount')
            const store = tx.objectStore('refused')
            store.put({ ...refused, at })
            const all = inRefusalOrder((await request(store.getAll())).map(toRefused))
            const over = all.slice(0, Math.max(0, all.length - MAX_REFUSED))
            for (const each of over) store.delete(each.refused.key)
            return over.map((each) => each.refused)
        })
        this.channel?.postMessage({ type: 'settled', owner: this.owner })
        for (const waiter of [...this.waiters]) void this.recheck(waiter)
        return dropped
    }

    async dismiss(key: string): Promise<void> {
        this.guard()
        await inTransaction(this.db, ['refused'], 'readwrite', async (tx) => {
            tx.objectStore('refused').delete(key)
        })
    }

    async setLimits(limits: StoredLimits): Promise<void> {
        this.guard()
        await inTransaction(this.db, ['meta'], 'readwrite', async (tx) => {
            tx.objectStore('meta').put({ maxFrameBytes: limits.maxFrameBytes, writeKeyRetentionSeconds: limits.writeKeyRetentionSeconds }, 'limits')
        })
    }

    async markClear(): Promise<void> {
        this.guard()
        await inTransaction(this.db, ['meta'], 'readwrite', async (tx) => {
            tx.objectStore('meta').put(true, 'clear')
        })
    }

    async clearPending(): Promise<boolean> {
        this.guard()
        const mark: unknown = await inTransaction(this.db, ['meta'], 'readonly', (tx) => request(tx.objectStore('meta').get('clear')))
        return mark !== undefined
    }

    onAdopted(listener: (entries: StoredEntry[]) => void): () => void {
        this.listeners.add(listener)
        return () => this.listeners.delete(listener)
    }

    async destroy(): Promise<void> {
        this.guard()
        // The locks of this owner go only after the delete: the delete closes every other open store of the scope first
        // (`versionchange`), so a waiting `clearOlder` there rejects with the closed error. A lock that went first let
        // such a store adopt this owner's entries and resolve its `clearOlder` (seen in Firefox, contract case 25).
        this.end(false)
        try {
            await deleteDatabase(this.name)
        } finally {
            this.releaseLocks()
        }
    }

    close(): void {
        if (this.closed) return
        this.end()
    }

    /** Ends the store: its waits reject, its requests end, the channel and the database close, the locks go (`release`). */
    private end(release = true): void {
        if (this.closed) return
        this.closed = true
        if (typeof removeEventListener === 'function') {
            removeEventListener('pagehide', this.hide)
            removeEventListener('pageshow', this.show)
        }
        for (const timer of this.renewals.values()) clearTimeout(timer)
        this.renewals.clear()
        for (const waiter of [...this.waiters]) {
            this.waiters.delete(waiter)
            waiter.reject(closedError())
        }
        for (const abort of this.watched.values()) abort.abort()
        this.watched.clear()
        this.channel?.close()
        this.db.close()
        if (release) this.releaseLocks()
    }

    private releaseLocks(): void {
        for (const each of this.holds.splice(0)) {
            releasing.add(each.released)
            each.released.then(
                () => releasing.delete(each.released),
                () => releasing.delete(each.released)
            )
            each.release()
        }
    }
}

function toLimits(value: unknown): StoredLimits {
    const record = asRecord(value)
    return { maxFrameBytes: numberOf(record, 'maxFrameBytes'), writeKeyRetentionSeconds: numberOf(record, 'writeKeyRetentionSeconds') }
}

/** A store of a private memory storage, for a browser with no `indexedDB` or no `navigator.locks`. */
class Unavailable implements QueueStore {
    readonly mode = 'memory'
    readonly notices: readonly QueueNotice[] = [{ code: 'queue_unavailable', entries: 0 }]

    constructor(private readonly inner: QueueStore) {}

    get documents() {
        return this.inner.documents
    }

    durable() {
        return this.inner.durable()
    }
    load() {
        return this.inner.load()
    }
    add(entry: NewEntry) {
        return this.inner.add(entry)
    }
    markSent(ns: number[], sentUnder: number | null) {
        return this.inner.markSent(ns, sentUnder)
    }
    markHeld(n: number, heldFor: string | null) {
        return this.inner.markHeld(n, heldFor)
    }
    clearOlder(n: number, adopted: (entries: StoredEntry[]) => void) {
        return this.inner.clearOlder(n, adopted)
    }
    settle(n: number, refused: RefusedWrite | null) {
        return this.inner.settle(n, refused)
    }
    dismiss(key: string) {
        return this.inner.dismiss(key)
    }
    setLimits(limits: StoredLimits) {
        return this.inner.setLimits(limits)
    }
    onAdopted(listener: (entries: StoredEntry[]) => void) {
        return this.inner.onAdopted(listener)
    }
    markClear() {
        return this.inner.markClear()
    }
    clearPending() {
        return this.inner.clearPending()
    }
    destroy() {
        return this.inner.destroy()
    }
    close() {
        this.inner.close()
    }
}

/** Parses a database name of the queue: `ferrobase-queue-v<format>:<server>:<user>` (a user id has no `:`). */
function parseName(name: string): { format: number; server: string; user: string } | null {
    const head = `${PREFIX}-v`
    if (!name.startsWith(head)) return null
    const rest = name.slice(head.length)
    const first = rest.indexOf(':')
    const last = rest.lastIndexOf(':')
    if (first <= 0 || last <= first) return null
    const format = Number(rest.slice(0, first))
    if (!Number.isInteger(format)) return null
    return { format, server: rest.slice(first + 1, last), user: rest.slice(last + 1) }
}

/**
 * Deletes each queue database of `user` for a server on the host of `base`, in each format: after an account delete no
 * id of the user stays, also with no open connection (G147). A store of another tab that is open closes itself at the
 * delete. Where `indexedDB.databases()` is missing, the databases cannot be found, and they stay.
 */
export async function deleteQueuesOf(user: string, base: string): Promise<void> {
    if (typeof indexedDB === 'undefined' || typeof indexedDB.databases !== 'function') return
    const host = new URL(base).host
    const deletes: Promise<void>[] = []
    for (const { name } of await indexedDB.databases()) {
        if (name === undefined) continue
        const parsed = parseName(name)
        // The server of a queue is the sync URL (`ws:` or `wss:`), which a page can give relative to its own.
        if (parsed === null || parsed.user !== user) continue
        let server: URL
        try {
            server = new URL(parsed.server, base)
        } catch (error) {
            // A name that no client of this module made: the other databases still go.
            globalThis.reportError?.(error)
            continue
        }
        if (server.host === host) deletes.push(deleteDatabase(name))
    }
    await Promise.all(deletes)
}

/** Deletes the stores of this scope in another format, and the stores of other users of the server that no store holds. */
async function cleanUp(scope: QueueScope, format: number): Promise<QueueNotice[]> {
    const notices: QueueNotice[] = []
    for (const listed of await indexedDB.databases()) {
        const name = listed.name
        if (name === undefined) continue
        const parsed = parseName(name)
        if (parsed === null || parsed.server !== scope.server) continue
        if (parsed.user === scope.user && parsed.format !== format) {
            const db = await openDatabase(name, false)
            const count = await countEntries(db)
            db.close()
            await deleteDatabase(name)
            if (count > 0) notices.push({ code: 'queue_format', entries: count })
        } else if (parsed.user !== scope.user && parsed.format === format) {
            const count = await navigator.locks.request(
                scopeLock({ server: parsed.server, user: parsed.user }),
                { mode: 'exclusive', ifAvailable: true },
                async (lock): Promise<number | null> => {
                    // No lock: a store of that user is open (another account in another tab).
                    if (lock === null) return null
                    const db = await openDatabase(name, false)
                    const entries = await countEntries(db)
                    db.close()
                    await deleteDatabase(name)
                    return entries
                }
            )
            if (count !== null && count > 0) notices.push({ code: 'queue_purged', entries: count })
        }
    }
    return notices
}

/** The queue storage of a browser: IndexedDB, with Web Locks for the owners. */
export function indexedDbQueue(): QueueStorage {
    return indexedDbQueueOfFormat(QUEUE_FORMAT)
}

/** `indexedDbQueue` with another stored format: for the tests of a change of format only. The package does not export it (src/index.ts). */
export function indexedDbQueueOfFormat(format: number): QueueStorage {
    return {
        async open(scope: QueueScope, owner: string): Promise<QueueStore> {
            if (typeof indexedDB === 'undefined' || typeof navigator === 'undefined' || !('locks' in navigator)) {
                return new Unavailable(await memoryQueue().open(scope, owner))
            }
            await Promise.all([...releasing])
            const holds = [await hold(scopeLock(scope), 'shared'), await hold(ownerLock(scope, owner), 'exclusive')]
            try {
                const notices = await cleanUp(scope, format)
                const name = databaseName(format, scope)
                const db = await openDatabase(name, true)
                const store = new IdbStore(name, scope, owner, db, holds, notices)
                await store.start()
                return store
            } catch (error) {
                for (const each of holds) each.release()
                throw error
            }
        },
        // Each store holds its own database connection and locks; the storage object keeps nothing open.
        async close(): Promise<void> {},
    }
}
