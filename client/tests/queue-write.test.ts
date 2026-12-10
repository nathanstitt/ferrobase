// A write of a connection with a queue (sync 2c plan, Task 11): it is stored before it is sent, it has no wait limit, the
// entries go out in `n` order after the order check over owners, and a crash at each storage step neither loses the
// write nor sends it with a new key. Fake sockets: each frame of the server is a step of the test.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, MAX_WRITE_WAIT_MS, newWriteKey, type QueuedWrite, type QueueLink, queueLinkOf, RECONNECT_DELAYS_MS } from '../src/connection.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import type { FerrobaseError, WriteOp } from '../src/protocol.ts'
import type { WriteQueue } from '../src/queue.ts'
import type { NewEntry, QueueStorage, QueueStore, RefusedWrite, StoredEntry, StoredLimits, StoredMutation } from '../src/queue-storage.ts'
import { type FakeSocket, fakeSockets, LIMITS, READY_TIME, ready } from './fake-socket.ts'
import { type Faults, faulty, type StorageOp } from './faulty-storage.ts'
import { note, testId, untilEvent } from './helpers.ts'

const URL = 'wss://queue.test/sync'
const USER = 'alice'
const SCOPE = { server: URL, user: USER }
const SESSION = 'a'.repeat(32)

// An insert of the note named `name` of the user named `owner` (see `note`), as in write-retry.test.ts.
const insert = (name: string, owner = 'alice'): WriteOp[] => [{ op: 'insert', collection: 'notes/notes', row: note(name, owner) }]
const author = (name: string): WriteOp[] => [{ op: 'insert', collection: 'notes/authors', row: { id: testId(name), name } }]
// A write whose frame is larger than the frame limit before the first `ready` (1 048 576 bytes).
const big = (): WriteOp[] => [{ op: 'insert', collection: 'notes/notes', row: note('big', 'alice', { title: 'x'.repeat(1_100_000) }) }]

const mutationOf = (name: string): StoredMutation => ({
    collection: 'notes/notes',
    type: 'insert',
    key: testId(name),
    modified: note(name, 'alice'),
    original: {},
    changes: note(name, 'alice'),
})

/** A stored entry of the write `insert(name)`. */
function newEntry(name: string, extra: Partial<NewEntry> = {}): NewEntry {
    return { key: newWriteKey(), ops: JSON.stringify(insert(name)), mutations: JSON.stringify([mutationOf(name)]), createdAt: 1, sentUnder: null, bytes: 10, ...extra }
}

/** Adds entries of the owner `owner` and closes its store: the entries of an owner that died. */
async function seed(storage: QueueStorage, owner: string, entries: NewEntry[]): Promise<number[]> {
    const store = await storage.open(SCOPE, owner)
    const ns: number[] = []
    for (const each of entries) ns.push(await store.add(each))
    store.close()
    return ns
}

/** The entries in the store, read by a new owner that closes again (call it when no connection of the scope is open). */
async function storedEntries(storage: QueueStorage): Promise<StoredEntry[]> {
    const probe = await storage.open(SCOPE, 'probe')
    const { entries } = await probe.load()
    probe.close()
    return entries
}

/**
 * A wrapper above `faulty` that gives an event when an operation is CALLED (before it can complete), and records the
 * arguments of `add` and `markSent`. `faulty` decides a stop at the call, so at this event a stop `before` has fired.
 */
function observed(storage: QueueStorage) {
    const counts = new Map<StorageOp, number>()
    const waiters: { name: StorageOp; count: number; resolve: () => void }[] = []
    const added: NewEntry[] = []
    const marked: { ns: number[]; sentUnder: number }[] = []

    function called(name: StorageOp): void {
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
            durable: () => store.durable(),
            load: op('load', () => store.load()),
            add: op('add', (entry: NewEntry) => {
                added.push({ ...entry })
                return store.add(entry)
            }),
            markSent: op('markSent', (ns: number[], sentUnder: number) => {
                marked.push({ ns: [...ns], sentUnder })
                return store.markSent(ns, sentUnder)
            }),
            clearOlder: op('clearOlder', (n: number, adopted: (entries: StoredEntry[]) => void) => store.clearOlder(n, adopted)),
            settle: op('settle', (n: number, refused: RefusedWrite | null) => store.settle(n, refused)),
            dismiss: op('dismiss', (key: string) => store.dismiss(key)),
            setLimits: op('setLimits', (limits: StoredLimits) => store.setLimits(limits)),
            onAdopted: (listener) => store.onAdopted(listener),
            destroy: op('destroy', () => store.destroy()),
            close: () => store.close(),
        }
    }

    return {
        storage: { open: async (scope, owner) => wrap(await storage.open(scope, owner)) } satisfies QueueStorage,
        added,
        marked,
        untilCalled(name: StorageOp, count: number): Promise<void> {
            if ((counts.get(name) ?? 0) >= count) return Promise.resolve()
            return new Promise((resolve) => waiters.push({ name, count, resolve }))
        },
    }
}

/** A storage whose `add` resolves with a counter and keeps nothing (10 000 writes stay cheap). */
function counterStorage(): QueueStorage {
    let next = 1
    const store: QueueStore = {
        mode: 'memory',
        notices: [],
        durable: async () => null,
        load: async () => ({ entries: [], refused: [], limits: null }),
        add: async () => next++,
        markSent: async () => {},
        clearOlder: async () => {},
        settle: async () => [],
        dismiss: async () => {},
        setLimits: async () => {},
        onAdopted: () => () => {},
        destroy: async () => {},
        close: () => {},
    }
    return { open: async () => store }
}

const connections: Connection[] = []

interface Opened {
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
function opened(storage: QueueStorage, user = USER): Opened {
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
    const connection = connect({ url: URL, userId: user, webSocketFactory: factory, queue: watch.storage, onProtocolError })
    connections.push(connection)
    const link = queueLinkOf(connection)
    const queue = connection.queue
    if (link === undefined || queue === undefined) throw new Error('a connection with a queue has a link and a queue')
    const untilReported = (code: string) =>
        reports.some((error) => error.code === code) ? Promise.resolve() : new Promise<void>((resolve) => reportWaiters.push({ code, resolve }))
    return { connection, queue, link, sockets, faults, watch, reports, untilReported }
}

/** Resolves when the status of `queue` has `entries` entries: at once, or at the status change. */
function untilEntries(queue: WriteQueue, entries: number): Promise<void> {
    return untilEvent(
        (listener) => queue.subscribe(listener),
        () => queue.status().entries === entries
    )
}

/** Opens the socket and gives its `ready` (sequence number 0, the server's clock `time`). */
function online(socket: FakeSocket | undefined, time = READY_TIME): FakeSocket {
    if (socket === undefined) throw new Error('no socket')
    socket.fireOpen()
    socket.receive(ready(0, SESSION, false, LIMITS, time))
    return socket
}

function writeFrames(socket: FakeSocket | undefined): Record<string, unknown>[] {
    return (socket?.sent ?? []).map((text) => JSON.parse(text) as Record<string, unknown>).filter((frame) => frame.t === 'write')
}

const isWrite = (frame: Record<string, unknown>) => frame.t === 'write'
const withKey = (key: string) => (frame: Record<string, unknown>) => frame.t === 'write' && frame.key === key

/** True when `promise` has not settled after the microtasks that are queued now. */
async function pending(promise: Promise<unknown>): Promise<boolean> {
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

const handlers = {
    onSnapshot: () => {},
    onDelta: () => {},
    onInsert: () => {},
    onUpdate: () => {},
    onDelete: () => {},
}

beforeEach(() => {
    vi.useFakeTimers()
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
    vi.useRealTimers()
})

describe('a write with a queue', () => {
    it('a write is stored before it is sent', async () => {
        const { connection, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        online(sockets[0])
        faults.held.add('add')
        const done = connection.write(insert('n1'))
        await faults.untilHeld('add')
        expect(sockets[0]?.frames().filter((frame) => frame.t === 'write')).toHaveLength(0)
        faults.release()
        const frame = await (sockets[0] as FakeSocket).sentFrame((sent) => sent.t === 'write')
        expect(frame.key).toMatch(/^[0-9a-f]{32}$/)
        sockets[0]?.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
        sockets[0]?.receive({ t: 'commit', seq: 1 })
        await done
    })

    it('the add of a write made on a ready socket carries the time of that ready as sentUnder', async () => {
        const { link, sockets, faults, watch } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        const write = link.write(insert('n1'))
        await socket.sentFrame(withKey(write.key))
        expect(watch.added.map((entry) => [entry.key, entry.sentUnder])).toEqual([[write.key, READY_TIME]])
        expect(faults.log).not.toContain('markSent')
    })

    it('a write with no socket is stored, has no wait limit, and goes out after ready', async () => {
        const inner = memoryQueue()
        const { connection, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const done = connection.write(insert('n1'))
        await faults.untilDone('add', 1)
        vi.advanceTimersByTime(MAX_WRITE_WAIT_MS * 100)
        expect(await pending(done)).toBe(true)
        faults.held.add('markSent')
        const socket = online(sockets[0])
        await faults.untilHeld('markSent')
        expect(writeFrames(socket)).toHaveLength(0)
        faults.release()
        await faults.untilDone('markSent', 1)
        const frame = await socket.sentFrame(isWrite)
        faults.kill()
        const stored = await storedEntries(inner)
        expect(stored.map((entry) => [entry.key, entry.sentUnder])).toEqual([[frame.key, READY_TIME]])
    })

    it('the key and the ops text are the same on the first send, on a resend after a close, and on a send by a new connection over the same storage', async () => {
        const inner = memoryQueue()
        const first = opened(inner)
        await first.faults.untilDone('load', 1)
        online(first.sockets[0])
        const write = first.link.write(insert('n1'))
        const one = await (first.sockets[0] as FakeSocket).sentFrame(isWrite)
        first.sockets[0]?.fireClose()
        vi.advanceTimersByTime(Math.ceil(Math.max(...RECONNECT_DELAYS_MS) * 1.2))
        const two = await online(first.sockets[1]).sentFrame(isWrite)
        first.faults.kill()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const three = await online(second.sockets[0]).sentFrame(isWrite)
        const text = first.watch.added[0]?.ops
        expect(text).toBe(JSON.stringify(insert('n1')))
        for (const frame of [one, two, three]) {
            expect(frame.key).toBe(write.key)
            expect(JSON.stringify(frame.ops)).toBe(text)
        }
    })

    it('50 writes over two collections made with the socket closed arrive in creation order', async () => {
        const { link, sockets, faults, watch } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const made: { write: QueuedWrite; ops: WriteOp[] }[] = []
        for (let index = 0; index < 50; index += 1) {
            const ops = index % 2 === 0 ? insert(`n${index}`) : author(`a${index}`)
            made.push({ write: link.write(ops), ops })
        }
        await made[49]?.write.stored
        const socket = online(sockets[0])
        await socket.sentFrame(withKey(made[49]?.write.key ?? ''))
        const frames = writeFrames(socket)
        expect(frames.map((frame) => frame.key)).toEqual(made.map((each) => each.write.key))
        expect(frames.map((frame) => JSON.stringify(frame.ops))).toEqual(made.map((each) => JSON.stringify(each.ops)))
        expect(watch.marked).toHaveLength(1)
        expect(watch.marked[0]?.ns).toHaveLength(50)
        expect(watch.marked[0]?.sentUnder).toBe(READY_TIME)
    })

    it('the loaded entries go out before a write that the app made before the load ended', async () => {
        const inner = memoryQueue()
        const seeded = [newEntry('n1'), newEntry('n2')]
        await seed(inner, 'dead', seeded)
        const { link, sockets, faults } = opened(inner)
        faults.held.add('load')
        await faults.untilHeld('load')
        const write = link.write(insert('n3'))
        const socket = online(sockets[0])
        expect(writeFrames(socket)).toHaveLength(0)
        faults.release()
        await socket.sentFrame(withKey(write.key))
        expect(writeFrames(socket).map((frame) => frame.key)).toEqual([seeded[0]?.key, seeded[1]?.key, write.key])
    })

    it('a write made after the start goes after the loaded entries', async () => {
        const inner = memoryQueue()
        const seeded = [newEntry('n1'), newEntry('n2')]
        await seed(inner, 'dead', seeded)
        const { link, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const write = link.write(insert('n3'))
        const socket = online(sockets[0])
        await socket.sentFrame(withKey(write.key))
        expect(writeFrames(socket).map((frame) => frame.key)).toEqual([seeded[0]?.key, seeded[1]?.key, write.key])
    })

    it('ok removes the entry from the store at once, and the promise resolves at the commit', async () => {
        const inner = memoryQueue()
        const { connection, queue, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        const done = connection.write(insert('n1'))
        const frame = await socket.sentFrame(isWrite)
        expect(queue.status().entries).toBe(1)
        socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
        await faults.untilDone('settle', 1)
        await untilEntries(queue, 0)
        expect(await pending(done)).toBe(true)
        socket.receive({ t: 'commit', seq: 1 })
        await done
        await queue.whenIdle()
        faults.kill()
        expect(await storedEntries(inner)).toEqual([])
    })

    it('an entry that another connection sent before gets its stored answer and settles after the resumed snapshots', async () => {
        const inner = memoryQueue()
        const [entry] = [newEntry('n1', { sentUnder: READY_TIME - 1000 })]
        await seed(inner, 'dead', [entry as NewEntry])
        const { connection, link, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        connection.subscribe('notes/notes', { where: null }, handlers)
        const socket = sockets[0] as FakeSocket
        socket.fireOpen()
        socket.receive(ready(7, SESSION, false, LIMITS))
        const sub = await socket.sentFrame((frame) => frame.t === 'sub')
        const frame = await socket.sentFrame(withKey(entry?.key ?? ''))
        const [restored] = link.restored.list()
        if (restored === undefined) throw new Error('the loaded entry is listed')
        socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 3 })
        expect(await pending(restored.settled)).toBe(true)
        socket.receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 7 })
        await restored.settled
    })

    it('an ok whose number is the number of ready settles at once', async () => {
        const { connection, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const socket = sockets[0] as FakeSocket
        socket.fireOpen()
        socket.receive(ready(9, SESSION, false, LIMITS))
        const done = connection.write(insert('n1'))
        const frame = await socket.sentFrame(isWrite)
        socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 9 })
        await done
        expect(socket.sent.map((text) => (JSON.parse(text) as { t: string }).t)).not.toContain('commit')
    })

    it('a write larger than the frame limit rejects with frame_too_large and is not stored', async () => {
        const { connection, link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        await expect(connection.write(big())).rejects.toMatchObject({ code: 'frame_too_large' })
        expect(faults.log).not.toContain('add')
        const socket = online(sockets[0])
        const small = link.write(insert('n1'))
        await socket.sentFrame(withKey(small.key))
        expect(faults.log).toContain('add')
    })

    it('write 10 001 rejects with queue_full and is not stored', async () => {
        const { connection, link, faults } = opened(counterStorage())
        await faults.untilDone('load', 1)
        for (let index = 0; index < 10_000; index += 1) link.write(insert('n1'))
        await faults.untilDone('add', 10_000)
        await expect(connection.write(insert('n2'))).rejects.toMatchObject({ code: 'queue_full' })
        expect(faults.log.filter((name) => name === 'add')).toHaveLength(10_000)
        expect(connection.queue?.status().entries).toBe(10_000)
    })

    it('connection.queue is absent with no queue option, and a write then waits 60 s as before', async () => {
        const { factory } = fakeSockets()
        const connection = connect({ url: URL, userId: USER, webSocketFactory: factory })
        connections.push(connection)
        expect(connection.queue).toBeUndefined()
        const result = expect(connection.write(insert('n1'))).rejects.toMatchObject({ code: 'offline' })
        vi.advanceTimersByTime(MAX_WRITE_WAIT_MS)
        await result
    })

    it('the status counts an entry from the write until its answer is in the store', async () => {
        const { connection, queue, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        expect(queue.status().entries).toBe(0)
        const socket = online(sockets[0])
        const done = connection.write(insert('n1'))
        await untilEntries(queue, 1)
        const frame = await socket.sentFrame(isWrite)
        expect(queue.status().entries).toBe(1)
        socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
        await faults.untilDone('settle', 1)
        await untilEntries(queue, 0)
        socket.receive({ t: 'commit', seq: 1 })
        await done
    })

    it('the link lists the loaded entries with no answer, with their numbers', async () => {
        const inner = memoryQueue()
        const seeded = [newEntry('n1'), newEntry('n2')]
        const ns = await seed(inner, 'dead', seeded)
        const { link, sockets } = opened(inner)
        const heard: string[] = []
        await new Promise<void>((resolve) => {
            link.restored.subscribe((write) => {
                heard.push(write.key)
                if (heard.length === 2) resolve()
            })
        })
        expect(heard).toEqual(seeded.map((entry) => entry.key))
        const listed = link.restored.list()
        expect(listed.map((write) => [write.key, write.n, write.mutations, write.createdAt])).toEqual([
            [seeded[0]?.key, ns[0], [mutationOf('n1')], 1],
            [seeded[1]?.key, ns[1], [mutationOf('n2')], 1],
        ])
        expect(ns[0]).toBeLessThan(ns[1] ?? 0)
        const socket = online(sockets[0])
        await socket.sentFrame(withKey(seeded[1]?.key ?? ''))
        const frames = writeFrames(socket)
        frames.forEach((frame, index) => {
            socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: index + 1 })
        })
        expect(link.restored.list()).toEqual([])
        const { factory } = fakeSockets()
        const plain = connect({ url: URL, userId: USER, webSocketFactory: factory })
        connections.push(plain)
        expect(queueLinkOf(plain)).toBeUndefined()
    })

    it('stored resolves when the add is in the store, with no socket and before any answer', async () => {
        const { link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        faults.held.add('add')
        const write = link.write(insert('n1'))
        await faults.untilHeld('add')
        expect(await pending(write.stored)).toBe(true)
        faults.release()
        await write.stored
        expect(await pending(write.answered)).toBe(true)
        const socket = online(sockets[0])
        const frame = await socket.sentFrame(isWrite)
        socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
        socket.receive({ t: 'commit', seq: 1 })
        await write.answered
    })

    it.each([
        {
            code: 'frame_too_large',
            storage: memoryQueue,
            added: false,
            prepare: async (_: Opened): Promise<string[]> => [],
            ops: big,
            heal: async (_: Opened, _keys: string[]) => {},
        },
        {
            code: 'queue_full',
            storage: counterStorage,
            added: false,
            prepare: async ({ link, faults }: Opened): Promise<string[]> => {
                const keys: string[] = []
                for (let index = 0; index < 10_000; index += 1) keys.push(link.write(insert('n1')).key)
                await faults.untilDone('add', 10_000)
                return keys
            },
            ops: () => insert('n2'),
            // The positive control needs room: one entry leaves the queue.
            heal: async ({ connection }: Opened, keys: string[]) => {
                await connection.queue?.discard(keys[0] ?? '')
            },
        },
        {
            code: 'queue_storage',
            storage: memoryQueue,
            added: true,
            prepare: async ({ faults }: Opened): Promise<string[]> => {
                faults.failing.add('add')
                return []
            },
            ops: () => insert('n2'),
            heal: async ({ faults }: Opened, _keys: string[]) => {
                faults.failing.delete('add')
            },
        },
    ])('a write that the queue does not take rejects stored and answered with the same error ($code)', async ({ code, storage, added, prepare, ops, heal }) => {
        const harness = opened(storage())
        await harness.faults.untilDone('load', 1)
        const keys = await prepare(harness)
        const adds = harness.faults.log.filter((name) => name === 'add').length
        const write = harness.link.write(ops())
        const [stored, answered] = await Promise.allSettled([write.stored, write.answered])
        expect(stored).toMatchObject({ status: 'rejected', reason: { code } })
        expect(answered).toMatchObject({ status: 'rejected', reason: { code } })
        expect(stored.status === 'rejected' && answered.status === 'rejected' && stored.reason === answered.reason).toBe(true)
        expect(harness.faults.log.filter((name) => name === 'add').length).toBe(adds + (added ? 1 : 0))
        await heal(harness, keys)
        await harness.link.write(insert('n3')).stored
    })

    it('a refusal of the server rejects answered after stored resolved', async () => {
        const unhandled: unknown[] = []
        const listener = (reason: unknown) => unhandled.push(reason)
        process.on('unhandledRejection', listener)
        try {
            const { link, sockets, faults } = opened(memoryQueue())
            await faults.untilDone('load', 1)
            const socket = online(sockets[0])
            const write = link.write(insert('n1'))
            await write.stored
            const frame = await socket.sentFrame(isWrite)
            socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code: 'rule_denied', message: 'no' } })
            vi.useRealTimers()
            // A macrotask: Node reports an unhandled rejection after the microtasks of the turn.
            await new Promise<void>((done) => setImmediate(done))
            expect(unhandled).toEqual([])
            await expect(write.answered).rejects.toMatchObject({ code: 'rule_denied' })
        } finally {
            process.off('unhandledRejection', listener)
        }
    })

    it('connection.write is the answered promise', async () => {
        const { connection, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const done = connection.write(insert('n1'))
        await faults.untilDone('add', 1)
        expect(await pending(done)).toBe(true)
        const socket = online(sockets[0])
        const frame = await socket.sentFrame(isWrite)
        socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
        socket.receive({ t: 'commit', seq: 1 })
        await done
    })

    it('no write is sent before clearOlder of its entry resolved', async () => {
        const { link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        faults.held.add('clearOlder')
        const socket = online(sockets[0])
        const write = link.write(insert('n1'))
        await faults.untilHeld('clearOlder')
        await write.stored
        expect(writeFrames(socket)).toHaveLength(0)
        faults.release()
        const frame = await socket.sentFrame(isWrite)
        expect(frame.key).toBe(write.key)
    })

    it('a write whose markSent failed is sent at the next drain', async () => {
        const { link, sockets, faults, untilReported } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        faults.failing.add('markSent')
        const first = link.write(insert('n1'))
        await first.stored
        const socket = online(sockets[0])
        await untilReported('queue_storage')
        expect(faults.log.filter((name) => name === 'markSent')).toHaveLength(1)
        expect(writeFrames(socket)).toHaveLength(0)
        faults.failing.delete('markSent')
        const second = link.write(insert('n2'))
        await socket.sentFrame(withKey(second.key))
        expect(writeFrames(socket).map((frame) => frame.key)).toEqual([first.key, second.key])
        expect(faults.log.filter((name) => name === 'markSent')).toHaveLength(2)
    })

    it('an entry that clearOlder adopts goes out before the write that waits, while the call waits for a living owner', async () => {
        const inner = memoryQueue()
        // As contract case 22: the dead owner is open while the call starts, and closes while the call waits.
        const dying = await inner.open(SCOPE, 'dying')
        const adopted = newEntry('d1')
        await dying.add(adopted)
        const living = await inner.open(SCOPE, 'living')
        const older = await living.add(newEntry('l2'))
        const { link, sockets, faults, watch } = opened(inner)
        await faults.untilDone('load', 1)
        const heard: string[] = []
        link.restored.subscribe((write) => heard.push(write.key))
        const socket = online(sockets[0])
        const write = link.write(insert('n3'))
        await write.stored
        await watch.untilCalled('clearOlder', 1)
        expect(writeFrames(socket)).toHaveLength(0)
        dying.close()
        await socket.sentFrame(withKey(adopted.key))
        expect(heard).toEqual([adopted.key])
        expect(writeFrames(socket).map((frame) => frame.key)).toEqual([adopted.key])
        await living.settle(older, null)
        await socket.sentFrame(withKey(write.key))
        expect(writeFrames(socket).map((frame) => frame.key)).toEqual([adopted.key, write.key])
        living.close()
    })
})

// One write; the storage operations of its life on a ready socket: add, clearOlder, settle. With no socket at the
// write: add, then at the ready markSent, clearOlder, settle. (The brief's table named add, settle; clearOlder, the order
// check of spec decision 33, is a storage step too, so it has rows of its own.)
const POINTS = [
    { name: 'before the add', online: true, stop: [1, 'before'], op: 'add', reached: true, answer: false, firstSends: false, secondSends: false },
    { name: 'after the add, before the frame', online: true, stop: [1, 'after'], op: 'add', reached: true, answer: false, firstSends: false, secondSends: true },
    { name: 'after the add, before the order check', online: true, stop: [2, 'before'], op: 'clearOlder', reached: true, answer: false, firstSends: false, secondSends: true },
    { name: 'after the order check, before the frame', online: true, stop: [2, 'after'], op: 'clearOlder', reached: true, answer: false, firstSends: false, secondSends: true },
    { name: 'after the frame, before the answer', online: true, stop: [3, 'before'], op: 'settle', reached: false, answer: false, firstSends: true, secondSends: true },
    { name: 'after the answer, before the removal', online: true, stop: [3, 'before'], op: 'settle', reached: true, answer: true, firstSends: true, secondSends: true },
    { name: 'after the removal', online: true, stop: [3, 'after'], op: 'settle', reached: true, answer: true, firstSends: true, secondSends: false },
    { name: 'offline: after the add', online: false, stop: [1, 'after'], op: 'add', reached: true, answer: false, firstSends: false, secondSends: true },
    { name: 'offline, then ready: before markSent', online: false, stop: [2, 'before'], op: 'markSent', reached: true, answer: false, firstSends: false, secondSends: true },
    { name: 'offline, then ready: after markSent, before the frame', online: false, stop: [2, 'after'], op: 'markSent', reached: true, answer: false, firstSends: false, secondSends: true },
    { name: 'offline, then ready: after the order check, before the frame', online: false, stop: [3, 'after'], op: 'clearOlder', reached: true, answer: false, firstSends: false, secondSends: true },
] as const

describe('crash points', () => {
    it.each(POINTS)('$name', async (row) => {
        const inner = memoryQueue()
        const first = opened(inner)
        await first.faults.untilDone('load', 1)
        const socket = first.sockets[0] as FakeSocket
        if (row.online) online(socket)
        const [count, mode] = row.stop
        const base = first.faults.log.length
        first.faults.stopAt(count, mode)
        const write: QueuedWrite = first.link.write(insert('n1'))
        if (!row.online && row.op !== 'add') {
            await write.stored
            online(socket)
        }
        if (row.firstSends) {
            const frame = await socket.sentFrame(isWrite)
            if (row.answer) socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
        }
        if (row.reached) {
            // The event of the stop: a stop `before` fires when the operation is called, a stop `after` when it completed.
            if (mode === 'before') await first.watch.untilCalled(row.op, 1)
            else await first.faults.untilDone(row.op, 1)
            expect(first.faults.log.slice(base)[count - 1]).toBe(row.op)
        }
        first.faults.kill()
        expect(writeFrames(socket).length).toBe(row.firstSends ? 1 : 0)
        if (row.name === 'after the frame, before the answer') {
            const [stored] = await storedEntries(inner)
            expect(stored?.key).toBe(write.key)
            expect(stored?.sentUnder).not.toBeNull()
        }

        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const again = online(second.sockets[0])
        if (row.secondSends) {
            const frame = await again.sentFrame(isWrite)
            expect(frame.key).toBe(write.key)
            expect(JSON.stringify(frame.ops)).toBe(JSON.stringify(insert('n1')))
        } else {
            const own = second.link.write(insert('n2'))
            await again.sentFrame(withKey(own.key))
            expect(writeFrames(again).map((frame) => frame.key)).toEqual([own.key])
        }
        const made = new Set([write.key, ...second.watch.added.map((entry) => entry.key)])
        for (const frame of writeFrames(again)) expect(made.has(String(frame.key))).toBe(true)
    })
})
