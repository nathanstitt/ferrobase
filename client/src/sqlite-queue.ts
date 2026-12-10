// A `QueueStorage` on SQLite (sync 2c spec, section 8, "Native: SQLite"), through a small driver: `sqliteQueue(open)` on
// `@op-engineering/op-sqlite` for native apps, and `sqlQueue(driver)` for any binding (the tests use Node's SQLite). This
// module imports nothing from npm: the binding is given by the app.
//
// The storage object keeps one connection for each scope file, shared by its stores, and runs its operations one after
// another (a promise chain). So no other connection writes a file between a read and a write of one transaction, and
// the binding's deferred `BEGIN` (facts S4.0) is enough: the adapter never issues its own `BEGIN IMMEDIATE` for its
// operations. One storage object holds a directory while it has an open store: a second object on the same directory
// (in this process: a registry by location; in another process: the index file is held in SQLite's exclusive locking
// mode) is refused at once. Else the second object would take the entries of a living owner of the first, or delete a
// file that the first holds open.

import type { WriteOp } from './protocol.ts'
import {
    MAX_REFUSED,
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

export type SqlValue = string | number | null

export interface SqlRunner {
    /** Runs one statement. `rows`: the result rows by column name. `insertId`: the row id of an INSERT, else null. */
    run(sql: string, params?: readonly SqlValue[]): Promise<{ rows: Record<string, SqlValue>[]; insertId: number | null }>
}

export interface SqlDatabase extends SqlRunner {
    /** Runs `work` in one transaction (`BEGIN`, deferred, as op-sqlite's `transaction` issues `BEGIN TRANSACTION`: facts S4.0; `COMMIT`; `ROLLBACK` when it throws), and resolves after the commit. */
    transaction<T>(work: (tx: SqlRunner) => Promise<T>): Promise<T>
    close(): Promise<void>
}

export interface SqlDriver {
    /** The directory of the files (any text that names it): two storage objects of one location are not open at the same time. */
    readonly location: string
    /** Opens (and makes) the database file `name` in the app's own data directory. */
    open(name: string): Promise<SqlDatabase>
    /** Deletes the closed database file `name`; a file that is not there is nothing. */
    delete(name: string): Promise<void>
}

const indexName = (format: number) => `ferrobase-queue-v${format}-index.sqlite`
const scopeName = (format: number, id: number) => `ferrobase-queue-v${format}-${id}.sqlite`

const SCOPE_SETUP = [
    'PRAGMA journal_mode = WAL',
    'PRAGMA synchronous = FULL',
    'CREATE TABLE IF NOT EXISTS entries (n INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL, key TEXT NOT NULL UNIQUE, ops TEXT NOT NULL, mutations TEXT NOT NULL, created_at INTEGER NOT NULL, sent_under INTEGER, bytes INTEGER NOT NULL, held_for TEXT)',
    'CREATE TABLE IF NOT EXISTS refused (seq INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL UNIQUE, ops TEXT NOT NULL, code TEXT NOT NULL, message TEXT NOT NULL, created_at INTEGER NOT NULL, refused_at INTEGER NOT NULL)',
    'CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)',
]

// The index file: held in exclusive locking mode for the life of the storage object's claim, so that no other process
// opens the same directory (the exclusive lock is taken by `BEGIN EXCLUSIVE` and kept after the commit in this mode).
const INDEX_SETUP = [
    'PRAGMA locking_mode = EXCLUSIVE',
    'PRAGMA journal_mode = WAL',
    'PRAGMA synchronous = FULL',
    'CREATE TABLE IF NOT EXISTS scopes (id INTEGER PRIMARY KEY AUTOINCREMENT, server TEXT NOT NULL, user TEXT NOT NULL, UNIQUE (server, user))',
    'BEGIN EXCLUSIVE',
    'COMMIT',
]

/** The storage object of each location that holds it, in this process. */
const claims = new Map<string, SqlStorage>()

function heldError(location: string, detail?: string): Error {
    const why = detail === undefined ? '' : ` (${detail})`
    return new Error(`another queue storage holds the files of this directory${why}; use one storage object for ${location}, in one process`)
}

const ENTRY_COLUMNS = 'n, owner, key, ops, mutations, created_at, sent_under, bytes, held_for'
const REFUSED_COLUMNS = 'seq, key, ops, code, message, created_at, refused_at'

function text(value: SqlValue | undefined, column: string): string {
    if (typeof value !== 'string') throw new Error(`the queue store has no text in the column ${column}`)
    return value
}

function number(value: SqlValue | undefined, column: string): number {
    if (typeof value !== 'number') throw new Error(`the queue store has no number in the column ${column}`)
    return value
}

function toEntry(row: Record<string, SqlValue>): StoredEntry {
    return {
        key: text(row.key, 'key'),
        ops: text(row.ops, 'ops'),
        mutations: text(row.mutations, 'mutations'),
        createdAt: number(row.created_at, 'created_at'),
        sentUnder: row.sent_under === null ? null : number(row.sent_under, 'sent_under'),
        bytes: number(row.bytes, 'bytes'),
        n: number(row.n, 'n'),
        owner: text(row.owner, 'owner'),
        heldFor: row.held_for === null ? null : text(row.held_for, 'held_for'),
    }
}

function toRefused(row: Record<string, SqlValue>): RefusedWrite {
    const ops: WriteOp[] = JSON.parse(text(row.ops, 'ops'))
    return {
        key: text(row.key, 'key'),
        ops,
        code: text(row.code, 'code'),
        message: text(row.message, 'message'),
        createdAt: number(row.created_at, 'created_at'),
        refusedAt: number(row.refused_at, 'refused_at'),
    }
}

function toLimits(value: string): StoredLimits {
    const parsed: unknown = JSON.parse(value)
    if (typeof parsed === 'object' && parsed !== null && 'maxFrameBytes' in parsed && 'writeKeyRetentionSeconds' in parsed) {
        const { maxFrameBytes, writeKeyRetentionSeconds } = parsed
        if (typeof maxFrameBytes === 'number' && typeof writeKeyRetentionSeconds === 'number') return { maxFrameBytes, writeKeyRetentionSeconds }
    }
    throw new Error('the queue store holds limits of another form')
}

/** Whether the database has the table `name`. */
async function hasTable(db: SqlRunner, name: string): Promise<boolean> {
    const { rows } = await db.run("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?", [name])
    return rows.length > 0
}

async function countEntries(db: SqlRunner): Promise<number> {
    if (!(await hasTable(db, 'entries'))) return 0
    const { rows } = await db.run('SELECT COUNT(*) AS count FROM entries')
    return number(rows[0]?.count, 'count')
}

interface Waiter {
    store: SqlStore
    n: number
    adopted(entries: StoredEntry[]): void
    resolve(): void
    reject(error: Error): void
}

interface ScopeState {
    id: number
    file: string
    db: SqlDatabase
    open: Map<string, SqlStore>
    waiters: Set<Waiter>
}

class SqlStorage implements QueueStorage {
    private chain: Promise<unknown> = Promise.resolve()
    private index: SqlDatabase | null = null
    private readonly scopes = new Map<number, ScopeState>()
    readonly driver: SqlDriver
    readonly format: number

    // Plain fields, not parameter properties: Node runs this module with type stripping only (a test runs it in a child process).
    constructor(driver: SqlDriver, format: number) {
        this.driver = driver
        this.format = format
    }

    /** Runs `work` after every earlier operation of this storage object. `work` never calls `serial` itself. */
    serial<T>(work: () => Promise<T>): Promise<T> {
        const result = this.chain.then(work)
        this.chain = result.then(
            () => undefined,
            () => undefined
        )
        return result
    }

    /** True while a store of this object is open. */
    hasOpenStores(): boolean {
        return [...this.scopes.values()].some((state) => state.open.size > 0)
    }

    /** With no open store: closes the index connection and lets the directory go, after the operations that wait. */
    close(): Promise<void> {
        return this.serial(() => this.releaseIfIdle())
    }

    open(scope: QueueScope, owner: string): Promise<QueueStore> {
        return this.serial(async () => {
            try {
                return await this.openStore(scope, owner)
            } catch (error) {
                // A failed open leaves no store: with no other open store the object lets the directory go (the
                // exclusive index file and the claim), as a close would.
                await this.releaseIfIdle().catch(() => undefined)
                throw error
            }
        })
    }

    private async openStore(scope: QueueScope, owner: string): Promise<QueueStore> {
        const notices: QueueNotice[] = []
        const index = this.index ?? (await this.start(notices))
        const others = await index.run('SELECT id FROM scopes WHERE server = ? AND user <> ?', [scope.server, scope.user])
        for (const row of others.rows) {
            const id = number(row.id, 'id')
            const state = this.scopes.get(id)
            if (state !== undefined && state.open.size > 0) continue
            if (state !== undefined) await this.drop(state)
            const file = scopeName(this.format, id)
            const db = await this.driver.open(file)
            const count = await countEntries(db)
            await db.close()
            await this.driver.delete(file)
            await index.run('DELETE FROM scopes WHERE id = ?', [id])
            if (count > 0) notices.push({ code: 'queue_purged', entries: count })
        }
        const found = await index.run('SELECT id FROM scopes WHERE server = ? AND user = ?', [scope.server, scope.user])
        const known = found.rows[0]?.id
        const id =
            known === undefined
                ? ((await index.run('INSERT INTO scopes (server, user) VALUES (?, ?)', [scope.server, scope.user])).insertId ?? -1)
                : number(known, 'id')
        if (id < 0) throw new Error('the queue index gave no scope number')
        const state = this.scopes.get(id) ?? (await this.openScope(id))
        const store = new SqlStore(this, state, owner, notices)
        state.open.set(owner, store)
        return store
    }

    /**
     * The first open (or the first after the object let the directory go): claims the directory, opens the index in
     * exclusive locking mode, then deletes the stores of older formats.
     */
    private async start(notices: QueueNotice[]): Promise<SqlDatabase> {
        const { location } = this.driver
        for (let holder = claims.get(location); holder !== undefined && holder !== this; holder = claims.get(location)) {
            if (holder.hasOpenStores()) throw heldError(location)
            // The holder has no open store: it lets the directory go after its queued work.
            await holder.serial(() => holder.releaseIfIdle())
        }
        claims.set(location, this)
        let opened: SqlDatabase | null = null
        try {
            opened = await this.driver.open(indexName(this.format))
            for (const statement of INDEX_SETUP) await opened.run(statement)
        } catch (error) {
            // The claim goes with the failed open (`open` lets the directory go).
            await opened?.close().catch(() => undefined)
            const detail = error instanceof Error ? error.message : String(error)
            // A lock of SQLite: another process holds the index file.
            if (/locked|busy/i.test(detail)) throw heldError(location, detail)
            throw error
        }
        const index = opened
        this.index = index
        for (let version = 1; version < this.format; version++) {
            const name = indexName(version)
            const old = await this.driver.open(name)
            let count = 0
            if (await hasTable(old, 'scopes')) {
                for (const row of (await old.run('SELECT id FROM scopes')).rows) {
                    const file = scopeName(version, number(row.id, 'id'))
                    const db = await this.driver.open(file)
                    count += await countEntries(db)
                    await db.close()
                    await this.driver.delete(file)
                }
            }
            await old.close()
            await this.driver.delete(name)
            if (count > 0) notices.push({ code: 'queue_format', entries: count })
        }
        return index
    }

    /** With no open store, closes every connection and lets the directory go (another storage object can then open it). */
    async releaseIfIdle(): Promise<void> {
        if (this.hasOpenStores()) return
        for (const state of [...this.scopes.values()]) {
            for (const waiter of [...state.waiters]) {
                state.waiters.delete(waiter)
                waiter.reject(new Error('the queue store is closed'))
            }
            await this.drop(state)
        }
        const index = this.index
        this.index = null
        await index?.close()
        if (claims.get(this.driver.location) === this) claims.delete(this.driver.location)
    }

    private async openScope(id: number): Promise<ScopeState> {
        const file = scopeName(this.format, id)
        const db = await this.driver.open(file)
        for (const statement of SCOPE_SETUP) await db.run(statement)
        const state: ScopeState = { id, file, db, open: new Map(), waiters: new Set() }
        this.scopes.set(id, state)
        return state
    }

    /** Closes the connection of a scope that no store holds. */
    async drop(state: ScopeState): Promise<void> {
        if (this.scopes.get(state.id) === state) this.scopes.delete(state.id)
        await state.db.close()
    }

    /** Deletes the file and the index row of a scope that no store holds. */
    async remove(state: ScopeState): Promise<void> {
        await this.drop(state)
        await this.driver.delete(state.file)
        await this.index?.run('DELETE FROM scopes WHERE id = ?', [state.id])
    }

    /** Gives every entry of `from` to `to` in one transaction, and returns them (owner `to`) in `n` order. */
    async move(state: ScopeState, from: string, to: string): Promise<StoredEntry[]> {
        return state.db.transaction(async (tx) => {
            const { rows } = await tx.run(`SELECT ${ENTRY_COLUMNS} FROM entries WHERE owner = ? ORDER BY n`, [from])
            await tx.run('UPDATE entries SET owner = ? WHERE owner = ?', [to, from])
            return rows.map((row) => ({ ...toEntry(row), owner: to }))
        })
    }

    /**
     * Settles each `clearOlder` of the scope that can settle. The entries of an owner that is not open become the waiter's
     * at once; the waiter then waits only for the older entries of open owners (spec corrections 21 and 22).
     */
    async wake(state: ScopeState): Promise<void> {
        for (const waiter of [...state.waiters]) {
            if (!state.waiters.has(waiter)) continue
            const me = waiter.store.owner
            try {
                const { rows } = await state.db.run('SELECT DISTINCT owner FROM entries WHERE n < ? AND owner <> ?', [waiter.n, me])
                let blocked = false
                for (const row of rows) {
                    const owner = text(row.owner, 'owner')
                    if (state.open.has(owner)) {
                        blocked = true
                        continue
                    }
                    give(waiter, await this.move(state, owner, me))
                }
                if (!blocked) {
                    state.waiters.delete(waiter)
                    waiter.resolve()
                }
            } catch (error) {
                state.waiters.delete(waiter)
                waiter.reject(error instanceof Error ? error : new Error(String(error)))
            }
        }
    }
}

/** Gives entries that a `clearOlder` adopted: the ones below its number to `adopted`, the others to `onAdopted`. */
function give(waiter: Waiter, moved: StoredEntry[]): void {
    const below = moved.filter((entry) => entry.n < waiter.n)
    const above = moved.filter((entry) => entry.n >= waiter.n)
    if (below.length > 0) waiter.adopted(below)
    if (above.length > 0) waiter.store.adopt(above)
}

class SqlStore implements QueueStore {
    readonly mode = 'persistent'
    private closed = false
    private readonly listeners = new Set<(entries: StoredEntry[]) => void>()
    private readonly storage: SqlStorage
    private readonly state: ScopeState
    readonly owner: string
    readonly notices: readonly QueueNotice[]

    constructor(storage: SqlStorage, state: ScopeState, owner: string, notices: readonly QueueNotice[]) {
        this.storage = storage
        this.state = state
        this.owner = owner
        this.notices = notices
    }

    private step<T>(work: (db: SqlDatabase) => Promise<T>): Promise<T> {
        if (this.closed) return Promise.reject(new Error('the queue store is closed'))
        return this.storage.serial(() => work(this.state.db))
    }

    durable(): Promise<boolean | null> {
        return this.step(async () => true)
    }

    load(): Promise<{ entries: StoredEntry[]; refused: RefusedWrite[]; limits: StoredLimits | null }> {
        return this.step(async (db) => {
            const entries = await db.transaction(async (tx) => {
                const owners = await tx.run('SELECT DISTINCT owner FROM entries')
                for (const row of owners.rows) {
                    const owner = text(row.owner, 'owner')
                    if (owner !== this.owner && !this.state.open.has(owner)) await tx.run('UPDATE entries SET owner = ? WHERE owner = ?', [this.owner, owner])
                }
                return (await tx.run(`SELECT ${ENTRY_COLUMNS} FROM entries WHERE owner = ? ORDER BY n`, [this.owner])).rows.map(toEntry)
            })
            const refused = (await db.run(`SELECT ${REFUSED_COLUMNS} FROM refused ORDER BY refused_at, seq`)).rows.map(toRefused)
            const stored = (await db.run('SELECT value FROM meta WHERE key = ?', ['limits'])).rows[0]?.value
            return { entries, refused, limits: stored === undefined ? null : toLimits(text(stored, 'value')) }
        })
    }

    add(entry: NewEntry): Promise<number> {
        return this.step(async (db) => {
            const n = await db.transaction(
                async (tx) =>
                    (
                        await tx.run('INSERT INTO entries (owner, key, ops, mutations, created_at, sent_under, bytes) VALUES (?, ?, ?, ?, ?, ?, ?)', [
                            this.owner,
                            entry.key,
                            entry.ops,
                            entry.mutations,
                            entry.createdAt,
                            entry.sentUnder,
                            entry.bytes,
                        ])
                    ).insertId
            )
            if (n === null) throw new Error('the queue store gave no number for an entry')
            return n
        })
    }

    markSent(ns: number[], sentUnder: number): Promise<void> {
        return this.step(async (db) => {
            await db.transaction(async (tx) => {
                for (const n of ns) await tx.run('UPDATE entries SET sent_under = ? WHERE n = ? AND sent_under IS NULL', [sentUnder, n])
            })
        })
    }

    markHeld(n: number, heldFor: string | null): Promise<void> {
        return this.step(async (db) => {
            await db.transaction(async (tx) => {
                await tx.run('UPDATE entries SET held_for = ? WHERE n = ?', [heldFor, n])
            })
        })
    }

    clearOlder(n: number, adopted: (entries: StoredEntry[]) => void): Promise<void> {
        if (this.closed) return Promise.reject(new Error('the queue store is closed'))
        return new Promise((resolve, reject) => {
            this.state.waiters.add({ store: this, n, adopted, resolve, reject })
            this.storage.serial(() => this.storage.wake(this.state)).catch(reject)
        })
    }

    settle(n: number, refused: RefusedWrite | null): Promise<RefusedWrite[]> {
        return this.step(async (db) => {
            const dropped = await db.transaction(async (tx) => {
                await tx.run('DELETE FROM entries WHERE n = ?', [n])
                if (refused === null) return []
                await tx.run('DELETE FROM refused WHERE key = ?', [refused.key])
                await tx.run('INSERT INTO refused (key, ops, code, message, created_at, refused_at) VALUES (?, ?, ?, ?, ?, ?)', [
                    refused.key,
                    JSON.stringify(refused.ops),
                    refused.code,
                    refused.message,
                    refused.createdAt,
                    refused.refusedAt,
                ])
                const count = number((await tx.run('SELECT COUNT(*) AS count FROM refused')).rows[0]?.count, 'count')
                if (count <= MAX_REFUSED) return []
                const oldest = (await tx.run(`SELECT ${REFUSED_COLUMNS} FROM refused ORDER BY refused_at, seq LIMIT ?`, [count - MAX_REFUSED])).rows
                for (const row of oldest) await tx.run('DELETE FROM refused WHERE seq = ?', [number(row.seq, 'seq')])
                return oldest.map(toRefused)
            })
            await this.storage.wake(this.state)
            return dropped
        })
    }

    dismiss(key: string): Promise<void> {
        return this.step(async (db) => {
            await db.run('DELETE FROM refused WHERE key = ?', [key])
        })
    }

    setLimits(limits: StoredLimits): Promise<void> {
        return this.step(async (db) => {
            const value = JSON.stringify({ maxFrameBytes: limits.maxFrameBytes, writeKeyRetentionSeconds: limits.writeKeyRetentionSeconds })
            await db.run('INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)', ['limits', value])
        })
    }

    onAdopted(listener: (entries: StoredEntry[]) => void): () => void {
        this.listeners.add(listener)
        return () => this.listeners.delete(listener)
    }

    /** Calls the `onAdopted` listeners. */
    adopt(entries: StoredEntry[]): void {
        for (const listener of [...this.listeners]) listener(entries.map((entry) => ({ ...entry })))
    }

    destroy(): Promise<void> {
        return this.step(async () => {
            const { state } = this
            // A sign-out ends the user's queue everywhere: every other open store of the scope closes too (one meaning
            // in the three storages), so the file can go.
            for (const other of [...state.open.values()]) {
                if (other !== this) other.end()
            }
            this.end()
            await this.storage.remove(state)
            await this.storage.releaseIfIdle()
        })
    }

    close(): void {
        if (this.closed) return
        this.end()
        const { state, owner } = this
        this.storage
            .serial(async () => {
                const mine = (await state.db.run('SELECT n FROM entries WHERE owner = ?', [owner])).rows.map((row) => number(row.n, 'n'))
                if (mine.length > 0) {
                    // A `clearOlder` that waits for an entry of this owner gets all of its entries; else one other open store does.
                    const waiter = [...state.waiters].find((each) => mine.some((n) => n < each.n))
                    const [heir] = state.open.values()
                    if (waiter !== undefined) {
                        give(waiter, await this.storage.move(state, owner, waiter.store.owner))
                    } else if (heir !== undefined) {
                        heir.adopt(await this.storage.move(state, owner, heir.owner))
                    }
                }
                await this.storage.wake(state)
                if (state.open.size === 0 && state.waiters.size === 0) await this.storage.drop(state)
                await this.storage.releaseIfIdle()
            })
            .catch(() => {
                // A failed hand-over leaves the entries with this owner: the next `load` of another owner takes them.
            })
    }

    private end(): void {
        this.closed = true
        if (this.state.open.get(this.owner) === this) this.state.open.delete(this.owner)
        for (const waiter of [...this.state.waiters]) {
            if (waiter.store === this) {
                this.state.waiters.delete(waiter)
                waiter.reject(new Error('the queue store is closed'))
            }
        }
    }
}

/** A queue storage on any SQLite binding. `format` is a test seam (`QUEUE_FORMAT` when left out). */
export function sqlQueue(driver: SqlDriver, format: number = QUEUE_FORMAT): QueueStorage {
    return new SqlStorage(driver, format)
}

/** The `open` of `@op-engineering/op-sqlite`, as far as the queue uses it (the facts file, row S4.0). */
export type OpSqliteOpen = (options: { name: string }) => OpSqliteDb

export interface OpSqliteDb {
    execute(query: string, params?: SqlValue[]): Promise<{ rows: Record<string, unknown>[]; insertId?: number }>
    transaction(work: (tx: { execute: OpSqliteDb['execute'] }) => Promise<void>): Promise<void>
    close(): void
    delete(): void
}

function cell(value: unknown): SqlValue {
    if (value === null || typeof value === 'string' || typeof value === 'number') return value
    if (typeof value === 'boolean') return value ? 1 : 0
    throw new Error(`op-sqlite gave a value of type ${typeof value}`)
}

function result(raw: Awaited<ReturnType<OpSqliteDb['execute']>>): { rows: Record<string, SqlValue>[]; insertId: number | null } {
    return {
        rows: raw.rows.map((row) => Object.fromEntries(Object.entries(row).map(([column, value]) => [column, cell(value)]))),
        insertId: raw.insertId ?? null,
    }
}

/**
 * A queue storage on `@op-engineering/op-sqlite`: `sqliteQueue(open)`. Its files are in op-sqlite's default directory, so
 * a process has one such storage at a time; `location` names another directory when `open` uses one.
 */
export function sqliteQueue(open: OpSqliteOpen, location = 'op-sqlite'): QueueStorage {
    const driver: SqlDriver = {
        location,
        async open(name) {
            const db = open({ name })
            return {
                run: async (sql, params = []) => result(await db.execute(sql, [...params])),
                async transaction<T>(work: (tx: SqlRunner) => Promise<T>): Promise<T> {
                    let done: ((value: T) => void) | null = null
                    const value = new Promise<T>((resolve) => {
                        done = resolve
                    })
                    await db.transaction(async (tx) => {
                        const outcome = await work({ run: async (sql, params = []) => result(await tx.execute(sql, [...params])) })
                        done?.(outcome)
                    })
                    return value
                },
                async close() {
                    db.close()
                },
            }
        },
        async delete(name) {
            open({ name }).delete()
        },
    }
    return sqlQueue(driver)
}
