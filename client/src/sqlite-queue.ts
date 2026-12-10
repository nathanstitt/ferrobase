// A `QueueStorage` on SQLite (sync 2c spec, section 8, "Native: SQLite"), through a small driver: `sqliteQueue(open)` on
// `@op-engineering/op-sqlite` for native apps, and `sqlQueue(driver)` for any binding (the tests use Node's SQLite). This
// module imports nothing from npm: the binding is given by the app.
//
// The storage object keeps one connection for each scope file, shared by its stores, and runs its operations one after
// another (a promise chain). So no other connection writes a file between a read and a write of one transaction, and
// the binding's deferred `BEGIN` (facts S4.0) is enough: the adapter never issues its own `BEGIN IMMEDIATE`. Two storage
// objects on one directory at the same time are not supported (one process, one `sqliteQueue`).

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
    'CREATE TABLE IF NOT EXISTS entries (n INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL, key TEXT NOT NULL UNIQUE, ops TEXT NOT NULL, mutations TEXT NOT NULL, created_at INTEGER NOT NULL, sent_under INTEGER, bytes INTEGER NOT NULL)',
    'CREATE TABLE IF NOT EXISTS refused (seq INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL UNIQUE, ops TEXT NOT NULL, code TEXT NOT NULL, message TEXT NOT NULL, created_at INTEGER NOT NULL, refused_at INTEGER NOT NULL)',
    'CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)',
]

const ENTRY_COLUMNS = 'n, owner, key, ops, mutations, created_at, sent_under, bytes'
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

    constructor(
        readonly driver: SqlDriver,
        readonly format: number
    ) {}

    /** Runs `work` after every earlier operation of this storage object. `work` never calls `serial` itself. */
    serial<T>(work: () => Promise<T>): Promise<T> {
        const result = this.chain.then(work)
        this.chain = result.then(
            () => undefined,
            () => undefined
        )
        return result
    }

    open(scope: QueueScope, owner: string): Promise<QueueStore> {
        return this.serial(async () => {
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
        })
    }

    /** The first open: deletes the stores of older formats, then opens the index. */
    private async start(notices: QueueNotice[]): Promise<SqlDatabase> {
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
        const index = await this.driver.open(indexName(this.format))
        await index.run('CREATE TABLE IF NOT EXISTS scopes (id INTEGER PRIMARY KEY AUTOINCREMENT, server TEXT NOT NULL, user TEXT NOT NULL, UNIQUE (server, user))')
        this.index = index
        return index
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

    constructor(
        private readonly storage: SqlStorage,
        private readonly state: ScopeState,
        readonly owner: string,
        readonly notices: readonly QueueNotice[]
    ) {}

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
        return this.step(async (db) => {
            this.end()
            const { state } = this
            if (state.open.size === 0) {
                await this.storage.remove(state)
            } else {
                await db.transaction(async (tx) => {
                    await tx.run('DELETE FROM entries')
                    await tx.run('DELETE FROM refused')
                    await tx.run('DELETE FROM meta')
                })
            }
            await this.storage.wake(state)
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

/** A queue storage on `@op-engineering/op-sqlite`: `sqliteQueue(open)`. */
export function sqliteQueue(open: OpSqliteOpen): QueueStorage {
    const driver: SqlDriver = {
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
