import { spawn } from 'node:child_process'
import { mkdtempSync, readdirSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { fileURLToPath } from 'node:url'
import { afterEach, describe, expect, it } from 'vitest'
import type { NewEntry, QueueStorage } from '../src/queue-storage.ts'
import { sqlQueueOfFormat } from '../src/sql-storage.ts'
import { type OpSqliteDb, type OpSqliteOpen, type SqlDatabase, type SqlDriver, type SqlValue, sqliteQueue, sqlQueue } from '../src/sqlite-queue.ts'
import { nodeSqliteDriver } from './node-sqlite-driver.ts'
import { CONTRACT, type ContractTools } from './queue-contract.ts'

const directories: string[] = []

afterEach(() => {
    for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})

function newDirectory(): string {
    const directory = mkdtempSync(join(tmpdir(), 'ferrobase-queue-'))
    directories.push(directory)
    return directory
}

let servers = 0
const newServer = () => `https://server-${++servers}.test`

/** One directory, one driver and one storage object for the whole case. */
function toolsOver(storage: QueueStorage): ContractTools {
    return { storage: () => storage, server: newServer }
}

const scope = { server: 'https://sqlite.test', user: 'alice' }

/** The error of an open on a directory that another storage object holds. */
const HELD = 'another queue storage holds the files of this directory'

function entry(key: string): NewEntry {
    return { key, ops: '[]', mutations: '[]', createdAt: 1, sentUnder: null, bytes: 2 }
}

describe('the contract, SQLite', () => {
    it('the suite has 28 cases', () => {
        expect(CONTRACT).toHaveLength(28)
    })

    for (const contractCase of CONTRACT) {
        it(contractCase.name, () => contractCase.run(toolsOver(sqlQueue(nodeSqliteDriver(newDirectory())))))
    }
})

/** The scope files of `directory` (not the index file). */
function scopeFiles(directory: string): string[] {
    return readdirSync(directory).filter((name) => /^ferrobase-queue-v\d+-\d+\.sqlite$/.test(name))
}

/** A fake `open` of op-sqlite's form (facts S4.0) on top of `node:sqlite`, with its files in `directory`. */
function fakeOpSqlite(directory: string): OpSqliteOpen {
    return ({ name }) => {
        const file = join(directory, name)
        const database = new DatabaseSync(file)
        const execute: OpSqliteDb['execute'] = async (query, params = []) => {
            const statement = database.prepare(query)
            if (/^\s*insert/i.test(query)) {
                const result = statement.run(...params)
                return { rows: [], insertId: Number(result.lastInsertRowid) }
            }
            return { rows: statement.all(...params).map((row) => ({ ...row })) }
        }
        return {
            execute,
            async transaction(work) {
                await execute('BEGIN TRANSACTION')
                try {
                    await work({ execute })
                    await execute('COMMIT')
                } catch (error) {
                    await execute('ROLLBACK')
                    throw error
                }
            },
            close() {
                database.close()
            },
            delete() {
                database.close()
                for (const suffix of ['', '-wal', '-shm']) rmSync(file + suffix, { force: true })
            },
        }
    }
}

describe('the SQL adapter', () => {
    it('the scope files have WAL and synchronous FULL', async () => {
        const directory = newDirectory()
        const driver = nodeSqliteDriver(directory)
        const storage = sqlQueue(driver)
        const store = await storage.open(scope, 'a')
        await store.add(entry('k1'))
        store.close()
        // A second store after the close: its open runs after the close of the first in the storage's order.
        const again = await storage.open(scope, 'b')
        const [file] = scopeFiles(directory)
        expect(file).toBeDefined()
        const name = file ?? ''
        const reader = new DatabaseSync(join(directory, name))
        expect(reader.prepare('PRAGMA journal_mode').get()).toEqual({ journal_mode: 'wal' })
        reader.close()
        const statements = driver.log.filter((each) => each.name === name).map((each) => each.sql)
        expect(statements).toContain('PRAGMA synchronous = FULL')
        expect(statements).toContain('PRAGMA journal_mode = WAL')
        again.close()
    })

    it('a store survives a new driver over the same directory', async () => {
        const directory = newDirectory()
        const first = await sqlQueue(nodeSqliteDriver(directory)).open(scope, 'a')
        const n1 = await first.add(entry('k1'))
        const n3 = await first.add(entry('k3'))
        await first.add(entry('k2'))
        await first.settle(n1, { key: 'k1', ops: [{ op: 'delete', collection: 'notes/notes', id: 'x' }], code: 'not_found', message: 'm', createdAt: 1, refusedAt: 2 })
        // A refusal of server code keeps its field and its reason (protocol 6, part 3a).
        await first.settle(n3, { key: 'k3', ops: [], code: 'rejected', message: 'r', field: 'title', reason: 'title_required', createdAt: 1, refusedAt: 3 })
        await first.setLimits({ maxFrameBytes: 10, writeKeyRetentionSeconds: 20 })
        first.close()
        const second = await sqlQueue(nodeSqliteDriver(directory)).open(scope, 'b')
        const { entries, refused, limits } = await second.load()
        expect(entries.map((each) => [each.key, each.owner])).toEqual([['k2', 'b']])
        expect(refused.map((each) => [each.key, each.code, each.ops])).toEqual([
            ['k1', 'not_found', [{ op: 'delete', collection: 'notes/notes', id: 'x' }]],
            ['k3', 'rejected', []],
        ])
        expect(refused.map((each) => [each.field, each.reason])).toEqual([
            [undefined, undefined],
            ['title', 'title_required'],
        ])
        expect(limits).toEqual({ maxFrameBytes: 10, writeKeyRetentionSeconds: 20 })
        second.close()
    })

    it('a scope with characters that no file name takes opens', async () => {
        const directory = newDirectory()
        const storage = sqlQueue(nodeSqliteDriver(directory))
        const odd = { server: 'wss://host.example:8443/ws?x=/../a', user: 'alice' }
        const store = await storage.open(odd, 'a')
        await store.add(entry('k1'))
        expect((await store.load()).entries.map((each) => each.key)).toEqual(['k1'])
        expect(readdirSync(directory).every((name) => name.startsWith('ferrobase-queue-v1-'))).toBe(true)
        store.close()
    })

    it('a store of an older format is deleted and gives the notice queue_format with the count', async () => {
        const directory = newDirectory()
        const driver = nodeSqliteDriver(directory)
        const old = await sqlQueueOfFormat(driver, 1).open(scope, 'a')
        for (const key of ['k1', 'k2', 'k3']) await old.add(entry(key))
        old.close()
        const store = await sqlQueueOfFormat(driver, 2).open(scope, 'b')
        expect(store.notices).toEqual([{ code: 'queue_format', entries: 3 }])
        expect(await store.load()).toEqual({ entries: [], refused: [], limits: null })
        expect(readdirSync(directory).filter((name) => name.startsWith('ferrobase-queue-v1-'))).toEqual([])
        expect(readdirSync(directory).some((name) => name.startsWith('ferrobase-queue-v2-'))).toBe(true)
        store.close()
    })

    it('each connection of the adapter reads back WAL and synchronous FULL, the index file too', async () => {
        const directory = newDirectory()
        const inner = nodeSqliteDriver(directory)
        const opened: { name: string; db: SqlDatabase }[] = []
        const driver: SqlDriver = {
            location: inner.location,
            delete: (name) => inner.delete(name),
            async open(name) {
                const db = await inner.open(name)
                opened.push({ name, db })
                return db
            },
        }
        const store = await sqlQueue(driver).open(scope, 'a')
        await store.add(entry('k1'))
        expect(opened.map((each) => each.name)).toEqual(['ferrobase-queue-v1-index.sqlite', 'ferrobase-queue-v1-1.sqlite'])
        for (const { name, db } of opened) {
            // `synchronous` belongs to one connection: it is read on the adapter's own connection.
            expect({ name, mode: (await db.run('PRAGMA journal_mode')).rows }).toEqual({ name, mode: [{ journal_mode: 'wal' }] })
            expect({ name, sync: (await db.run('PRAGMA synchronous')).rows }).toEqual({ name, sync: [{ synchronous: 2 }] })
        }
        store.close()
    })

    it('a second storage object on one directory is refused while the first has an open store, and opens after the first closed', async () => {
        const directory = newDirectory()
        const first = await sqlQueue(nodeSqliteDriver(directory)).open(scope, 'a')
        await first.add(entry('k1'))
        const second = sqlQueue(nodeSqliteDriver(directory))
        await expect(second.open(scope, 'b')).rejects.toThrow(HELD)
        // Another user: no purge of the file that the first object holds open.
        await expect(second.open({ server: scope.server, user: 'bob' }, 'c')).rejects.toThrow(HELD)
        expect(scopeFiles(directory)).toHaveLength(1)
        expect((await first.load()).entries.map((each) => each.key)).toEqual(['k1'])
        await first.add(entry('k2'))
        first.close()
        const again = await second.open(scope, 'b')
        expect((await again.load()).entries.map((each) => [each.key, each.owner])).toEqual([
            ['k1', 'b'],
            ['k2', 'b'],
        ])
        again.close()
    })

    it('a storage object of another process holds the directory: an open here is refused until that process ended', async () => {
        const directory = newDirectory()
        const holder = spawn(process.execPath, [fileURLToPath(new URL('./sqlite-holder.ts', import.meta.url)), directory], { stdio: ['pipe', 'pipe', 'inherit'] })
        const exited = new Promise<number | null>((resolve) => holder.on('exit', (code) => resolve(code)))
        await new Promise<void>((resolve, reject) => {
            holder.stdout.on('data', (chunk) => {
                if (String(chunk).includes('ready')) resolve()
            })
            void exited.then((code) => reject(new Error(`the holder process ended with ${code} before it was ready`)))
        })
        await expect(sqlQueue(nodeSqliteDriver(directory)).open(scope, 'a')).rejects.toThrow(HELD)
        holder.stdin.end()
        expect(await exited).toBe(0)
        const store = await sqlQueue(nodeSqliteDriver(directory)).open(scope, 'a')
        expect((await store.load()).entries.map((each) => [each.key, each.owner])).toEqual([['held', 'a']])
        store.close()
    })

    it('an open that fails after the start lets the directory go: the index file is free for another connection', async () => {
        const directory = newDirectory()
        const inner = nodeSqliteDriver(directory)
        let failScope = true
        // A driver whose first open of a scope file fails (after the index file was opened in exclusive mode).
        const driver: SqlDriver = {
            location: inner.location,
            open: (name) => {
                if (failScope && name.startsWith('ferrobase-queue-v1-') && !name.includes('index')) {
                    failScope = false
                    return Promise.reject(new Error('disk I/O error'))
                }
                return inner.open(name)
            },
            delete: (name) => inner.delete(name),
        }
        const storage = sqlQueue(driver)
        await expect(storage.open(scope, 'a')).rejects.toThrow('disk I/O error')
        // Another connection to the index file (another process would use one): it gets the write lock.
        const other = new DatabaseSync(join(directory, 'ferrobase-queue-v1-index.sqlite'))
        try {
            expect(() => other.exec('BEGIN EXCLUSIVE; COMMIT')).not.toThrow()
        } finally {
            other.close()
        }
        // The positive control: the object opens again, and holds the file then.
        const store = await storage.open(scope, 'a')
        const blocked = new DatabaseSync(join(directory, 'ferrobase-queue-v1-index.sqlite'), { timeout: 0 })
        try {
            expect(() => blocked.exec('BEGIN EXCLUSIVE; COMMIT')).toThrow(/locked/)
        } finally {
            blocked.close()
        }
        store.close()
        await storage.close?.()
    })

    it('a statement that fails rejects the method and leaves the store as it was', async () => {
        const directory = newDirectory()
        const inner = nodeSqliteDriver(directory)
        let failAt: number | null = null
        // In the next transaction, the statement number `failAt` (1 is the first) throws.
        const driver: SqlDriver = {
            location: inner.location,
            delete: (name) => inner.delete(name),
            async open(name) {
                const database = await inner.open(name)
                return {
                    ...database,
                    transaction(work) {
                        const armed = failAt
                        failAt = null
                        let count = 0
                        return database.transaction((tx) =>
                            work({
                                run(sql: string, params?: readonly SqlValue[]) {
                                    count += 1
                                    if (armed !== null && count === armed) return Promise.reject(new Error('disk I/O error'))
                                    return tx.run(sql, params)
                                },
                            })
                        )
                    },
                }
            },
        }
        const store = await sqlQueue(driver).open(scope, 'a')
        const n1 = await store.add(entry('k1'))
        failAt = 2
        await expect(store.settle(n1, { key: 'k1', ops: [], code: 'not_found', message: 'm', createdAt: 1, refusedAt: 2 })).rejects.toThrow('disk I/O error')
        const { entries, refused } = await store.load()
        expect(entries.map((each) => each.key)).toEqual(['k1'])
        expect(refused).toEqual([])
        store.close()
    })

    it('sqliteQueue wraps a binding of the form of op-sqlite', async () => {
        const directory = newDirectory()
        const storage = sqliteQueue(fakeOpSqlite(directory))
        const cases = [CONTRACT[0], CONTRACT[2], CONTRACT[5]]
        expect(cases.map((each) => each?.name)).toEqual([
            'add gives numbers that grow, and load gives the entries in that order',
            'an entry survives a close and a new open with its key, its ops text, its mutations text, its createdAt and its sentUnder',
            'settle with a refusal removes the entry and adds the refused write, and load gives it',
        ])
        for (const each of cases) await each?.run(toolsOver(storage))
    })
})
