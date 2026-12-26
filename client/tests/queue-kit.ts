// The test tools of the connection tests with a queue (sync 2c plan, Tasks 11 to 14): a connection over a storage
// through `faulty` and `observed`, on fake sockets, and the waits on its events. A test tool.

import { beforeEach } from 'vitest'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { memoryStorage } from '../src/auth/storage.ts'
import { type Connection, connect, newWriteKey, type QueueLink, queueLinkOf } from '../src/connection.ts'
import type { FerrobaseError, WriteOp } from '../src/protocol.ts'
import type { WriteQueue } from '../src/queue.ts'
import type { NewEntry, QueueStorage, QueueStore, RefusedWrite, StoredEntry, StoredLimits, StoredMutation } from '../src/queue-storage.ts'
import { memoryDocuments } from '../src/memory-queue.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, READY_TIME, readyFor } from './fake-socket.ts'
import { type Faults, faulty, type StorageOp } from './faulty-storage.ts'
import { note, testId, untilEvent } from './helpers.ts'

export const URL = 'wss://queue.test/sync'
export const USER = 'alice'
export const SCOPE = { server: URL, user: USER }
export const SESSION = 'a'.repeat(32)

/** An insert of the note named `name` of the user named `owner` (see `note`), as in write-retry.test.ts. */
export const insert = (name: string, owner = 'alice'): WriteOp[] => [{ op: 'insert', collection: 'notes/notes', row: note(name, owner) }]
export const author = (name: string): WriteOp[] => [{ op: 'insert', collection: 'notes/authors', row: { id: testId(name), name } }]
/** A write whose frame is larger than the frame limit before the first `ready` (1 048 576 bytes). */
export const big = (): WriteOp[] => [{ op: 'insert', collection: 'notes/notes', row: note('big', 'alice', { title: 'x'.repeat(1_100_000) }) }]

export const mutationOf = (name: string): StoredMutation => ({
    collection: 'notes/notes',
    type: 'insert',
    key: testId(name),
    modified: note(name, 'alice'),
    original: {},
    changes: note(name, 'alice'),
})

/** A stored entry of the write `insert(name)`. */
export function newEntry(name: string, extra: Partial<NewEntry> = {}): NewEntry {
    return { key: newWriteKey(), ops: JSON.stringify(insert(name)), mutations: JSON.stringify([mutationOf(name)]), createdAt: 1, sentUnder: null, bytes: 10, ...extra }
}

/** Adds entries of the owner `owner` and closes its store: the entries of an owner that died. */
export async function seed(storage: QueueStorage, owner: string, entries: NewEntry[]): Promise<number[]> {
    const store = await storage.open(SCOPE, owner)
    const ns: number[] = []
    for (const each of entries) ns.push(await store.add(each))
    store.close()
    return ns
}

/** The entries and the refused writes in the store, read by a new owner that closes again (call it when no connection of the scope is open). */
export async function stored(storage: QueueStorage): Promise<{ entries: StoredEntry[]; refused: RefusedWrite[] }> {
    const probe = await storage.open(SCOPE, 'probe')
    const { entries, refused } = await probe.load()
    probe.close()
    return { entries, refused }
}

/** The entries in the store (see `stored`). */
export async function storedEntries(storage: QueueStorage): Promise<StoredEntry[]> {
    return (await stored(storage)).entries
}

/**
 * A wrapper above `faulty` that gives an event when an operation is CALLED (before it can complete), and records the
 * arguments of `add` and `markSent`. `faulty` decides a stop at the call, so at this event a stop `before` has fired.
 */
export function observed(storage: QueueStorage) {
    const counts = new Map<StorageOp, number>()
    const waiters: { name: StorageOp; count: number; resolve: () => void }[] = []
    const added: NewEntry[] = []
    // Each `markSent` call; `sentUnder` null is a clear of the marks (their frames did not leave).
    const marked: { ns: number[]; sentUnder: number | null }[] = []
    /** Each call of a store operation and of the storage's `close` (`storage.close`), in order. */
    const calls: string[] = []

    function called(name: StorageOp): void {
        calls.push(name)
        const count = (counts.get(name) ?? 0) + 1
        counts.set(name, count)
        for (const waiter of [...waiters]) {
            if (waiter.name === name && count >= waiter.count) {
                waiters.splice(waiters.indexOf(waiter), 1)
                waiter.resolve()
            }
        }
    }

    function op<A extends unknown[], R>(name: StorageOp, call: (...args: A) => R): (...args: A) => R {
        return (...args) => {
            const result = call(...args)
            called(name)
            return result
        }
    }

    function wrap(store: QueueStore): QueueStore {
        return {
            get mode() {
                return store.mode
            },
            get notices() {
                return store.notices
            },
            get documents() {
                return store.documents
            },
            durable: () => store.durable(),
            load: op('load', () => store.load()),
            add: op('add', (entry: NewEntry) => {
                added.push({ ...entry })
                return store.add(entry)
            }),
            markSent: op('markSent', (ns: number[], sentUnder: number | null) => {
                marked.push({ ns: [...ns], sentUnder })
                return store.markSent(ns, sentUnder)
            }),
            markHeld: op('markHeld', (n: number, heldFor: string | null) => store.markHeld(n, heldFor)),
            clearOlder: op('clearOlder', (n: number, adopted: (entries: StoredEntry[]) => void) => store.clearOlder(n, adopted)),
            settle: op('settle', (n: number, refused: RefusedWrite | null) => store.settle(n, refused)),
            dismiss: op('dismiss', (key: string) => store.dismiss(key)),
            setLimits: op('setLimits', (limits: StoredLimits) => store.setLimits(limits)),
            onAdopted: (listener) => store.onAdopted(listener),
            markClear: op('markClear', () => store.markClear()),
            clearPending: () => store.clearPending(),
            destroy: op('destroy', () => store.destroy()),
            close: () => store.close(),
        }
    }

    return {
        storage: {
            open: async (scope, owner) => wrap(await storage.open(scope, owner)),
            close: async () => {
                calls.push('storage.close')
                await storage.close?.()
            },
        } satisfies QueueStorage,
        added,
        marked,
        calls,
        untilCalled(name: StorageOp, count: number): Promise<void> {
            if ((counts.get(name) ?? 0) >= count) return Promise.resolve()
            return new Promise((resolve) => waiters.push({ name, count, resolve }))
        },
    }
}

/** A storage whose `add` resolves with a counter and keeps nothing (10 000 writes stay cheap). */
export function counterStorage(): QueueStorage {
    let next = 1
    const store: QueueStore = {
        mode: 'memory',
        notices: [],
        documents: memoryDocuments(new Map()),
        durable: async () => null,
        load: async () => ({ entries: [], refused: [], limits: null }),
        add: async () => next++,
        markSent: async () => {},
        markHeld: async () => {},
        clearOlder: async () => {},
        settle: async () => [],
        dismiss: async () => {},
        setLimits: async () => {},
        onAdopted: () => () => {},
        markClear: async () => {},
        clearPending: async () => false,
        destroy: async () => {},
        close: () => {},
    }
    return { open: async () => store, close: async () => {} }
}

/** The users that `opened` can act as: each test gets a new signed-in `Auth` of each (see `authOf`). */
export const QUEUE_USERS = [USER, 'bob']

/**
 * A signed-in `Auth` of `user` over a fake `fetch`: each route answers a session of `user` whose access token is
 * `fakeToken(user)` and never ends. Its token is in memory, so `connect` opens the socket at once, as a test with fake
 * sockets needs.
 */
export async function fakeAuth(user: string, url = 'https://queue.test'): Promise<Auth> {
    const answer = {
        accessToken: fakeToken(user),
        expiresAt: Number.MAX_SAFE_INTEGER,
        user: { id: user, name: user, email: null, username: null, role: 'member', superuser: false, emailVerified: false },
        session: { id: `session-${user}`, kind: 'user', mfa: false, provedAt: 0, package: null, reason: null },
    }
    const respond = async () => new Response(JSON.stringify(answer), { status: 200, headers: { 'content-type': 'application/json' } })
    const auth = createAuth({ url, fetch: respond as unknown as typeof fetch, storage: memoryStorage(), plainStorage: memoryStorage() })
    await auth.signIn(user, 'a password')
    return auth
}

const auths = new Map<string, Auth>()
// A new `Auth` for each test: a test that ends a session (4003) signs only its own `Auth` out.
beforeEach(async () => {
    auths.clear()
    for (const user of QUEUE_USERS) auths.set(user, await fakeAuth(user))
})

/** The signed-in `Auth` of `user` for this test. */
export function authOf(user: string): Auth {
    const auth = auths.get(user)
    if (auth === undefined) throw new Error(`no Auth of ${user}: add the user to QUEUE_USERS`)
    return auth
}

/** The connections that the tools made; a test file closes them after each test (`closeConnections`). */
export const connections: Connection[] = []

export function closeConnections(): void {
    for (const connection of connections.splice(0)) connection.close()
}

export interface Opened {
    connection: Connection
    queue: WriteQueue
    link: QueueLink
    sockets: FakeSocket[]
    faults: Faults
    watch: ReturnType<typeof observed>
    reports: FerrobaseError[]
    /** Resolves when the connection reported an error with `code`. */
    untilReported(code: string): Promise<void>
}

/** A connection with a queue over `storage` (through `faulty` and `observed`), on fake sockets. */
export function opened(storage: QueueStorage, user = USER): Opened {
    const { storage: failing, faults } = faulty(storage)
    const watch = observed(failing)
    const { sockets, factory } = fakeSockets()
    const reports: FerrobaseError[] = []
    const reportWaiters: { code: string; resolve: () => void }[] = []
    const onProtocolError = (error: FerrobaseError) => {
        reports.push(error)
        for (const waiter of [...reportWaiters]) {
            if (waiter.code === error.code) {
                reportWaiters.splice(reportWaiters.indexOf(waiter), 1)
                waiter.resolve()
            }
        }
    }
    const connection = connect({ url: URL, auth: authOf(user), webSocketFactory: factory, queue: watch.storage, onProtocolError })
    connections.push(connection)
    const link = queueLinkOf(connection)
    const queue = connection.queue
    if (link === undefined || queue === undefined) throw new Error('a connection with a queue has a link and a queue')
    const untilReported = (code: string) =>
        reports.some((error) => error.code === code) ? Promise.resolve() : new Promise<void>((resolve) => reportWaiters.push({ code, resolve }))
    return { connection, queue, link, sockets, faults, watch, reports, untilReported }
}

/** Resolves when the status of `queue` has `entries` entries: at once, or at the status change. */
export function untilEntries(queue: WriteQueue, entries: number): Promise<void> {
    return untilEvent(
        (listener) => queue.subscribe(listener),
        () => queue.status().entries === entries
    )
}

/** Opens the socket and gives its `ready` (sequence number 0, the server's clock `time`, the limits `limits`). */
export function online(socket: FakeSocket | undefined, time = READY_TIME, limits: object = LIMITS): FakeSocket {
    if (socket === undefined) throw new Error('no socket')
    socket.fireOpen()
    socket.receive(readyFor(socket, 0, SESSION, false, limits, time))
    return socket
}

export function writeFrames(socket: FakeSocket | undefined): Record<string, unknown>[] {
    return (socket?.sent ?? []).map((text) => JSON.parse(text) as Record<string, unknown>).filter((frame) => frame.t === 'write')
}

export const isWrite = (frame: Record<string, unknown>) => frame.t === 'write'
export const withKey = (key: string) => (frame: Record<string, unknown>) => frame.t === 'write' && frame.key === key

/** True when `promise` has not settled after the microtasks that are queued now. */
export async function pending(promise: Promise<unknown>): Promise<boolean> {
    let settled = false
    promise.then(
        () => {
            settled = true
        },
        () => {
            settled = true
        }
    )
    for (let turn = 0; turn < 5; turn += 1) await Promise.resolve()
    return !settled
}

/** Subscription handlers that do nothing. */
export const handlers = {
    onSnapshot: () => {},
    onDelta: () => {},
    onInsert: () => {},
    onUpdate: () => {},
    onDelete: () => {},
}
