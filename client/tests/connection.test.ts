import { afterEach, beforeEach, describe, expect, it, type MockInstance, vi } from 'vitest'
import { type Connection, connect, FerrobaseError, RECONNECT_DELAYS_MS, type Row } from '../src/index.ts'
import { type FakeSocket, fakeSockets, ready } from './fake-socket.ts'
import { note, waitFor } from './helpers.ts'
import { Gate } from './sockets.ts'
import { startServer, type TestServer } from './server.ts'

interface Collected {
    snapshots: Row[][]
    deltas: { rows: Row[]; deletes: string[] }[]
    inserts: Row[]
    updates: Row[]
    deletes: string[]
}

function collector(): { handlers: Parameters<Connection['subscribe']>[2]; seen: Collected } {
    const seen: Collected = { snapshots: [], deltas: [], inserts: [], updates: [], deletes: [] }
    return {
        seen,
        handlers: {
            onSnapshot: (rows) => seen.snapshots.push(rows),
            onDelta: (rows, deletes) => seen.deltas.push({ rows, deletes }),
            onInsert: (row) => seen.inserts.push(row),
            onUpdate: (row) => seen.updates.push(row),
            onDelete: (id) => seen.deletes.push(id),
        },
    }
}

describe('connection', () => {
    let server: TestServer
    const connections: Connection[] = []

    function open(userId: string, gate?: Gate): Connection {
        const connection = connect({ url: server.wsUrl, userId, webSocketFactory: gate?.factory })
        connections.push(connection)
        return connection
    }

    beforeEach(async () => {
        server = await startServer()
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    it('a subscription gets a snapshot and then inserts from another connection', async () => {
        const alice = open('alice')
        const bob = open('bob')
        const { handlers, seen } = collector()
        alice.subscribe('notes/notes', { where: null }, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the snapshot')
        expect(seen.snapshots[0]).toEqual([])

        await bob.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'bob') }])
        await waitFor(() => seen.inserts.length === 1, 'the insert from bob')
        expect(seen.inserts[0]).toMatchObject({ id: 'n1', owner: 'bob', title: 'Note n1' })
    })

    it('write resolves only after the change is in the stream', async () => {
        const alice = open('alice')
        const { handlers, seen } = collector()
        alice.subscribe('notes/notes', { where: null }, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the snapshot')

        await alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        expect(seen.inserts.map((row) => row.id)).toEqual(['n1'])
    })

    it('a rejected write rejects with the server code', async () => {
        const alice = open('alice')
        const result = alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice', { title: '   ' }) }])
        await expect(result).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'hook_rejected' && error.message === 'A note needs a title'
        )
    })

    it('a row value that is not a scalar rejects with invalid_row', async () => {
        const alice = open('alice')
        const row = { ...note('n1', 'alice'), title: [] } as unknown as Row
        const result = alice.write([{ op: 'insert', collection: 'notes/notes', row }])
        await expect(result).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_row')
        await alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'alice') }])
    })

    it('after a server restart the connection opens again and subscribes again', async () => {
        const alice = open('alice')
        const bob = open('bob')
        const { handlers, seen } = collector()
        alice.subscribe('notes/notes', { where: null }, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the first snapshot')
        await waitFor(() => bob.status() === 'open', 'bob to be open')

        await server.restart()
        await waitFor(() => bob.status() === 'open', 'bob to be open again')
        // The same data directory: the session resumes, and the subscription gets a delta.
        await waitFor(() => seen.deltas.length === 1, 'the delta after the restart')
        expect(seen.snapshots).toHaveLength(1)
        await bob.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'bob') }])

        await waitFor(() => seen.inserts.some((row) => row.id === 'n2'), 'the insert after the restart')
        expect(alice.status()).toBe('open')
    })

    it('a write while the connection waits to retry is never sent and rejects with offline at the limit', async () => {
        const alice = connect({ url: server.wsUrl, userId: 'alice', maxWriteWaitMs: 300 })
        connections.push(alice)
        await waitFor(() => alice.status() === 'open', 'alice to be open')
        await server.stop()
        await waitFor(() => alice.status() === 'closed', 'alice to notice the close')

        const result = alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        await expect(result).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'offline')
    })

    it('a subscription to an unknown collection reports the server error', async () => {
        const alice = open('alice')
        let reported: FerrobaseError | null = null
        alice.subscribe('nope', { where: null }, { ...collector().handlers, onError: (error) => (reported = error) })
        await waitFor(() => reported !== null, 'the error of the sub')
        expect((reported as FerrobaseError | null)?.code).toBe('unknown_collection')
    })

    it('a write that the server committed survives a close before its commit and settles after the delta that holds it', async () => {
        const gate = new Gate()
        gate.dropped.add('commit')
        const alice = open('alice', gate)
        const { handlers, seen } = collector()
        alice.subscribe('notes/notes', { where: null }, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the first snapshot')

        let outcome: 'pending' | 'resolved' | 'rejected' = 'pending'
        const result = alice
            .write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
            .then(
                () => (outcome = 'resolved'),
                () => (outcome = 'rejected')
            )
        await waitFor(() => gate.delivered.includes('writeResult'), 'the write result', 5_000)
        gate.offline = true
        gate.current?.close()
        await waitFor(() => alice.status() === 'closed', 'the close', 5_000)
        expect(outcome).toBe('pending')

        gate.offline = false
        gate.dropped.clear()
        await result
        expect(outcome).toBe('resolved')
        // The session resumed: the subscription got a delta from its last number, with the row of the write.
        expect(seen.snapshots).toHaveLength(1)
        expect(seen.deltas.map((delta) => delta.rows.map((row) => row.id))).toEqual([['n1']])
    })

    it('a write that the caller closes after the server committed it resolves at once', async () => {
        const gate = new Gate()
        gate.dropped.add('commit')
        const alice = open('alice', gate)
        await waitFor(() => alice.status() === 'open', 'alice to be open')
        const result = alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        await waitFor(() => gate.delivered.includes('writeResult'), 'the write result', 5_000)
        alice.close()
        await expect(result).resolves.toBeUndefined()
    })

    it('a write that was sent and has no answer after the wait limit rejects with unknown_outcome', async () => {
        const gate = new Gate()
        gate.dropped.add('writeResult')
        gate.dropped.add('commit')
        // The behaviour under test is a time: the limit is a short test value.
        const alice = connect({ url: server.wsUrl, userId: 'alice', webSocketFactory: gate.factory, maxWriteWaitMs: 300 })
        connections.push(alice)
        await waitFor(() => alice.status() === 'open', 'alice to be open')
        const result = alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        const rejection = expect(result).rejects.toSatisfy(
            (error: unknown) =>
                error instanceof FerrobaseError && error.code === 'unknown_outcome' && /may or may not/.test(error.message)
        )
        gate.offline = true
        gate.current?.close()
        await rejection
    })

    it('a carried write settles when the last awaited subscription is unsubscribed before its answer', async () => {
        const gate = new Gate()
        gate.dropped.add('commit')
        const alice = open('alice', gate)
        const { handlers, seen } = collector()
        const unsubscribe = alice.subscribe('notes/notes', { where: null }, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the first snapshot')

        let outcome: 'pending' | 'resolved' | 'rejected' = 'pending'
        alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }]).then(
            () => (outcome = 'resolved'),
            () => (outcome = 'rejected')
        )
        await waitFor(() => gate.delivered.includes('writeResult'), 'the write result', 5_000)
        gate.offline = true
        gate.current?.close()
        await waitFor(() => alice.status() === 'closed', 'the close', 5_000)

        gate.offline = false
        gate.dropped.add('snapshot')
        gate.dropped.add('delta')
        await waitFor(() => alice.status() === 'open', 'ready after the reconnect', 5_000)
        expect(outcome).toBe('pending')
        unsubscribe()
        await waitFor(() => outcome !== 'pending', 'the carried write to settle', 5_000)
        expect(outcome).toBe('resolved')
    })

    it('a handler that throws does not break the connection and its error is reported', async () => {
        const reported: FerrobaseError[] = []
        const alice = connect({ url: server.wsUrl, userId: 'alice', onProtocolError: (error) => reported.push(error) })
        connections.push(alice)
        alice.subscribe('notes/notes', { where: null }, {
            ...collector().handlers,
            onSnapshot: () => {
                throw new Error('handler failed')
            },
        })
        await waitFor(() => reported.length === 1, 'the handler error to be reported', 5_000)
        expect(reported[0]?.message).toContain('handler failed')

        await alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
    })

    it('a carried write settles although the handler of the answer after the reconnect throws', async () => {
        const gate = new Gate()
        gate.dropped.add('commit')
        const reported: FerrobaseError[] = []
        const alice = connect({
            url: server.wsUrl,
            userId: 'alice',
            webSocketFactory: gate.factory,
            onProtocolError: (error) => reported.push(error),
        })
        connections.push(alice)
        let snapshots = 0
        alice.subscribe('notes/notes', { where: null }, {
            ...collector().handlers,
            onSnapshot: () => {
                snapshots += 1
            },
            // The resumed subscription gets a delta.
            onDelta: () => {
                throw new Error('handler failed')
            },
        })
        await waitFor(() => snapshots === 1, 'the first snapshot')
        let outcome: 'pending' | 'resolved' | 'rejected' = 'pending'
        alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }]).then(
            () => (outcome = 'resolved'),
            () => (outcome = 'rejected')
        )
        await waitFor(() => gate.delivered.includes('writeResult'), 'the write result', 5_000)
        gate.offline = true
        gate.current?.close()
        await waitFor(() => alice.status() === 'closed', 'the close', 5_000)
        gate.offline = false
        await waitFor(() => outcome !== 'pending', 'the carried write to settle', 5_000)
        expect(outcome).toBe('resolved')
        expect(reported).toHaveLength(1)
    })

    it('a write queued while the socket is connecting rejects with offline when no connection comes in the wait limit', async () => {
        const gate = new Gate()
        gate.offline = true
        const alice = connect({ url: server.wsUrl, userId: 'alice', webSocketFactory: gate.factory, maxWriteWaitMs: 300 })
        connections.push(alice)
        expect(alice.status()).toBe('connecting')
        const result = alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        await expect(result).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'offline')
    })

    // The default reporter is reportError when the runtime has it, else console.error.
    function spyOnDefaultReporter(): MockInstance<(error: unknown) => void> {
        const target = typeof globalThis.reportError === 'function' ? 'reportError' : 'error'
        const owner: object = target === 'reportError' ? globalThis : console
        return vi.spyOn(owner as Record<string, (error: unknown) => void>, target).mockImplementation(() => {})
    }

    it('a handler that throws and an onProtocolError that throws still leave the connection working', async () => {
        const reporter = spyOnDefaultReporter()
        try {
            const gate = new Gate()
            gate.dropped.add('commit')
            const alice = connect({
                url: server.wsUrl,
                userId: 'alice',
                webSocketFactory: gate.factory,
                onProtocolError: () => {
                    throw new Error('reporter failed')
                },
            })
            connections.push(alice)
            let snapshots = 0
            alice.subscribe('notes/notes', { where: null }, {
                ...collector().handlers,
                onSnapshot: () => {
                    snapshots += 1
                    throw new Error('handler failed')
                },
            })
            await waitFor(() => snapshots === 1, 'the first snapshot')
            let outcome: 'pending' | 'resolved' | 'rejected' = 'pending'
            alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }]).then(
                () => (outcome = 'resolved'),
                () => (outcome = 'rejected')
            )
            await waitFor(() => gate.delivered.includes('writeResult'), 'the write result', 5_000)
            gate.offline = true
            gate.current?.close()
            await waitFor(() => alice.status() === 'closed', 'the close', 5_000)
            gate.offline = false
            gate.dropped.clear()
            await waitFor(() => outcome !== 'pending', 'the carried write to settle', 5_000)
            expect(outcome).toBe('resolved')
            await alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'alice') }])
            expect(reporter).toHaveBeenCalled()
        } finally {
            reporter.mockRestore()
        }
    })

    it('without onProtocolError a throwing handler goes to the default reporter once and the connection works', async () => {
        const reporter = spyOnDefaultReporter()
        try {
            const alice = open('alice')
            const bob = open('bob')
            const { handlers, seen } = collector()
            alice.subscribe('notes/notes', { where: null }, {
                ...handlers,
                onInsert: () => {
                    throw new Error('handler failed')
                },
            })
            await waitFor(() => seen.snapshots.length === 1, 'the snapshot')
            await bob.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'bob') }])
            await waitFor(() => reporter.mock.calls.length === 1, 'the default reporter', 5_000)
            const reported = reporter.mock.calls[0]?.[0]
            expect(reported).toBeInstanceOf(FerrobaseError)
            expect((reported as FerrobaseError).code).toBe('handler_failed')
            // Her own insert reaches the throwing handler too, so the count is not asserted after it.
            await alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'alice') }])
        } finally {
            reporter.mockRestore()
        }
    })

    it('a user that the server does not know gets unknown_user, also for later writes', async () => {
        const reports: FerrobaseError[] = []
        const mallory = connect({ url: server.wsUrl, userId: 'mallory', onProtocolError: (error) => reports.push(error) })
        connections.push(mallory)
        const isUnknownUser = (error: unknown) => error instanceof FerrobaseError && error.code === 'unknown_user'
        await expect(mallory.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'mallory') }])).rejects.toSatisfy(isUnknownUser)
        await waitFor(() => mallory.status() === 'closed', 'mallory to be closed')
        await expect(mallory.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'mallory') }])).rejects.toSatisfy(isUnknownUser)
        expect(reports.map((error) => error.code)).toEqual(['unknown_user'])
    })
})

describe('the window end of an ordered subscription', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    const ORDER = [{ field: 'title', direction: 'asc', nulls: 'first' }] as const
    // The first back-off is 250 ms ±20 %: 300 ms always passes it.
    const FIRST_BACKOFF_MS = 300

    function openFake() {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', userId: 'alice', webSocketFactory: fakes.factory })
        connections.push(connection)
        const socket = (index: number) => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        socket(0).fireOpen()
        socket(0).receive(ready())
        return { connection, socket }
    }

    // Closes the socket and opens the next one after the back-off.
    function reconnect(socket: (index: number) => FakeSocket, from: number) {
        socket(from).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        socket(from + 1).fireOpen()
        socket(from + 1).receive(ready())
        return socket(from + 1)
    }

    const subs = (socket: FakeSocket) => socket.frames().filter((frame) => frame.t === 'sub')

    it('sends orderBy and limit; after the first snapshot it sends the until of that snapshot in place of the limit', () => {
        const { connection, socket } = openFake()
        const ends: unknown[] = []
        connection.subscribe('notes/notes', { where: null, orderBy: [...ORDER], limit: 5 }, { ...collector().handlers, onSnapshot: (_rows, until) => ends.push(until) })
        const first = subs(socket(0))[0]
        expect(first).toEqual({ t: 'sub', id: first?.id, collection: 'notes/notes', where: null, orderBy: ORDER, limit: 5 })
        socket(0).receive({ t: 'snapshot', sub: first?.id, rows: [], seq: 0, until: { value: 'e' } })
        const second = reconnect(socket, 0)
        const resent = subs(second)[0]
        expect(resent).toEqual({ t: 'sub', id: resent?.id, collection: 'notes/notes', where: null, orderBy: ORDER, until: { value: 'e' } })
        // A later snapshot does not move the stored end.
        second.receive({ t: 'snapshot', sub: resent?.id, rows: [], seq: 0, until: { value: 'e' } })
        const third = reconnect(socket, 1)
        expect(subs(third)[0]).toMatchObject({ until: { value: 'e' } })
        expect(ends).toEqual([{ value: 'e' }, { value: 'e' }])
    })

    it('an open window (no until) is sent again with neither limit nor until; a null end is sent as until null', () => {
        const { connection, socket } = openFake()
        connection.subscribe('notes/notes', { where: null, orderBy: [...ORDER], limit: 5 }, collector().handlers)
        connection.subscribe('notes/notes', { where: null, orderBy: [...ORDER], limit: 2 }, collector().handlers)
        const [open, nullEnd] = subs(socket(0))
        socket(0).receive({ t: 'snapshot', sub: open?.id, rows: [], seq: 0 })
        socket(0).receive({ t: 'snapshot', sub: nullEnd?.id, rows: [], seq: 0, until: { value: null } })
        const [resentOpen, resentNull] = subs(reconnect(socket, 0))
        expect(resentOpen).toEqual({ t: 'sub', id: resentOpen?.id, collection: 'notes/notes', where: null, orderBy: ORDER })
        expect(resentNull).toEqual({ t: 'sub', id: resentNull?.id, collection: 'notes/notes', where: null, orderBy: ORDER, until: { value: null } })
    })

    it('a window with no snapshot yet is sent again with its limit; a sub with no order never sends a limit', () => {
        const { connection, socket } = openFake()
        connection.subscribe('notes/notes', { where: null, orderBy: [...ORDER], limit: 5 }, collector().handlers)
        connection.subscribe('notes/notes', { where: null, limit: 5 }, collector().handlers)
        const [ordered, plain] = subs(reconnect(socket, 0))
        expect(ordered).toMatchObject({ orderBy: ORDER, limit: 5 })
        expect(plain).toEqual({ t: 'sub', id: plain?.id, collection: 'notes/notes', where: null })
    })
})

describe('reconnect by sequence number on a fake socket', () => {
    const connections: Connection[] = []
    const SESSION = 'a'.repeat(32)
    const ORDER = [{ field: 'title', direction: 'asc', nulls: 'first' }] as const

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    interface SubFrame {
        t: 'sub'
        id: string
        collection: string
        where: unknown
        orderBy?: unknown
        limit?: number
        until?: unknown
        since?: number
    }

    // `random` is the jitter source; 0.5 gives each back-off its exact list value.
    function openFake(random: () => number = () => 0.5, onProtocolError?: (error: FerrobaseError) => void) {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', userId: 'alice', webSocketFactory: fakes.factory, random, onProtocolError })
        connections.push(connection)
        const socket = (index: number) => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        return { connection, sockets: fakes.sockets, socket }
    }

    const subs = (socket: FakeSocket) => socket.frames().filter((frame) => frame.t === 'sub') as unknown as SubFrame[]

    // Closes socket `from`, waits the first back-off, opens the next socket and answers its hello.
    function reconnect(socket: (index: number) => FakeSocket, from: number, resumed = true, seq = 100) {
        socket(from).fireClose()
        vi.advanceTimersByTime(250)
        const next = socket(from + 1)
        next.fireOpen()
        next.receive(ready(seq, SESSION, resumed))
        return next
    }

    function plainSub(connection: Connection, socket: FakeSocket) {
        const { handlers, seen } = collector()
        connection.subscribe('notes/notes', { where: null }, handlers)
        const sub = subs(socket).at(-1)
        if (!sub) throw new Error('no sub')
        return { sub, seen }
    }

    const row = (id: string) => ({ id, title: id, private: false, owner: 'alice', _version: 1 })

    it('appliedSeq follows the snapshot, then a delta, then each commit: the sub after a resumed ready sends it as since', () => {
        const { connection, socket } = openFake()
        const { sub } = plainSub(connection, socket(0))
        expect(sub).not.toHaveProperty('since')
        socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [row('n1')], seq: 3 })
        const second = reconnect(socket, 0)
        const resent = subs(second)[0]
        expect(resent).toEqual({ t: 'sub', id: resent?.id, collection: 'notes/notes', where: null, since: 3 })
        second.receive({ t: 'delta', sub: resent?.id, since: 3, seq: 7, rows: [row('n2')], deletes: ['n1'] })
        const third = reconnect(socket, 1)
        const again = subs(third)[0]
        expect(again?.since).toBe(7)
        third.receive({ t: 'delta', sub: again?.id, since: 7, seq: 8, rows: [], deletes: [] })
        third.receive({ t: 'change', sub: again?.id, seq: 9, event: 'insert', row: row('n3') })
        third.receive({ t: 'commit', seq: 9 })
        // A commit that touched no row of the subscription raises it too.
        third.receive({ t: 'commit', seq: 11 })
        expect(subs(reconnect(socket, 2))[0]?.since).toBe(11)
    })

    it('a socket cut in the middle of the change frames of a commit keeps appliedSeq at the last complete commit', () => {
        const { connection, socket } = openFake()
        const { sub, seen } = plainSub(connection, socket(0))
        socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 3 })
        socket(0).receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: row('n1') })
        socket(0).receive({ t: 'commit', seq: 4 })
        // Commit 5 changes two rows; the socket dies after the first change frame.
        socket(0).receive({ t: 'change', sub: sub.id, seq: 5, event: 'insert', row: row('n2') })
        const second = reconnect(socket, 0)
        expect(seen.inserts.map((inserted) => inserted.id)).toEqual(['n1', 'n2'])
        expect(subs(second)[0]?.since).toBe(4)
        // A commit frame on the new socket before the answer of the sub does not raise it.
        second.receive({ t: 'commit', seq: 6 })
        expect(subs(reconnect(socket, 1))[0]?.since).toBe(4)
    })

    it('a handler that throws makes the next resume a snapshot: the store may not hold the rows', () => {
        const reported: FerrobaseError[] = []
        const { connection, socket } = openFake(() => 0.5, (error) => reported.push(error))
        connection.subscribe('notes/notes', { where: null }, {
            ...collector().handlers,
            onInsert: () => {
                throw new Error('handler failed')
            },
        })
        const sub = subs(socket(0))[0]
        socket(0).receive({ t: 'snapshot', sub: sub?.id, rows: [], seq: 3 })
        socket(0).receive({ t: 'change', sub: sub?.id, seq: 4, event: 'insert', row: row('n1') })
        socket(0).receive({ t: 'commit', seq: 4 })
        expect(reported.map((error) => error.code)).toEqual(['handler_failed'])
        expect(subs(reconnect(socket, 0))[0]).not.toHaveProperty('since')
    })

    it('after a ready that is not resumed no sub has since, and a later resumed ready sends none until a new answer', () => {
        const { connection, socket } = openFake()
        const { sub } = plainSub(connection, socket(0))
        socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 3 })
        const second = reconnect(socket, 0, false)
        expect(subs(second)[0]).toEqual({ t: 'sub', id: subs(second)[0]?.id, collection: 'notes/notes', where: null })
        // The socket dies before the snapshot: the old number belongs to another session.
        const third = reconnect(socket, 1, true)
        expect(subs(third)[0]).not.toHaveProperty('since')
        third.receive({ t: 'snapshot', sub: subs(third)[0]?.id, rows: [], seq: 20 })
        expect(subs(reconnect(socket, 2))[0]?.since).toBe(20)
    })

    it('a window sends its stored until with since, an open window since with its order only, a window with no snapshot yet its limit and no since', () => {
        const { connection, socket } = openFake()
        for (let index = 0; index < 3; index += 1) {
            connection.subscribe('notes/notes', { where: null, orderBy: [...ORDER], limit: 5 }, collector().handlers)
        }
        const [ended, open] = subs(socket(0))
        socket(0).receive({ t: 'snapshot', sub: ended?.id, rows: [], seq: 4, until: { value: 'e' } })
        socket(0).receive({ t: 'snapshot', sub: open?.id, rows: [], seq: 4 })
        const [resentEnded, resentOpen, resentPending] = subs(reconnect(socket, 0))
        expect(resentEnded).toEqual({ t: 'sub', id: resentEnded?.id, collection: 'notes/notes', where: null, orderBy: ORDER, until: { value: 'e' }, since: 4 })
        expect(resentOpen).toEqual({ t: 'sub', id: resentOpen?.id, collection: 'notes/notes', where: null, orderBy: ORDER, since: 4 })
        expect(resentPending).toEqual({ t: 'sub', id: resentPending?.id, collection: 'notes/notes', where: null, orderBy: ORDER, limit: 5 })
    })

    it('a delta goes to onDelta with its rows and deletes, and a delta for an unknown sub is ignored', () => {
        const { connection, socket } = openFake()
        const deltas: [Row[], string[]][] = []
        connection.subscribe('notes/notes', { where: null }, { ...collector().handlers, onDelta: (rows, deletes) => deltas.push([rows, deletes]) })
        socket(0).receive({ t: 'snapshot', sub: subs(socket(0))[0]?.id, rows: [], seq: 1 })
        const second = reconnect(socket, 0)
        second.receive({ t: 'delta', sub: 'nope', since: 1, seq: 5, rows: [row('x')], deletes: [] })
        second.receive({ t: 'delta', sub: subs(second)[0]?.id, since: 1, seq: 5, rows: [row('n2')], deletes: ['n1'] })
        expect(deltas).toEqual([[[row('n2')], ['n1']]])
    })

    it('the back-off is 250, 500, 1000, 2000, 5000, then 10 000 ms, each within ±20 %, and the last repeats', () => {
        expect(RECONNECT_DELAYS_MS).toEqual([250, 500, 1000, 2000, 5000, 10_000])
        for (const [random, factor] of [[0, 0.8], [0.5, 1], [0.999_999, 1.2]] as const) {
            const { sockets, socket } = openFake(() => random)
            socket(0).fireClose()
            for (const [attempt, base] of [...RECONNECT_DELAYS_MS, 10_000, 10_000].entries()) {
                const delay = Math.floor(base * factor)
                const before = sockets.length
                vi.advanceTimersByTime(delay - 1)
                expect(sockets.length, `attempt ${attempt} with random ${random}: no socket before ${delay} ms`).toBe(before)
                vi.advanceTimersByTime(1)
                expect(sockets.length, `attempt ${attempt} with random ${random}: a socket at ${delay} ms`).toBe(before + 1)
                // Each new socket fails before it opens: the back-off grows.
                socket(before).fireError()
            }
        }
    })

    it('a ready resets the back-off to its first step', () => {
        const { sockets, socket } = openFake(() => 0)
        socket(0).fireClose()
        vi.advanceTimersByTime(200)
        socket(1).fireError()
        vi.advanceTimersByTime(400)
        socket(2).fireOpen()
        socket(2).receive(ready(0, SESSION))
        socket(2).fireClose()
        vi.advanceTimersByTime(199)
        expect(sockets).toHaveLength(3)
        vi.advanceTimersByTime(1)
        expect(sockets).toHaveLength(4)
    })

    it('a write committed while the socket was down is settled by the delta that holds its row', async () => {
        const { connection, socket } = openFake()
        const { sub } = plainSub(connection, socket(0))
        socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 3 })
        let outcome = 'pending'
        const pending = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }]).then(() => (outcome = 'resolved'))
        // The server commits the write as 4, and the socket dies before its answer.
        const second = reconnect(socket, 0, true, 4)
        const resub = subs(second)[0]
        expect(resub?.since).toBe(3)
        const write = second.frames().find((frame) => frame.t === 'write')
        // The stored answer: the original number, which the new ready covers.
        second.receive({ t: 'writeResult', id: write?.id, ok: true, seq: 4 })
        await Promise.resolve()
        expect(outcome).toBe('pending')
        second.receive({ t: 'delta', sub: resub?.id, since: 3, seq: 4, rows: [row('n1')], deletes: [] })
        await pending
        expect(outcome).toBe('resolved')
    })
})
