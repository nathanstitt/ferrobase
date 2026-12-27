// The life of the stored queue (sync 2c plan, Task 14): close keeps it, sign-out deletes it, a connect for another user
// purges it, a failed store refuses writes, and a connection adopts the entries of one that died, in `n` order over
// connections (spec decision 33). Fake sockets: each frame of the server is a step of the test.

import { afterEach, beforeEach, describe, expect, it, onTestFailed, vi } from 'vitest'
import { connect, type QueuedWrite } from '../src/connection.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import type { FerrobaseError, WriteOp } from '../src/protocol.ts'
import type { QueueStorage, QueueStore } from '../src/queue-storage.ts'
import { type FakeSocket, fakeSockets, fakeToken } from './fake-socket.ts'
import { testId, untilEvent } from './helpers.ts'
import {
    authOf,
    closeConnections,
    connections,
    handlers,
    insert,
    isWrite,
    newEntry,
    online,
    opened,
    pending,
    SCOPE,
    seed,
    stored,
    URL,
    USER,
    untilEntries,
    withKey,
    writeFrames,
} from './queue-kit.ts'

/** An update of the title of the note `x` of alice. */
const setX = (value: string): WriteOp[] => [{ op: 'update', collection: 'notes/notes', id: testId('x'), set: { title: value } }]

/** The `ok` of `frame` and the commit of `seq`. */
function answer(socket: FakeSocket, frame: Record<string, unknown>, seq: number): void {
    socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq })
    socket.receive({ t: 'commit', seq })
}

const keysOn = (socket: FakeSocket | undefined) => writeFrames(socket).map((frame) => frame.key)

/** A storage whose stores have the notice `queue_unavailable` and the mode `memory`, over a memory storage. */
function unavailableStorage(): QueueStorage {
    const inner = memoryQueue()
    return {
        async open(scope, owner) {
            const store = await inner.open(scope, owner)
            const stub: QueueStore = {
                mode: 'memory',
                notices: [{ code: 'queue_unavailable', entries: 0 }],
                documents: store.documents,
                durable: () => store.durable(),
                load: () => store.load(),
                add: (entry) => store.add(entry),
                markSent: (ns, sentUnder) => store.markSent(ns, sentUnder),
                markHeld: (n, heldFor) => store.markHeld(n, heldFor),
                clearOlder: (n, adopted) => store.clearOlder(n, adopted),
                settle: (n, refused) => store.settle(n, refused),
                dismiss: (key) => store.dismiss(key),
                setLimits: (limits) => store.setLimits(limits),
                onAdopted: (listener) => store.onAdopted(listener),
                markClear: () => store.markClear(),
                clearPending: () => store.clearPending(),
                destroy: () => store.destroy(),
                close: () => store.close(),
            }
            return stub
        },
        close: async () => {
            await inner.close?.()
        },
    }
}

beforeEach(() => {
    vi.useFakeTimers()
})

afterEach(() => {
    closeConnections()
    vi.useRealTimers()
})

describe('close and sign-out', () => {
    it('close rejects the writes with no answer with closed and keeps them in the store', async () => {
        const inner = memoryQueue()
        const first = opened(inner)
        await first.faults.untilDone('load', 1)
        const socket = online(first.sockets[0])
        const onWire = first.connection.write(insert('n1'))
        const sent = await socket.sentFrame(isWrite)
        first.faults.held.add('clearOlder')
        const waiting = first.link.write(insert('n2'))
        await first.faults.untilHeld('clearOlder')
        first.connection.close()
        await expect(onWire).rejects.toMatchObject({ code: 'closed', message: 'The connection was closed; the write stays in the queue for the next connection' })
        await expect(waiting.answered).rejects.toMatchObject({ code: 'closed' })
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const again = online(second.sockets[0])
        await again.sentFrame(withKey(waiting.key))
        expect(keysOn(again)).toEqual([sent.key, waiting.key])
    })

    it('a close while the add of a write waits: stored settles before answered rejects', async () => {
        const { connection, link, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        faults.held.add('add')
        const write = link.write(insert('n1'))
        await faults.untilHeld('add')
        const order: string[] = []
        write.stored.then(
            () => order.push('stored'),
            () => order.push('stored')
        )
        write.answered.catch(() => order.push('answered'))
        connection.close()
        expect(await pending(write.answered)).toBe(true)
        faults.release()
        await expect(write.answered).rejects.toMatchObject({ code: 'closed' })
        await write.stored
        expect(order).toEqual(['stored', 'answered'])
    })

    it('close resolves a write that the server answered ok', async () => {
        const { connection, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        const done = connection.write(insert('n1'))
        const frame = await socket.sentFrame(isWrite)
        socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
        connection.close()
        await done
    })

    it.each([
        ['close', 'closed'],
        ['signOut', 'signed_out'],
    ] as const)('%s rejects answered of the link writes, and the restored writes settled, with %s', async (how, code) => {
        const inner = memoryQueue()
        const entry = newEntry('n0')
        await seed(inner, 'dead', [entry])
        const { connection, link, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const live = link.write(insert('n1'))
        await live.stored
        const [restored] = link.restored.list()
        if (restored === undefined) throw new Error('the loaded entry is listed')
        if (how === 'close') connection.close()
        else await connection.signOut()
        await expect(live.answered).rejects.toMatchObject({ code })
        await expect(restored.settled).rejects.toMatchObject({ code })
    })

    it('after unsupported_protocol the answered of a live write and the settled of a restored write stay pending', async () => {
        const inner = memoryQueue()
        await seed(inner, 'dead', [newEntry('n0')])
        const { link, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const live = link.write(insert('n1'))
        await live.stored
        const [restored] = link.restored.list()
        if (restored === undefined) throw new Error('the loaded entry is listed')
        const socket = sockets[0] as FakeSocket
        socket.fireOpen()
        socket.receive({ t: 'error', code: 'unsupported_protocol', message: 'old client' })
        socket.fireClose(4001)
        expect(await pending(live.answered)).toBe(true)
        expect(await pending(restored.settled)).toBe(true)
    })

    it('signOut rejects the writes with signed_out and deletes the store', async () => {
        const inner = memoryQueue()
        const { connection, queue, link, sockets, faults, watch } = opened(inner)
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        await faults.untilDone('setLimits', 1)
        const one = link.write(insert('n1'))
        const two = link.write(insert('n2'))
        await two.stored
        expect(queue.status().entries).toBe(2)
        await connection.signOut()
        await expect(one.answered).rejects.toMatchObject({ code: 'signed_out', message: 'The user signed out before the server answered; the write was deleted' })
        await expect(two.answered).rejects.toMatchObject({ code: 'signed_out' })
        expect(faults.log.at(-1)).toBe('destroy')
        // signOut closes the storage object after the destroy.
        expect(watch.calls.slice(-2)).toEqual(['destroy', 'storage.close'])
        const probe = await inner.open(SCOPE, 'probe')
        expect(await probe.load()).toEqual({ entries: [], refused: [], limits: null })
        probe.close()
        expect(socket.closeCalls).toBe(1)
        await connection.signOut()
    })

    it('a write while auth signs out rejects with signed_out and sends nothing, also before the connection stops', async () => {
        // Final review of 1c, item 7: a listener of the app that was added before `connect` runs first, so the
        // connection is still open while the state is `signingOut`.
        const auth = authOf(USER)
        let release: () => void = () => {}
        auth.onSignOut(
            () =>
                new Promise<void>((resolve) => {
                    release = resolve
                })
        )
        const { link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        await faults.untilDone('setLimits', 1)
        const signingOut = auth.signOut()
        await untilEvent(
            (listener) => auth.subscribe(listener),
            () => auth.state === 'signingOut'
        )
        const write = link.write(insert('n1'))
        write.answered.catch(() => {})
        const outcome = await write.stored.then(
            () => 'stored',
            (error: FerrobaseError) => error.code
        )
        expect(outcome).toBe('signed_out')
        expect(writeFrames(socket)).toEqual([])
        release()
        await signingOut
    })

    it('a write with no queue while auth signs out rejects with signed_out and sends nothing', async () => {
        const auth = authOf(USER)
        let release: () => void = () => {}
        auth.onSignOut(
            () =>
                new Promise<void>((resolve) => {
                    release = resolve
                })
        )
        const { sockets, factory } = fakeSockets()
        const connection = connect({ url: URL, auth, webSocketFactory: factory })
        connections.push(connection)
        const socket = online(sockets[0])
        const signingOut = auth.signOut()
        await untilEvent(
            (listener) => auth.subscribe(listener),
            () => auth.state === 'signingOut'
        )
        const written = connection.write(insert('n1'))
        written.catch(() => {})
        // A connection with no queue sends a write at once when the socket is ready.
        expect(writeFrames(socket)).toEqual([])
        await expect(written).rejects.toMatchObject({ code: 'signed_out' })
        release()
        await signingOut
    })

    it('signOut with an entry on the wire: the entry is not sent again by a later connection', async () => {
        const inner = memoryQueue()
        const first = opened(inner)
        await first.faults.untilDone('load', 1)
        const socket = online(first.sockets[0])
        const old = first.link.write(insert('n1'))
        await socket.sentFrame(withKey(old.key))
        await first.connection.signOut()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const again = online(second.sockets[0])
        const own = second.link.write(insert('n2'))
        await again.sentFrame(withKey(own.key))
        expect(keysOn(again)).toEqual([own.key])
    })

    it('a storage of the app with only open: signOut resolves and deletes the store, and close reports nothing', async () => {
        const inner = memoryQueue()
        const own: QueueStorage = { open: (scope, owner) => inner.open(scope, owner) }
        const reports: unknown[] = []
        const make = () => {
            const { factory } = fakeSockets()
            const made = connect({ url: URL, auth: authOf(USER), webSocketFactory: factory, queue: own, onProtocolError: (error) => reports.push(error) })
            connections.push(made)
            return made
        }
        const queueOf = (connection: ReturnType<typeof make>) => {
            if (connection.queue === undefined) throw new Error('no queue')
            return connection.queue
        }
        const first = make()
        const written = first.write(insert('n1'))
        await untilEntries(queueOf(first), 1)
        first.close()
        await expect(written).rejects.toMatchObject({ code: 'closed' })
        const second = make()
        await untilEntries(queueOf(second), 1)
        await second.signOut()
        const probe = await inner.open(SCOPE, 'probe')
        expect(await probe.load()).toEqual({ entries: [], refused: [], limits: null })
        probe.close()
        expect(reports).toEqual([])
    })

    it('close() reports a store and a storage that fail to close as queue_storage, and the close goes on', async () => {
        const inner = memoryQueue()
        const calls: string[] = []
        const failing: QueueStorage = {
            async open(scope, owner) {
                const store = await inner.open(scope, owner)
                const stub: QueueStore = {
                    mode: store.mode,
                    notices: store.notices,
                    documents: store.documents,
                    durable: () => store.durable(),
                    load: () => store.load(),
                    add: (entry) => store.add(entry),
                    markSent: (ns, sentUnder) => store.markSent(ns, sentUnder),
                    markHeld: (n, heldFor) => store.markHeld(n, heldFor),
                    clearOlder: (n, adopted) => store.clearOlder(n, adopted),
                    settle: (n, refused) => store.settle(n, refused),
                    dismiss: (key) => store.dismiss(key),
                    setLimits: (limits) => store.setLimits(limits),
                    onAdopted: (listener) => store.onAdopted(listener),
                    markClear: () => store.markClear(),
                    clearPending: () => store.clearPending(),
                    destroy: () => store.destroy(),
                    close: () => {
                        calls.push('store.close')
                        store.close()
                        throw new Error('the store file is locked')
                    },
                }
                return stub
            },
            close: () => {
                calls.push('storage.close')
                return Promise.reject(new Error('the disk is gone'))
            },
        }
        const reports: FerrobaseError[] = []
        let reported: () => void = () => {}
        const twoReports = new Promise<void>((resolve) => {
            reported = () => {
                if (reports.length === 2) resolve()
            }
        })
        const { factory } = fakeSockets()
        const made = connect({
            url: URL,
            auth: authOf(USER),
            webSocketFactory: factory,
            queue: failing,
            onProtocolError: (error) => {
                reports.push(error)
                reported()
            },
        })
        connections.push(made)
        const queue = made.queue
        if (queue === undefined) throw new Error('no queue')
        const written = made.write(insert('n1'))
        await untilEntries(queue, 1)
        made.close()
        await expect(written).rejects.toMatchObject({ code: 'closed' })
        expect(made.status()).toBe('closed')
        // A hang here fails at vitest's time-out with the reports that came.
        onTestFailed(({ task }) => {
            const error = task.result?.errors?.[0]
            if (error !== undefined) error.message = `${error.message} (the test waited for two reports; it got: ${reports.map((each) => each.message).join(' | ') || 'none'})`
        })
        await twoReports
        expect(calls).toEqual(['store.close', 'storage.close'])
        expect(reports.map((error) => [error.code, error.message])).toEqual([
            ['queue_storage', 'The offline queue could not close its store: the store file is locked'],
            ['queue_storage', 'The offline queue could not close its storage: the disk is gone'],
        ])
    })

    it('signOut with no queue closes the connection and resolves', async () => {
        const { factory } = fakeSockets()
        const connection = connect({ url: URL, auth: () => fakeToken(USER), webSocketFactory: factory })
        connections.push(connection)
        await connection.signOut()
        expect(connection.status()).toBe('closed')
    })
})

describe('a permanent failure', () => {
    // A refused token is not a permanent failure: see 'signOut after the end of the session deletes the store'.
    it.each([['unsupported_protocol', 4001]] as const)('%s keeps the entries and their promises, reports one time, and refuses a new write', async (code, closeCode) => {
        const inner = memoryQueue()
        const { connection, link, sockets, faults, reports } = opened(inner)
        await faults.untilDone('load', 1)
        const one = link.write(insert('n1'))
        const two = link.write(insert('n2'))
        await two.stored
        const socket = sockets[0] as FakeSocket
        socket.fireOpen()
        socket.receive({ t: 'error', code, message: `refused: ${code}` })
        socket.fireClose(closeCode)
        expect(await pending(one.answered)).toBe(true)
        expect(await pending(two.answered)).toBe(true)
        await expect(connection.write(insert('n3'))).rejects.toMatchObject({ code })
        expect(reports.filter((error) => error.code === code)).toHaveLength(1)
        faults.kill()
        expect((await stored(inner)).entries.map((each) => each.key)).toEqual([one.key, two.key])
        const next = opened(inner)
        await next.faults.untilDone('load', 1)
        const again = online(next.sockets[0])
        await again.sentFrame(withKey(two.key))
        expect(keysOn(again)).toEqual([one.key, two.key])
    })

    it('signOut after the end of the session deletes the store', async () => {
        const inner = memoryQueue()
        const { connection, link, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const write = link.write(insert('n1'))
        await write.stored
        const socket = sockets[0] as FakeSocket
        socket.fireOpen()
        socket.receive({ t: 'error', code: 'session_ended', message: 'the session ended' })
        socket.fireClose(4003)
        // The end keeps the store (ruling R-d): the write ends with `closed`, its entry stays.
        await expect(write.answered).rejects.toMatchObject({ code: 'closed' })
        expect((await stored(inner)).entries).toHaveLength(1)
        await connection.signOut()
        expect(await stored(inner)).toEqual({ entries: [], refused: [] })
    })
})

describe('users and failed stores', () => {
    it('a connect for another user deletes the store of the first user and reports queue_purged with the count', async () => {
        const inner = memoryQueue()
        const alice = opened(inner)
        await alice.faults.untilDone('load', 1)
        const keys = [alice.link.write(insert('n1')), alice.link.write(insert('n2'))].map((each) => each.key)
        await alice.faults.untilDone('add', 2)
        alice.faults.kill()
        const bob = opened(inner, 'bob')
        await bob.untilReported('queue_purged')
        const purged = bob.reports.filter((error) => error.code === 'queue_purged')
        expect(purged).toHaveLength(1)
        expect(purged[0]?.message).toContain('2')
        const socket = online(bob.sockets[0])
        const own = bob.link.write(insert('b1', 'bob'))
        await socket.sentFrame(withKey(own.key))
        expect(keysOn(socket)).toEqual([own.key])
        expect(keys.some((key) => keysOn(socket).includes(key))).toBe(false)
        bob.faults.kill()
        expect((await stored(inner)).entries).toEqual([])
    })

    it('a connect for another user does not delete the store of a connection that is open', async () => {
        const inner = memoryQueue()
        const alice = opened(inner)
        await alice.faults.untilDone('load', 1)
        const write = alice.link.write(insert('n1'))
        await write.stored
        const bob = opened(inner, 'bob')
        await bob.faults.untilDone('load', 1)
        const socket = online(alice.sockets[0])
        await socket.sentFrame(withKey(write.key))
        expect(bob.reports).toEqual([])
    })

    it('a failed load is reported one time, every write rejects with queue_storage, and no write frame is sent', async () => {
        const inner = memoryQueue()
        const entry = newEntry('n0')
        await seed(inner, 'dead', [entry])
        const harness = opened(inner)
        harness.faults.failing.add('load')
        const early = harness.link.write(insert('n1'))
        await harness.untilReported('queue_storage')
        await expect(early.stored).rejects.toMatchObject({ code: 'queue_storage' })
        await expect(harness.link.write(insert('n2')).answered).rejects.toMatchObject({ code: 'queue_storage' })
        expect(harness.reports.filter((error) => error.code === 'queue_storage')).toHaveLength(1)
        harness.connection.subscribe('notes/notes', { where: null }, handlers)
        const socket = online(harness.sockets[0])
        await socket.sentFrame((frame) => frame.t === 'sub')
        expect(keysOn(socket)).toEqual([])
        harness.faults.kill()
        const next = opened(inner)
        await next.faults.untilDone('load', 1)
        const again = online(next.sockets[0])
        await again.sentFrame(withKey(entry.key))
    })

    it('a failed add rejects that write with queue_storage; the entries before it stay and are sent', async () => {
        const { link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const good = link.write(insert('n1'))
        await good.stored
        faults.failing.add('add')
        const bad = link.write(insert('n2'))
        await expect(bad.answered).rejects.toMatchObject({ code: 'queue_storage' })
        const socket = online(sockets[0])
        await socket.sentFrame(withKey(good.key))
        expect(keysOn(socket)).toEqual([good.key])
    })

    it('the notice queue_unavailable is reported one time and the status says memory', async () => {
        const harness = opened(unavailableStorage())
        await harness.untilReported('queue_unavailable')
        await harness.faults.untilDone('load', 1)
        expect(harness.reports.filter((error) => error.code === 'queue_unavailable')).toHaveLength(1)
        expect(harness.queue.status().mode).toBe('memory')
    })
})

describe('several connections on one storage', () => {
    it('two connections on one storage each send their own entries', async () => {
        const inner = memoryQueue()
        const a = opened(inner)
        const b = opened(inner)
        await a.faults.untilDone('load', 1)
        await b.faults.untilDone('load', 1)
        // A's adds end before B's: the numbers are a1, a2, b1, b2 (two connections' adds can interleave).
        const ofA = [a.link.write(insert('a1')), a.link.write(insert('a2'))]
        await ofA[1]?.stored
        const ofB = [b.link.write(insert('b1')), b.link.write(insert('b2'))]
        await ofB[1]?.stored
        const socketA = online(a.sockets[0])
        const socketB = online(b.sockets[0])
        // A's entries are older: B's wait for them (spec decision 33).
        await socketA.sentFrame(withKey(ofA[1]?.key ?? ''))
        for (const [index, frame] of writeFrames(socketA).entries()) answer(socketA, frame, index + 1)
        await socketB.sentFrame(withKey(ofB[1]?.key ?? ''))
        expect(keysOn(socketA)).toEqual(ofA.map((each) => each.key))
        expect(keysOn(socketB)).toEqual(ofB.map((each) => each.key))
    })

    it('when a connection dies, the other one adopts its entries and sends them with the same keys', async () => {
        const inner = memoryQueue()
        const a = opened(inner)
        const b = opened(inner)
        await a.faults.untilDone('load', 1)
        await b.faults.untilDone('load', 1)
        const heard: { key: string; n: number }[] = []
        b.link.restored.subscribe((write) => heard.push({ key: write.key, n: write.n }))
        const ofA = [a.link.write(insert('a1')), a.link.write(insert('a2'))]
        await ofA[1]?.stored
        a.faults.kill()
        await untilEntries(b.queue, 2)
        const own = b.link.write(insert('b1'))
        await own.stored
        const socket = online(b.sockets[0])
        await socket.sentFrame(withKey(own.key))
        expect(keysOn(socket)).toEqual([...ofA.map((each) => each.key), own.key])
        expect(heard.map((each) => each.key)).toEqual(ofA.map((each) => each.key))
        expect(heard[0]?.n).toBeLessThan(heard[1]?.n ?? 0)
    })

    it('the order over connections: a newer write waits for the older entry of a living connection', async () => {
        const inner = memoryQueue()
        const a = opened(inner)
        const b = opened(inner)
        await a.faults.untilDone('load', 1)
        await b.faults.untilDone('load', 1)
        const older = a.link.write(setX('1'))
        await older.stored
        const newer = b.link.write(setX('2'))
        await newer.stored
        const socketB = online(b.sockets[0])
        await b.watch.untilCalled('clearOlder', 1)
        b.connection.subscribe('notes/notes', { where: null }, handlers)
        await socketB.sentFrame((frame) => frame.t === 'sub')
        expect(keysOn(socketB)).toEqual([])
        const socketA = online(a.sockets[0])
        const first = await socketA.sentFrame(withKey(older.key))
        answer(socketA, first, 1)
        const second = await socketB.sentFrame(withKey(newer.key))
        // The fake server's log: X=1, then X=2.
        expect([first, second].map((frame) => JSON.stringify(frame.ops))).toEqual([JSON.stringify(setX('1')), JSON.stringify(setX('2'))])
    })

    it('the order over connections: a connection that dies with an older entry gives it to the newer one, which sends it first', async () => {
        const inner = memoryQueue()
        const a = opened(inner)
        const b = opened(inner)
        await a.faults.untilDone('load', 1)
        await b.faults.untilDone('load', 1)
        const heard: string[] = []
        b.link.restored.subscribe((write) => heard.push(write.key))
        const older = a.link.write(setX('1'))
        await older.stored
        a.faults.kill()
        const newer = b.link.write(setX('2'))
        await newer.stored
        const socket = online(b.sockets[0])
        await socket.sentFrame(withKey(newer.key))
        expect(keysOn(socket)).toEqual([older.key, newer.key])
        expect(heard).toEqual([older.key])
    })

    it('the order over connections: three connections, one dead, do not wait for each other', async () => {
        const inner = memoryQueue()
        const a = opened(inner)
        await a.faults.untilDone('load', 1)
        const a1 = a.link.write(insert('a1'))
        await a1.stored
        a.faults.kill()
        // B starts first and loads a1; C starts after (a living B holds a1).
        const b = opened(inner)
        await b.faults.untilDone('load', 1)
        await new Promise<void>((resolve) => {
            if (b.link.restored.list().length > 0) resolve()
            else b.link.restored.subscribe(() => resolve())
        })
        const c = opened(inner)
        await c.faults.untilDone('load', 1)
        const c2 = c.link.write(insert('c2'))
        await c2.stored
        const b3 = b.link.write(insert('b3'))
        await b3.stored
        const socketB = online(b.sockets[0])
        const socketC = online(c.sockets[0])
        const first = await socketB.sentFrame(withKey(a1.key))
        // B's own b3 waits for c2 of living C; C's c2 waits for a1, which B holds: B sends a1 first.
        expect(keysOn(socketB)).toEqual([a1.key])
        expect(keysOn(socketC)).toEqual([])
        answer(socketB, first, 1)
        const second = await socketC.sentFrame(withKey(c2.key))
        answer(socketC, second, 2)
        const third = await socketB.sentFrame(withKey(b3.key))
        answer(socketB, third, 3)
        await Promise.all([c2.answered, b3.answered])
    })

    it('the order over connections: the entries of a dead connection above a newer write wait for their turn', async () => {
        const inner = memoryQueue()
        const d = opened(inner)
        const b = opened(inner)
        await d.faults.untilDone('load', 1)
        await b.faults.untilDone('load', 1)
        const d1 = d.link.write(insert('d1'))
        await d1.stored
        const b2 = b.link.write(insert('b2'))
        await b2.stored
        const d3 = d.link.write(insert('d3'))
        await d3.stored
        d.faults.kill()
        await untilEntries(b.queue, 3)
        const socket = online(b.sockets[0])
        const order = [d1.key, b2.key, d3.key]
        // The frames go out in `n` order: d3 of the dead connection after the newer b2. (The order checks of the three
        // start in one pass, so the three can be on the wire together; the old form of this test waited for the answer
        // of each one, which only the timing of the checks gave.)
        const frames: Record<string, unknown>[] = []
        for (const key of order) frames.push(await socket.sentFrame(withKey(key)))
        expect(keysOn(socket)).toEqual(order)
        for (const [index, frame] of frames.entries()) answer(socket, frame, index + 1)
    })

    it('an entry that two connections hold is sent with one key', async () => {
        const inner = memoryQueue()
        const a = opened(inner)
        const b = opened(inner)
        await a.faults.untilDone('load', 1)
        await b.faults.untilDone('load', 1)
        const write: QueuedWrite = a.link.write(insert('n1'))
        await write.stored
        await a.faults.loseOwnership()
        await untilEntries(b.queue, 1)
        const socketA = online(a.sockets[0])
        const socketB = online(b.sockets[0])
        const fromA = await socketA.sentFrame(withKey(write.key))
        const fromB = await socketB.sentFrame(withKey(write.key))
        expect(keysOn(socketA)).toEqual([write.key])
        expect(keysOn(socketB)).toEqual([write.key])
        answer(socketA, fromA, 1)
        // The server has the key: it answers the second send with the stored number.
        socketB.receive({ t: 'writeResult', id: fromB.id, ok: true, seq: 1 })
        socketB.receive({ t: 'commit', seq: 1 })
        await write.answered
        await Promise.all([a.queue.whenIdle(), b.queue.whenIdle()])
        a.faults.kill()
        b.faults.kill()
        expect((await stored(inner)).entries).toEqual([])
    })
})
