// A `QueueStorage` in memory (sync 2c spec, section 8): for the tests, and for a platform with no usable storage. Each
// `connect` that gets the same object shares its stores, as the tabs of one origin share IndexedDB: an owner is "open"
// while its store is open, and its entries go to another owner when it closes. This module imports nothing from npm.

import {
    MAX_REFUSED,
    type DocumentTable,
    type NewEntry,
    type QueueNotice,
    type QueueScope,
    type QueueStorage,
    type QueueStore,
    type RefusedWrite,
    type StoredDocument,
    type StoredEntry,
    type StoredLimits,
} from './queue-storage.ts'

/** The documents of a scope in memory. */
export function memoryDocuments(documents: Map<string, StoredDocument>, guard: () => void = () => {}): DocumentTable {
    const copyOf = (id: string) => {
        const found = documents.get(id)
        return found === undefined ? null : { ...found }
    }
    return {
        async get(id) {
            guard()
            return copyOf(id)
        },
        async change(id, next) {
            guard()
            const changed = next(copyOf(id))
            if (changed === null) documents.delete(id)
            else documents.set(id, changed)
        },
        async recoverable() {
            guard()
            const found = [...documents.values()].filter((each) => each.recoverable)
            return found.sort((a, b) => a.id.localeCompare(b.id)).map((each) => ({ ...each }))
        },
    }
}

interface Waiter {
    store: MemoryStore
    n: number
    adopted(entries: StoredEntry[]): void
    resolve(): void
    reject(error: Error): void
}

interface Scope {
    server: string
    user: string
    /** By number; the insertion order is the number order. */
    entries: Map<number, StoredEntry>
    /** Oldest first: by `refusedAt`, then by the order of their `settle`. */
    refused: RefusedWrite[]
    limits: StoredLimits | null
    documents: Map<string, StoredDocument>
    /** The mark of `markClear`. */
    clear: boolean
    next: number
    open: Map<string, MemoryStore>
    waiters: Set<Waiter>
}

const copy = (entry: StoredEntry): StoredEntry => ({ ...entry })

function inOrder(entries: Iterable<StoredEntry>): StoredEntry[] {
    return [...entries].sort((a, b) => a.n - b.n).map(copy)
}

/** Gives every entry of `owner` to `to`, and returns them. */
function move(scope: Scope, owner: string, to: string): StoredEntry[] {
    const moved: StoredEntry[] = []
    for (const entry of scope.entries.values()) {
        if (entry.owner === owner) {
            entry.owner = to
            moved.push(entry)
        }
    }
    return moved
}

/**
 * Gives entries that a `clearOlder` adopted to its store at once (spec corrections 21 and 22): the ones below the waiter's
 * number to its `adopted` callback, the others to the store's `onAdopted` listeners.
 */
function give(waiter: Waiter, moved: StoredEntry[]): void {
    const below = inOrder(moved.filter((entry) => entry.n < waiter.n))
    const above = inOrder(moved.filter((entry) => entry.n >= waiter.n))
    if (below.length > 0) waiter.adopted(below)
    if (above.length > 0) waiter.store.adopt(above)
}

/**
 * Settles each `clearOlder` of the scope that can settle. The entries of an owner that is not open become the waiter's
 * at once; the waiter then waits only for the older entries of open owners.
 */
function wake(scope: Scope): void {
    for (const waiter of [...scope.waiters]) {
        if (!scope.waiters.has(waiter)) continue
        const me = waiter.store.owner
        const blocking = new Set<string>()
        for (const entry of scope.entries.values()) {
            if (entry.n < waiter.n && entry.owner !== me) blocking.add(entry.owner)
        }
        for (const owner of [...blocking]) {
            if (!scope.open.has(owner)) {
                give(waiter, move(scope, owner, me))
                blocking.delete(owner)
            }
        }
        if (blocking.size === 0) {
            scope.waiters.delete(waiter)
            waiter.resolve()
        }
    }
}

class MemoryStore implements QueueStore {
    readonly mode = 'memory'
    readonly documents: DocumentTable = {
        get: (id) => this.table().get(id),
        change: (id, next) => this.table().change(id, next),
        recoverable: () => this.table().recoverable(),
    }
    readonly notices: readonly QueueNotice[]
    private closed = false
    private readonly listeners = new Set<(entries: StoredEntry[]) => void>()

    constructor(
        private readonly scopes: Map<string, Scope>,
        private readonly name: string,
        private readonly scope: Scope,
        readonly owner: string,
        notices: QueueNotice[]
    ) {
        this.notices = notices
    }

    private guard(): void {
        if (this.closed) throw new Error('the queue store is closed')
    }

    private table(): DocumentTable {
        return memoryDocuments(this.scope.documents, () => this.guard())
    }

    async durable(): Promise<boolean | null> {
        this.guard()
        return null
    }

    async load(): Promise<{ entries: StoredEntry[]; refused: RefusedWrite[]; limits: StoredLimits | null }> {
        this.guard()
        const { scope } = this
        const mine: StoredEntry[] = []
        for (const entry of scope.entries.values()) {
            if (entry.owner !== this.owner && scope.open.has(entry.owner)) continue
            entry.owner = this.owner
            mine.push(entry)
        }
        return {
            entries: inOrder(mine),
            refused: scope.refused.map((each) => ({ ...each })),
            limits: scope.limits === null ? null : { ...scope.limits },
        }
    }

    async add(entry: NewEntry): Promise<number> {
        this.guard()
        const n = this.scope.next++
        this.scope.entries.set(n, { ...entry, n, owner: this.owner, heldFor: null })
        return n
    }

    async markHeld(n: number, heldFor: string | null): Promise<void> {
        this.guard()
        const entry = this.scope.entries.get(n)
        if (entry !== undefined) entry.heldFor = heldFor
    }

    async markSent(ns: number[], sentUnder: number | null): Promise<void> {
        this.guard()
        for (const n of ns) {
            const entry = this.scope.entries.get(n)
            if (entry !== undefined && (sentUnder === null || entry.sentUnder === null)) entry.sentUnder = sentUnder
        }
    }

    clearOlder(n: number, adopted: (entries: StoredEntry[]) => void): Promise<void> {
        if (this.closed) return Promise.reject(new Error('the queue store is closed'))
        return new Promise((resolve, reject) => {
            this.scope.waiters.add({ store: this, n, adopted, resolve, reject })
            wake(this.scope)
        })
    }

    async settle(n: number, refused: RefusedWrite | null): Promise<RefusedWrite[]> {
        this.guard()
        const { scope } = this
        scope.entries.delete(n)
        const dropped: RefusedWrite[] = []
        if (refused !== null) {
            const list = scope.refused.filter((each) => each.key !== refused.key)
            // After every write of the same or an earlier time: the order of the settles.
            const at = list.findIndex((each) => each.refusedAt > refused.refusedAt)
            list.splice(at === -1 ? list.length : at, 0, { ...refused })
            while (list.length > MAX_REFUSED) {
                const oldest = list.shift()
                if (oldest !== undefined) dropped.push(oldest)
            }
            scope.refused = list
        }
        wake(scope)
        return dropped
    }

    async dismiss(key: string): Promise<void> {
        this.guard()
        this.scope.refused = this.scope.refused.filter((each) => each.key !== key)
    }

    async setLimits(limits: StoredLimits): Promise<void> {
        this.guard()
        this.scope.limits = { ...limits }
    }

    onAdopted(listener: (entries: StoredEntry[]) => void): () => void {
        this.listeners.add(listener)
        return () => this.listeners.delete(listener)
    }

    async markClear(): Promise<void> {
        this.guard()
        this.scope.clear = true
    }

    async clearPending(): Promise<boolean> {
        this.guard()
        return this.scope.clear
    }

    async destroy(): Promise<void> {
        this.guard()
        const { scope } = this
        // A sign-out ends the user's queue everywhere: every other open store of the scope closes too (one meaning in
        // the three storages).
        for (const other of [...scope.open.values()]) {
            if (other !== this) other.end()
        }
        scope.entries.clear()
        scope.refused = []
        scope.limits = null
        scope.documents.clear()
        scope.clear = false
        this.end()
        if (scope.open.size === 0 && this.scopes.get(this.name) === scope) this.scopes.delete(this.name)
        wake(scope)
    }

    close(): void {
        if (this.closed) return
        this.end()
        const { scope } = this
        // A `clearOlder` that waits for an entry of this owner gets all of its entries; else one other open store does.
        const waiter = [...scope.waiters].find((each) => [...scope.entries.values()].some((entry) => entry.owner === this.owner && entry.n < each.n))
        if (waiter !== undefined) {
            give(waiter, move(scope, this.owner, waiter.store.owner))
        } else {
            const [heir] = scope.open.values()
            if (heir !== undefined) {
                const moved = move(scope, this.owner, heir.owner)
                if (moved.length > 0) heir.adopt(inOrder(moved))
            }
        }
        wake(scope)
    }

    private end(): void {
        this.closed = true
        if (this.scope.open.get(this.owner) === this) this.scope.open.delete(this.owner)
        for (const waiter of [...this.scope.waiters]) {
            if (waiter.store === this) {
                this.scope.waiters.delete(waiter)
                waiter.reject(new Error('the queue store is closed'))
            }
        }
    }

    /** Calls the `onAdopted` listeners. */
    adopt(entries: StoredEntry[]): void {
        for (const listener of [...this.listeners]) listener(entries.map(copy))
    }
}

/** A storage in memory: lost at a reload. Every `connect` that gets the same object shares its stores, as the tabs of one origin share IndexedDB. */
export function memoryQueue(): QueueStorage {
    const scopes = new Map<string, Scope>()
    return {
        async open(scope: QueueScope, owner: string): Promise<QueueStore> {
            const notices: QueueNotice[] = []
            for (const [name, other] of [...scopes]) {
                if (other.server !== scope.server || other.user === scope.user || other.open.size > 0) continue
                scopes.delete(name)
                if (other.entries.size > 0) notices.push({ code: 'queue_purged', entries: other.entries.size })
            }
            const name = `${scope.server}\n${scope.user}`
            let found = scopes.get(name)
            if (found === undefined) {
                found = {
                    server: scope.server,
                    user: scope.user,
                    entries: new Map(),
                    refused: [],
                    limits: null,
                    documents: new Map(),
                    clear: false,
                    next: 1,
                    open: new Map(),
                    waiters: new Set(),
                }
                scopes.set(name, found)
            }
            const store = new MemoryStore(scopes, name, found, owner, notices)
            found.open.set(owner, store)
            return store
        },
        // Nothing is kept open outside the stores: the data stays for a later `open`.
        async close(): Promise<void> {},
    }
}
