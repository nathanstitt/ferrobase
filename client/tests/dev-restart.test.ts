// The offline write queue of a phone across a backend restart of `ferrobase dev` (5e spec section 18, decision F1;
// plan Task 17). The app's SQLite store keeps an entry that was made under the old schema; the schema changes, the
// backend starts again in the process, and the app (after its reload) opens the same store with a new connection. The
// rule of part 2c holds with no addition: `ready.resumed` is false, the entry goes to the server again, the server
// applies it one time when the new schema accepts it and refuses it with its code when not, and the entry leaves the
// store. The server is `ferrobase dev` of the release binary (the binary of the client tests, tests/server.ts, and the
// one that CI gives the client job) on a copy of `e2e/fixture-dev`. Each wait is a line of the server, a frame of a
// `FrameGate`, a queue event, a storage step or a snapshot; no timer.

import { type ChildProcess, execFileSync, spawn } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { DatabaseSync } from 'node:sqlite'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
// The fields of the notes collection of `e2e/fixture-dev` are those of the example's (the example adds a search spec).
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, createFerrobaseCollection, type QueueStorage, type RefusedWrite } from '../src/index.ts'
import { sqlQueue } from '../src/sqlite-queue.ts'
import { FrameGate } from './frame-gate.ts'
import { connectAs, testId } from './helpers.ts'
import { nodeSqliteDriver } from './node-sqlite-driver.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'release/ferrobase')
const fixture = join(repo, 'e2e/fixture-dev')
const SCHEMA = 'packages/notes/schema.ts'
const NOTES = 'notes/notes'

/** A public note of alice named `name` (its id is `testId(name)`). */
const aliceNote = (name: string) => ({ id: testId(name), title: `Note ${name}`, private: false, owner: testId('alice'), author: null })

/** A JSON line of `ferrobase dev` (5d spec section 6). */
type DevEvent = Record<string, unknown>

/** `ferrobase dev` on a copy of the fixture: its sync url, the copy, and the `backend` lines that a test waits for. */
interface DevServer {
    app: string
    url: string
    wsUrl: string
    /** An access token of the user, from `ferrobase auth token` (the control socket of the running server). */
    tokenFor(userId: string, fresh?: boolean): Promise<string>
    /** The next `backend` line after this call. Make it before the file changes. It rejects when the server ends. */
    nextBackend(): Promise<DevEvent>
    stop(): Promise<void>
}

// A test run must not leave a server behind, also when it is killed.
const running = new Set<ChildProcess>()
process.on('exit', () => {
    for (const child of running) child.kill('SIGKILL')
})

/** `node_modules` of `app`, as `e2e/dev-server.ts` makes it: a link to each entry of the example's, and `tailwindcss`. */
function linkModules(app: string) {
    const modules = join(app, 'node_modules')
    // A fixture that was installed for the e2e runs has its own `node_modules`; the copy links the example's.
    rmSync(modules, { recursive: true, force: true })
    mkdirSync(modules)
    for (const name of readdirSync(join(repo, 'example/node_modules'))) {
        symlinkSync(join(repo, 'example/node_modules', name), join(modules, name))
    }
    symlinkSync(join(repo, 'crates/ferrobase-build/tests/fixture-uniwind/node_modules/tailwindcss'), join(modules, 'tailwindcss'))
}

/** Starts `ferrobase dev --port 0` in `work` and resolves at its `ready` line. */
async function startDev(work: string): Promise<DevServer> {
    const app = join(work, 'app')
    cpSync(fixture, app, { recursive: true })
    linkModules(app)
    // As e2e/start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the server.
    const emptyPath = join(work, 'path')
    mkdirSync(emptyPath)
    const data = join(work, 'data')
    mkdirSync(data)
    // Since part 1c the server makes no user: alice and bob are made before the start, as the client tests do.
    for (const name of ['alice', 'bob']) {
        execFileSync(binary, ['auth', 'create-user', '--email', `${name}@example.test`, '--role', 'member', '--id', testId(name), '--name', name, '--password-stdin', '--data', data, '--app', app, '--public-url', 'http://localhost', '--json'], {
            input: 'correct horse battery staple 41\n',
            env: { HOME: process.env.HOME, PATH: emptyPath },
        })
    }
    const args = ['dev', '--app', app, '--data', data, '--port', '0']
    const child = spawn(binary, args, { env: { HOME: process.env.HOME, PATH: emptyPath }, stdio: ['ignore', 'pipe', 'pipe'] })
    running.add(child)
    let log = ''
    child.stderr?.on('data', (chunk) => {
        log += String(chunk)
    })
    const waiters: { resolve: (event: DevEvent) => void; reject: (error: Error) => void }[] = []
    const exited = new Promise<void>((resolveExit) => {
        child.once('exit', (code, signal) => {
            running.delete(child)
            const error = new Error(`ferrobase dev ended (${code ?? signal}):\n${log}`)
            for (const waiter of waiters.splice(0)) waiter.reject(error)
            resolveExit()
        })
    })
    const ready = new Promise<DevEvent>((resolveReady, rejectReady) => {
        void exited.then(() => rejectReady(new Error(`ferrobase dev ended before its ready line:\n${log}`)))
        if (child.stdout === null) throw new Error('the server has no stdout')
        createInterface({ input: child.stdout }).on('line', (line) => {
            const event = JSON.parse(line) as DevEvent
            if (event.event === 'ready') resolveReady(event)
            if (event.event === 'backend') {
                for (const waiter of waiters.splice(0)) waiter.resolve(event)
            }
        })
    })
    const stop = async () => {
        if (child.exitCode === null && child.signalCode === null) {
            child.kill('SIGTERM')
            await exited
        }
    }
    let url: string
    try {
        url = String((await ready).url)
    } catch (error) {
        await stop()
        throw error
    }
    return {
        app,
        url,
        tokenFor: async (userId) => {
            const answer = JSON.parse(execFileSync(binary, ['auth', 'token', '--user', userId, '--data', data, '--json'], { env: { HOME: process.env.HOME, PATH: emptyPath } }).toString()) as {
                result?: { accessToken?: string }
            }
            if (typeof answer.result?.accessToken !== 'string') throw new Error(`ferrobase auth token gave no access token for ${userId}`)
            return answer.result.accessToken
        },
        wsUrl: `${url.replace(/^http/, 'ws')}/ws`,
        nextBackend: () => new Promise((resolveEvent, rejectEvent) => waiters.push({ resolve: resolveEvent, reject: rejectEvent })),
        stop,
    }
}

/** `storage` whose `close` (the connection calls it after its store closed) resolves `closed`. */
function closing(storage: QueueStorage): { storage: QueueStorage; closed: Promise<void> } {
    let done = () => {}
    const closed = new Promise<void>((resolveClose) => {
        done = resolveClose
    })
    return {
        storage: {
            open: (scope, owner) => storage.open(scope, owner),
            close: async () => {
                await storage.close?.()
                done()
            },
        },
        closed,
    }
}

/** The rows of the `entries` table of each scope file of the queue in `directory` (read after the storage closed). */
function storedEntries(directory: string): number {
    let count = 0
    for (const name of readdirSync(directory).filter((file) => /^ferrobase-queue-v\d+-\d+\.sqlite$/.test(file))) {
        const database = new DatabaseSync(join(directory, name))
        const row = database.prepare('SELECT count(*) AS n FROM entries').get()
        count += Number(row?.n)
        database.close()
    }
    return count
}

describe('a store of an old schema after a backend restart of dev', () => {
    let work: string
    let server: DevServer
    let store: string
    const connections: Connection[] = []

    beforeEach(async () => {
        work = mkdtempSync(join(tmpdir(), 'ferrobase-dev-restart-'))
        store = join(work, 'store')
        mkdirSync(store)
        server = await startDev(work)
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) connection.close()
        await server.stop()
        rmSync(work, { recursive: true, force: true })
    })

    /** Replaces `from` with `to` in the schema of the copy. */
    function changeSchema(from: string, to: string) {
        const path = join(server.app, SCHEMA)
        const text = readFileSync(path, 'utf8')
        expect(text).toContain(from)
        writeFileSync(path, text.replace(from, to))
    }

    /** `ferrobase migrate generate` of the package `notes` of the copy: the file of the schema change. */
    function generateMigration(name: string): Promise<void> {
        return new Promise((resolveGenerate, rejectGenerate) => {
            const child = spawn(binary, ['migrate', 'generate', '--app', server.app, '--package', 'notes', '--name', name], {
                env: { HOME: process.env.HOME },
                stdio: ['ignore', 'ignore', 'pipe'],
            })
            let log = ''
            child.stderr?.on('data', (chunk) => {
                log += String(chunk)
            })
            child.once('exit', (code) => (code === 0 ? resolveGenerate() : rejectGenerate(new Error(`migrate generate ended with ${code}:\n${log}`))))
        })
    }

    /**
     * The app before the change: a connection of alice with the SQLite queue, that got `ready`, then lost its socket
     * (the gate drops it and holds every later frame, and the client's writes wait in the gate): it writes the note
     * `name` into the store. Then the schema changes (`from` → `to`), the backend starts again, and the app closes (its
     * reload). The store has the one entry of the old schema.
     */
    async function writtenUnderTheOldSchema(
        name: string,
        from: string,
        to: string,
        options: { reachedServer?: boolean; migration?: string } = {}
    ) {
        const gate = new FrameGate({ holdWrites: true })
        const queue = closing(sqlQueue(nodeSqliteDriver(store)))
        const first = connectAs(server, testId('alice'), { webSocketFactory: gate.factory, pingAfterMs: 1e9, queue: queue.storage })
        connections.push(first)
        const notes = createFerrobaseCollection({ connection: first, package: 'notes', collection: schema.notes })
        await gate.next((frame) => frame.t === 'ready')
        gate.releaseUntil((frame) => frame.t === 'ready')
        if (options.reachedServer === true) {
            // The old server applies the write; its answer and its commit never reach the client: the entry stays in the
            // store as sent, and the app cannot know that the server has the note.
            const written = notes.insert(aliceNote(name))
            await gate.nextSent((frame) => frame.t === 'write')
            await gate.flushUplink()
            gate.drop()
            await written.when('settled')
        } else {
            gate.drop()
            await notes.insert(aliceNote(name)).when('settled')
        }
        const changed = server.nextBackend()
        changeSchema(from, to)
        let backend = await changed
        if (options.migration !== undefined) {
            // A new field has no migration yet: the backend stays with the old schema (`pending`) until `migrate generate`
            // writes the file; the file then starts the new backend.
            expect(backend.state, JSON.stringify(backend)).toBe('pending')
            const restarted = server.nextBackend()
            await generateMigration(options.migration)
            backend = await restarted
        }
        expect(backend.state, JSON.stringify(backend)).toBe('restarted')
        first.close()
        await queue.closed
        expect(storedEntries(store)).toBe(1)
    }

    /**
     * The app after its reload: a NEW connection of alice on the same store. Its `ready` (held by a gate until the test
     * read it), the queue, and the refusals that `onRefused` got.
     */
    async function reloaded() {
        let passing = false
        const gate = new FrameGate({ pass: () => passing })
        const queue = closing(sqlQueue(nodeSqliteDriver(store)))
        const connection = connectAs(server, testId('alice'), { webSocketFactory: gate.factory, pingAfterMs: 1e9, queue: queue.storage })
        connections.push(connection)
        createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
        const writeQueue = connection.queue
        if (writeQueue === undefined) throw new Error('the connection has no queue')
        const refusals: RefusedWrite[] = []
        let refusedOne = () => {}
        const firstRefusal = new Promise<void>((resolveRefusal) => {
            refusedOne = resolveRefusal
        })
        writeQueue.onRefused((refused) => {
            refusals.push(refused)
            refusedOne()
        })
        const ready = (await gate.next((frame) => frame.t === 'ready')).frame
        passing = true
        gate.releaseAll()
        return { connection, queue: writeQueue, closed: queue.closed, ready, refusals, firstRefusal }
    }

    /** The ids of the notes of the server: the snapshot of a new subscription of bob (a connection with no queue). */
    function serverNotes(): Promise<string[]> {
        const bob = connectAs(server, testId('bob'), { pingAfterMs: 1e9 })
        connections.push(bob)
        return new Promise((resolveIds, rejectIds) => {
            bob.subscribe(
                NOTES,
                { where: null },
                {
                    onSnapshot: (rows) => resolveIds(rows.map((row) => String(row.id))),
                    onDelta: () => {},
                    onInsert: () => {},
                    onUpdate: () => {},
                    onDelete: () => {},
                    onError: rejectIds,
                }
            )
        })
    }

    it('an entry of the old schema that the new schema accepts is applied one time', async () => {
        await writtenUnderTheOldSchema('accepted', "eq(user.role, 'admin')", "eq(user.role, 'owner')")
        const second = await reloaded()
        expect(second.ready.resumed).toBe(false)
        await second.queue.whenIdle()
        expect(second.refusals).toEqual([])
        expect(await second.queue.refused()).toEqual([])
        const ids = await serverNotes()
        expect(ids.filter((id) => id === testId('accepted'))).toHaveLength(1)
        second.connection.close()
        await second.closed
        expect(storedEntries(store)).toBe(0)
    })

    it('an entry made before a new field is applied one time', async () => {
        // The schema gains a field with a default, and its migration file: the entry has no value for it.
        await writtenUnderTheOldSchema('fielded', 'private: bool({ required: true }),', 'private: bool({ required: true }),\n            pinned: bool({ default: false }),', {
            migration: 'add_pinned',
        })
        const second = await reloaded()
        expect(second.ready.resumed).toBe(false)
        await second.queue.whenIdle()
        expect(second.refusals).toEqual([])
        expect(await second.queue.refused()).toEqual([])
        expect((await serverNotes()).filter((id) => id === testId('fielded'))).toHaveLength(1)
        second.connection.close()
        await second.closed
        expect(storedEntries(store)).toBe(0)
    })

    it('an entry that the old server applied before the restart is not applied again', async () => {
        await writtenUnderTheOldSchema('twice', "eq(user.role, 'admin')", "eq(user.role, 'owner')", { reachedServer: true })
        // The old server has the note already: it is on the server before the app starts again.
        expect((await serverNotes()).filter((id) => id === testId('twice'))).toHaveLength(1)
        const second = await reloaded()
        expect(second.ready.resumed).toBe(false)
        await second.queue.whenIdle()
        // The server knows the write by its key: it answers as it did, and the entry leaves the store with no refusal.
        expect(second.refusals).toEqual([])
        expect(await second.queue.refused()).toEqual([])
        expect((await serverNotes()).filter((id) => id === testId('twice'))).toHaveLength(1)
        second.connection.close()
        await second.closed
        expect(storedEntries(store)).toBe(0)
    })

    it('an entry of the old schema that the new schema refuses leaves the store with its code', async () => {
        // A rule that refuses each insert of a note (an empty `or` is false).
        await writtenUnderTheOldSchema('refused', 'create: (note) => eq(note.owner, user.id),', 'create: () => or(),')
        const second = await reloaded()
        expect(second.ready.resumed).toBe(false)
        await second.firstRefusal
        await second.queue.whenIdle()
        // `rule_denied`: the code of the server for a write that a rule refuses.
        expect(second.refusals.map((refused) => refused.code)).toEqual(['rule_denied'])
        expect((await second.queue.refused()).map((refused) => refused.code)).toEqual(['rule_denied'])
        second.connection.close()
        await second.closed
        expect(storedEntries(store)).toBe(0)
        expect(await serverNotes()).not.toContain(testId('refused'))
    })
})
