import { afterEach, beforeEach, describe, expect, it, type MockInstance, vi } from 'vitest'
import { type AggregateGroup, type Connection, connect, type ExpandedNode, type Expr, FerrobaseError, RATE_RETRY_MS, READ_ONLY_RETRY_MS, RECONNECT_DELAYS_MS, type Row } from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready } from './fake-socket.ts'
import { connectAs, note, testId, waitFor } from './helpers.ts'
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

    // A connection of the user named `name`: its user id is `testId(name)`.
    function open(name: string, gate?: Gate): Connection {
        const connection = connectAs(server, testId(name), { webSocketFactory: gate?.factory })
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
        expect(seen.inserts[0]).toMatchObject({ id: testId('n1'), owner: testId('bob'), title: 'Note n1' })
    })

    it('write resolves only after the change is in the stream', async () => {
        const alice = open('alice')
        const { handlers, seen } = collector()
        alice.subscribe('notes/notes', { where: null }, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the snapshot')

        await alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }])
        expect(seen.inserts.map((row) => row.id)).toEqual([testId('n1')])
    })

    it('a rejected write rejects with the server code', async () => {
        const alice = open('alice')
        const result = alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice', { title: '   ' }) }])
        await expect(result).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'rejected' && error.message === 'A note needs a title' && error.field === 'title'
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

        await waitFor(() => seen.inserts.some((row) => row.id === testId('n2')), 'the insert after the restart')
        expect(alice.status()).toBe('open')
    })

    it('a write while the connection waits to retry is never sent and rejects with offline at the limit', async () => {
        const alice = connectAs(server, testId('alice'), { maxWriteWaitMs: 300 })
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
        expect(seen.deltas.map((delta) => delta.rows.map((row) => row.id))).toEqual([[testId('n1')]])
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
        const alice = connectAs(server, testId('alice'), { webSocketFactory: gate.factory, maxWriteWaitMs: 300 })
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
        const alice = connectAs(server, testId('alice'), { onProtocolError: (error) => reported.push(error) })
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
            auth: (reason) => server.tokenFor(testId('alice'), reason === 'refused'),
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
        const alice = connectAs(server, testId('alice'), { webSocketFactory: gate.factory, maxWriteWaitMs: 300 })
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
                auth: (reason) => server.tokenFor(testId('alice'), reason === 'refused'),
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

    it('a token that the server refuses gets signed_out after one more try, also for later writes', async () => {
        const reports: FerrobaseError[] = []
        const mallory = connect({ url: server.wsUrl, auth: () => 'not a token', onProtocolError: (error) => reports.push(error) })
        connections.push(mallory)
        const isSignedOut = (error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out' && /invalid_token/.test(error.message)
        await expect(mallory.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'mallory') }])).rejects.toSatisfy(isSignedOut)
        await waitFor(() => mallory.status() === 'closed', 'mallory to be closed')
        await expect(mallory.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'mallory') }])).rejects.toSatisfy(isSignedOut)
        expect(reports.map((error) => error.code)).toEqual(['signed_out'])
        // Positive control: a token of the server connects.
        const alice = connectAs(server, testId('alice'))
        connections.push(alice)
        await alice.write([{ op: 'insert', collection: 'notes/notes', row: note('n3', 'alice') }])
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
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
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
        expand?: string[]
    }

    // `random` is the jitter source; 0.5 gives each back-off its exact list value.
    function openFake(random: () => number = () => 0.5, onProtocolError?: (error: FerrobaseError) => void) {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, random, onProtocolError })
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

    // A row named `name`: its id is `testId(name)`.
    const row = (name: string) => ({ id: testId(name), title: name, private: false, owner: testId('alice'), _version: 1 })

    // Ferrobase part 5d: the dev runtime reloads the page when an update opens a second connection.
    it('the dev signal is called once for each socket', () => {
        const dev = globalThis as { __ferrobase_dev_connection__?: () => void }
        let calls = 0
        dev.__ferrobase_dev_connection__ = () => {
            calls += 1
        }
        try {
            const { socket } = openFake()
            expect(calls).toBe(1)
            reconnect(socket, 0)
            expect(calls).toBe(2)
        } finally {
            delete dev.__ferrobase_dev_connection__
        }
    })

    it('no dev signal is no error', () => {
        expect(typeof (globalThis as { __ferrobase_dev_connection__?: () => void }).__ferrobase_dev_connection__).toBe('undefined')
        const { socket } = openFake()
        const second = reconnect(socket, 0)
        expect(second.frames().filter((frame) => frame.t === 'hello')).toHaveLength(1)
    })

    it('appliedSeq follows the snapshot, then a delta, then each commit: the sub after a resumed ready sends it as since', () => {
        const { connection, socket } = openFake()
        const { sub } = plainSub(connection, socket(0))
        expect(sub).not.toHaveProperty('since')
        socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [row('n1')], seq: 3 })
        const second = reconnect(socket, 0)
        const resent = subs(second)[0]
        expect(resent).toEqual({ t: 'sub', id: resent?.id, collection: 'notes/notes', where: null, since: 3 })
        second.receive({ t: 'delta', sub: resent?.id, since: 3, seq: 7, rows: [row('n2')], deletes: [testId('n1')] })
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
        expect(seen.inserts.map((inserted) => inserted.id)).toEqual([testId('n1'), testId('n2')])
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
        second.receive({ t: 'delta', sub: subs(second)[0]?.id, since: 1, seq: 5, rows: [row('n2')], deletes: [testId('n1')] })
        expect(deltas).toEqual([[[row('n2')], [testId('n1')]]])
    })

    // A subscription with expand that records what reaches its handlers.
    function expandSub(connection: Connection, socket: FakeSocket, expand: string[]) {
        const seen: { frame: string; rows: Row[]; expanded: ExpandedNode[] | undefined }[] = []
        const query = expand.length > 0 ? { where: null, expand } : { where: null }
        connection.subscribe('notes/notes', query, {
            ...collector().handlers,
            onSnapshot: (rows, _until, expanded) => seen.push({ frame: 'snapshot', rows, expanded }),
            onDelta: (rows, _deletes, expanded) => seen.push({ frame: 'delta', rows, expanded }),
            onInsert: (inserted, expanded) => seen.push({ frame: 'insert', rows: [inserted], expanded }),
            onUpdate: (updated, expanded) => seen.push({ frame: 'update', rows: [updated], expanded }),
        })
        const sub = subs(socket).at(-1)
        if (!sub) throw new Error('no sub')
        return { sub, seen }
    }

    it('a sub with expand sends its paths, and since after a resumed ready as a plain sub does (protocol 4)', () => {
        const { connection, socket } = openFake()
        const plain = plainSub(connection, socket(0))
        const { sub } = expandSub(connection, socket(0), ['author', 'comments_via_note.author'])
        expect(sub).toEqual({ t: 'sub', id: sub.id, collection: 'notes/notes', where: null, expand: ['author', 'comments_via_note.author'] })
        socket(0).receive({ t: 'snapshot', sub: plain.sub.id, rows: [], seq: 3 })
        socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 3, expanded: [] })
        socket(0).receive({ t: 'commit', seq: 4 })
        const resent = subs(reconnect(socket, 0))
        const resentExpand = resent.find((frame) => frame.expand !== undefined)
        expect(resent.find((frame) => frame.expand === undefined)?.since).toBe(4)
        expect(resentExpand).toEqual({ t: 'sub', id: resentExpand?.id, collection: 'notes/notes', where: null, expand: ['author', 'comments_via_note.author'], since: 4 })
        expect(subs(reconnect(socket, 1, false)).every((frame) => frame.since === undefined)).toBe(true)
    })

    it('an ordered sub with expand sends its stored until and since after a reconnect', () => {
        const { connection, socket } = openFake()
        connection.subscribe('notes/notes', { where: null, orderBy: [...ORDER], limit: 5, expand: ['author'] }, collector().handlers)
        const first = subs(socket(0))[0]
        expect(first).toEqual({ t: 'sub', id: first?.id, collection: 'notes/notes', where: null, orderBy: ORDER, limit: 5, expand: ['author'] })
        socket(0).receive({ t: 'snapshot', sub: first?.id, rows: [], seq: 4, until: { value: 'e' }, expanded: [] })
        const resent = subs(reconnect(socket, 0))[0]
        expect(resent).toEqual({ t: 'sub', id: resent?.id, collection: 'notes/notes', where: null, orderBy: ORDER, until: { value: 'e' }, expand: ['author'], since: 4 })
    })

    it('gives the expanded of a snapshot, a delta, an insert and an update to the handlers (2b spec section 8)', () => {
        const { connection, socket } = openFake()
        const { sub, seen } = expandSub(connection, socket(0), ['author'])
        const expanded = [{ path: 'author', collection: 'notes/authors', rows: [{ id: testId('bob'), name: 'Bob', _version: 1 }] }]
        socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [row('n1')], seq: 3, expanded })
        socket(0).receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: row('n2'), expanded })
        socket(0).receive({ t: 'change', sub: sub.id, seq: 4, event: 'update', row: row('n1'), expanded: [] })
        socket(0).receive({ t: 'change', sub: sub.id, seq: 4, event: 'update', row: row('n2') })
        socket(0).receive({ t: 'commit', seq: 4 })
        const second = reconnect(socket, 0)
        const resent = subs(second)[0]
        second.receive({ t: 'delta', sub: resent?.id, since: 4, seq: 6, rows: [row('n3')], deletes: [], expanded })
        expect(seen).toEqual([
            { frame: 'snapshot', rows: [row('n1')], expanded },
            { frame: 'insert', rows: [row('n2')], expanded },
            { frame: 'update', rows: [row('n1')], expanded: [] },
            { frame: 'update', rows: [row('n2')], expanded: undefined },
            { frame: 'delta', rows: [row('n3')], expanded },
        ])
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

    // A subscription whose errors are collected, not reported.
    function busySub(connection: Connection, socket: FakeSocket) {
        const { handlers, seen } = collector()
        const errors: FerrobaseError[] = []
        connection.subscribe('notes/notes', { where: null }, { ...handlers, onError: (error) => errors.push(error) })
        return { seen, errors, sent: () => subs(socket) }
    }

    it('a sub that the server stopped goes out again and its load ends well', () => {
        const { connection, socket } = openFake()
        const { seen, errors, sent } = busySub(connection, socket(0))
        const first = sent()[0]
        socket(0).receive({ t: 'error', code: 'server_busy', message: 'the server stopped this read; send it again', id: first?.id })
        expect(errors).toEqual([])
        vi.advanceTimersByTime(RATE_RETRY_MS - 1)
        expect(sent()).toHaveLength(1)
        vi.advanceTimersByTime(1)
        const again = sent()[1]
        expect(sent()).toHaveLength(2)
        expect(again?.id).not.toBe(first?.id)
        socket(0).receive({ t: 'snapshot', sub: again?.id, seq: 0, rows: [row('n1')] })
        expect(seen.snapshots).toEqual([[row('n1')]])
        expect(errors).toEqual([])
    })

    it('after six server_busy answers in a row the app gets the error', () => {
        const { connection, socket } = openFake()
        const { seen, errors, sent } = busySub(connection, socket(0))
        for (let retry = 0; retry < 5; retry += 1) {
            socket(0).receive({ t: 'error', code: 'server_busy', message: 'stopped', id: sent()[retry]?.id })
            const wait = RATE_RETRY_MS * 2 ** retry
            vi.advanceTimersByTime(wait - 1)
            expect(sent()).toHaveLength(retry + 1)
            vi.advanceTimersByTime(1)
            expect(sent()).toHaveLength(retry + 2)
            expect(errors).toEqual([])
        }
        socket(0).receive({ t: 'error', code: 'server_busy', message: 'stopped', id: sent()[5]?.id })
        expect(errors.map((error) => error.code)).toEqual(['server_busy'])
        vi.advanceTimersByTime(RATE_RETRY_MS * 2 ** 6)
        expect(sent()).toHaveLength(6)
        expect(seen.snapshots).toEqual([])
    })

    // Ferrobase plan 9-1, R6 of Task 2 (ruling I2): the server is read-only (a shard closes or moves the app). The write is
    // no error for the app: it goes again with the same key after READ_ONLY_RETRY_MS, or at the next ready when that
    // comes first.
    const writeFrames = (fake: FakeSocket) => fake.frames().filter((frame) => frame.t === 'write') as unknown as { id: string; key: string }[]

    // A write of the note n1 and its outcome (`pending` until it settles).
    function trackedWrite(connection: Connection) {
        const state = { outcome: 'pending' }
        const pending = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice') }]).then(
            () => {
                state.outcome = 'resolved'
            },
            (error: FerrobaseError) => {
                state.outcome = `rejected ${error.code}`
            }
        )
        return { state, pending }
    }

    const READ_ONLY_ERROR = { code: 'read_only', message: 'the app is read-only now; send the write again later' }

    it('a write that got read_only goes again with its key after READ_ONLY_RETRY_MS', async () => {
        const { connection, socket } = openFake()
        const { state, pending } = trackedWrite(connection)
        const first = writeFrames(socket(0))
        expect(first).toHaveLength(1)
        socket(0).receive({ t: 'writeResult', id: first[0]?.id, ok: false, error: READ_ONLY_ERROR })
        await Promise.resolve()
        vi.advanceTimersByTime(READ_ONLY_RETRY_MS - 1)
        expect(writeFrames(socket(0))).toHaveLength(1)
        expect(state.outcome).toBe('pending')
        vi.advanceTimersByTime(1)
        const again = writeFrames(socket(0))
        expect(again).toHaveLength(2)
        expect(again[1]?.key).toBe(first[0]?.key)
        // The mode lasts: each refusal waits again, with no count and no error for the app.
        socket(0).receive({ t: 'writeResult', id: again[1]?.id, ok: false, error: READ_ONLY_ERROR })
        await Promise.resolve()
        vi.advanceTimersByTime(READ_ONLY_RETRY_MS)
        const third = writeFrames(socket(0))
        expect(third).toHaveLength(3)
        expect(state.outcome).toBe('pending')
        socket(0).receive({ t: 'writeResult', id: third[2]?.id, ok: true, seq: 1 })
        socket(0).receive({ t: 'commit', seq: 1 })
        await pending
        expect(state.outcome).toBe('resolved')
    })

    it('a write that got read_only goes again at the next ready when it comes before READ_ONLY_RETRY_MS, and only once', async () => {
        const { connection, socket } = openFake()
        const { state, pending } = trackedWrite(connection)
        const first = writeFrames(socket(0))
        socket(0).receive({ t: 'writeResult', id: first[0]?.id, ok: false, error: READ_ONLY_ERROR })
        await Promise.resolve()
        // The reconnect takes 250 ms, less than the wait.
        const second = reconnect(socket, 0, true, 0)
        const again = writeFrames(second)
        expect(again).toHaveLength(1)
        expect(again[0]?.key).toBe(first[0]?.key)
        vi.advanceTimersByTime(READ_ONLY_RETRY_MS)
        expect(writeFrames(second)).toHaveLength(1)
        expect(writeFrames(socket(0))).toHaveLength(1)
        second.receive({ t: 'writeResult', id: again[0]?.id, ok: true, seq: 1 })
        second.receive({ t: 'commit', seq: 1 })
        await pending
        expect(state.outcome).toBe('resolved')
    })

    it('an error frame read_only of a write is held back as a writeResult read_only, and goes again after READ_ONLY_RETRY_MS', async () => {
        const { connection, socket } = openFake()
        const { state, pending } = trackedWrite(connection)
        const first = writeFrames(socket(0))
        socket(0).receive({ t: 'error', id: first[0]?.id, ...READ_ONLY_ERROR })
        await Promise.resolve()
        expect(state.outcome).toBe('pending')
        vi.advanceTimersByTime(READ_ONLY_RETRY_MS - 1)
        expect(writeFrames(socket(0))).toHaveLength(1)
        vi.advanceTimersByTime(1)
        const again = writeFrames(socket(0))
        expect(again).toHaveLength(2)
        expect(again[1]?.key).toBe(first[0]?.key)
        socket(0).receive({ t: 'writeResult', id: again[1]?.id, ok: true, seq: 1 })
        socket(0).receive({ t: 'commit', seq: 1 })
        await pending
        expect(state.outcome).toBe('resolved')
    })
})

describe('aggregate on a real connection', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeEach(async () => {
        // An interval of 0: a live aggregate runs at once, so a test waits for a frame and never for a time.
        server = await startServer({ aggregateIntervalMs: 0 })
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    it('an aggregate gets its snapshot and then the changes of another connection, and unsub frees it', async () => {
        const alice = connectAs(server, testId('alice'))
        const bob = connectAs(server, testId('bob'))
        connections.push(alice, bob)
        const snapshots: AggregateGroup[][] = []
        const changes: { upserts: AggregateGroup[]; deletes: unknown[][] }[] = []
        const end = alice.aggregate(
            'notes/notes',
            { where: null, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }] },
            { onSnapshot: (groups) => snapshots.push(groups), onChange: (upserts, deletes) => changes.push({ upserts, deletes }) }
        )
        await waitFor(() => snapshots.length === 1, 'the snapshot')
        expect(snapshots[0]).toEqual([])
        await bob.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'bob') }])
        await waitFor(() => changes.length === 1, 'the change')
        expect(changes[0]).toEqual({ upserts: [{ key: [testId('bob')], values: { notes: 1 } }], deletes: [] })
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n1') }])
        await waitFor(() => changes.length === 2, 'the delete of the group')
        expect(changes[1]).toEqual({ upserts: [], deletes: [[testId('bob')]] })
        end()
        await bob.write([{ op: 'insert', collection: 'notes/notes', row: note('n2', 'bob') }])
        // The connection still answers, and the ended aggregate gets nothing more.
        const probe: Row[][] = []
        alice.subscribe('notes/notes', { where: null }, { onSnapshot: (rows) => probe.push(rows), onDelta() {}, onInsert() {}, onUpdate() {}, onDelete() {} })
        await waitFor(() => probe.length === 1, 'a later snapshot')
        expect(changes).toHaveLength(2)
    })

    it('a refused aggregate ends with the server\'s code and is not sent again', async () => {
        const alice = connectAs(server, testId('alice'))
        connections.push(alice)
        const errors: FerrobaseError[] = []
        alice.aggregate(
            'notes/notes',
            { where: null, groupBy: [], measures: [{ fn: 'sum', field: 'title', as: 'bad' }] },
            { onSnapshot() {}, onChange() {}, onError: (error) => errors.push(error) }
        )
        await waitFor(() => errors.length === 1, 'the refusal')
        expect(errors[0]).toBeInstanceOf(FerrobaseError)
        expect(errors[0]?.code).toBe('invalid_aggregate')
    })
})

describe('aggregate on a fake socket', () => {
    const connections: Connection[] = []
    let reports: FerrobaseError[] = []
    const SESSION = 'c'.repeat(32)

    beforeEach(() => {
        vi.useFakeTimers()
        reports = []
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    function openFake() {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            now: () => Date.now(),
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const socket = (index: number) => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        return { connection, socket, sockets: fakes.sockets }
    }

    interface AggFrame {
        t: string
        id: string
        collection: string
        where: unknown
        groupBy?: string[]
        measures: unknown[]
        since?: number
    }
    const aggs = (socket: FakeSocket) => socket.frames().filter((frame) => frame.t === 'agg') as unknown as AggFrame[]

    const QUERY = { where: null, groupBy: ['owner'], measures: [{ fn: 'count' as const, as: 'notes' }] }

    function record() {
        const seen = { snapshots: [] as AggregateGroup[][], changes: [] as { upserts: AggregateGroup[]; deletes: unknown[][] }[], errors: [] as FerrobaseError[] }
        return {
            seen,
            handlers: {
                onSnapshot: (groups: AggregateGroup[]) => seen.snapshots.push(groups),
                onChange: (upserts: AggregateGroup[], deletes: unknown[][]) => seen.changes.push({ upserts, deletes }),
                onError: (error: FerrobaseError) => seen.errors.push(error),
            },
        }
    }

    // The group of the owner named `owner`: its key is `testId(owner)`.
    const group = (owner: string, notes: number): AggregateGroup => ({ key: [testId(owner)], values: { notes } })

    it('sends one agg when the socket is ready, and one frame has the exact fields (no groupBy when it is empty)', () => {
        const { connection, socket } = openFake()
        const { handlers } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        connection.aggregate('notes/notes', { where: { eq: [{ field: 'private' }, { value: false }] }, groupBy: [], measures: [{ fn: 'max', field: 'title', as: 'last' }] }, handlers)
        socket(0).fireOpen()
        expect(aggs(socket(0))).toEqual([])
        socket(0).receive(ready(0, SESSION))
        const [first, second] = aggs(socket(0))
        expect(first).toEqual({ t: 'agg', id: first?.id, collection: 'notes/notes', where: null, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }] })
        expect(second).toEqual({
            t: 'agg',
            id: second?.id,
            collection: 'notes/notes',
            where: { private: { _eq: false } },
            measures: [{ fn: 'max', field: 'title', as: 'last' }],
        })
        expect(second).not.toHaveProperty('groupBy')
        expect(first?.id).not.toBe(second?.id)
    })

    it('an aggregate made while the socket is ready is sent at once, and it takes a token of the paced queue', () => {
        const { connection, socket } = openFake()
        // A burst of 1 (80% of 2, at least 1): hello has taken the only token, and 5 a second give 4 a second.
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION, false, { ...LIMITS, rateBurst: 2, ratePerSecond: 5 }))
        const { handlers } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        expect(aggs(socket(0))).toEqual([])
        // 1 token at 4 a second is 250 ms on the fake clock.
        vi.advanceTimersByTime(249)
        expect(aggs(socket(0))).toEqual([])
        vi.advanceTimersByTime(1)
        expect(aggs(socket(0))).toHaveLength(1)
    })

    it('an agg that still waits in the paced send queue when the socket closes is sent exactly once after the next ready', () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        // hello took the only token: the agg waits 250 ms in the queue.
        socket(0).receive(ready(0, SESSION, false, { ...LIMITS, rateBurst: 2, ratePerSecond: 5 }))
        const { handlers, seen } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        vi.advanceTimersByTime(100)
        expect(aggs(socket(0))).toEqual([])
        socket(0).fireClose()
        // The time at which the queued frame was due passes while the socket is down: nothing goes out.
        vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
        expect(aggs(socket(0))).toEqual([])
        socket(1).fireOpen()
        socket(1).receive(ready(3, SESSION, true))
        // Past the paced time of the old socket and of the new one (within the keepalive time, so the socket stays).
        vi.advanceTimersByTime(1000)
        expect(aggs(socket(0))).toEqual([])
        const sent = aggs(socket(1))
        expect(sent).toHaveLength(1)
        expect(sent[0]).toMatchObject({ collection: 'notes/notes', groupBy: ['owner'] })
        socket(1).receive({ t: 'aggSnapshot', agg: sent[0]?.id, seq: 3, groups: [group('alice', 1)] })
        expect(seen.snapshots).toEqual([[group('alice', 1)]])
        expect(reports).toEqual([])
    })

    it('close() ends a subscription, an aggregate and a key subscription that wait for their answer with closed (the app ended them), not offline', async () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const { handlers, seen } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        const subErrors: FerrobaseError[] = []
        connection.subscribe('notes/notes', { where: null }, { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {}, onError: (error) => subErrors.push(error) })
        const keyErrors: FerrobaseError[] = []
        const keyed = connection.subscribeKeys('notes/notes', { field: 'id' }, { onRows: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {}, onSent: () => {}, onKeysError: () => {}, onReset: () => [], onError: (error) => keyErrors.push(error) })
        keyed.change({ add: [testId('n1')], remove: [] })
        await Promise.resolve()
        connection.close()
        await Promise.resolve()
        const closed = ['closed', 'The connection was closed before the server answered']
        expect([seen.errors, subErrors, keyErrors].map((errors) => errors.map((error) => [error.code, error.message]))).toEqual([[closed], [closed], [closed]])
    })

    it('aggregate and subscribe after close() fail with offline, as a write does, and send nothing; the handler runs after the call returns', async () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        connection.close()
        socket(0).fireClose()
        const { handlers, seen } = record()
        // A handler never runs inside the call that starts it: the caller can be in a store write (a load that TanStack DB
        // starts while the collection writes), and a handler that writes inside it would nest.
        connection.aggregate('notes/notes', QUERY, handlers)
        expect(seen.errors).toEqual([])
        const subErrors: FerrobaseError[] = []
        const handlersOfSub = { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {}, onError: (error: FerrobaseError) => subErrors.push(error) }
        connection.subscribe('notes/notes', { where: null }, handlersOfSub)
        const keyErrors: FerrobaseError[] = []
        connection.subscribeKeys('notes/notes', { field: 'id' }, { onRows: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {}, onSent: () => {}, onKeysError: () => {}, onReset: () => [], onError: (error) => keyErrors.push(error) })
        expect(subErrors).toEqual([])
        expect(keyErrors).toEqual([])
        // A subscription that the caller ends first gets no error.
        const endedErrors: FerrobaseError[] = []
        connection.subscribe('notes/notes', { where: null }, { ...handlersOfSub, onError: (error) => endedErrors.push(error) })()
        await Promise.resolve()
        expect(seen.errors.map((error) => [error.code, error.message])).toEqual([['offline', 'The connection is closed']])
        expect(subErrors.map((error) => error.code)).toEqual(['offline'])
        expect(keyErrors.map((error) => error.code)).toEqual(['offline'])
        expect(endedErrors).toEqual([])
        await expect(connection.write([{ op: 'delete', collection: 'notes/notes', id: testId('n1') }])).rejects.toMatchObject({ code: 'offline', message: 'The connection is closed' })
        vi.advanceTimersByTime(60_000)
        expect(socket(0).frames().filter((frame) => frame.t === 'agg' || frame.t === 'sub')).toEqual([])
    })

    it('routes aggSnapshot, aggChange and an error to the handlers of the aggregate with that id only', () => {
        const { connection, socket } = openFake()
        const one = record()
        const two = record()
        connection.aggregate('notes/notes', QUERY, one.handlers)
        connection.aggregate('notes/notes', QUERY, two.handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const [a, b] = aggs(socket(0))
        socket(0).receive({ t: 'aggSnapshot', agg: a?.id, seq: 1, groups: [group('alice', 1)] })
        socket(0).receive({ t: 'aggSnapshot', agg: b?.id, seq: 1, groups: [] })
        socket(0).receive({ t: 'aggChange', agg: a?.id, seq: 2, upserts: [group('bob', 2)], deletes: [[testId('alice')]] })
        expect(one.seen.snapshots).toEqual([[group('alice', 1)]])
        expect(one.seen.changes).toEqual([{ upserts: [group('bob', 2)], deletes: [[testId('alice')]] }])
        expect(two.seen.snapshots).toEqual([[]])
        expect(two.seen.changes).toEqual([])
        socket(0).receive({ t: 'error', code: 'too_many_groups', message: 'more than 1000 groups', id: b?.id })
        expect(two.seen.errors.map((error) => error.code)).toEqual(['too_many_groups'])
        expect(one.seen.errors).toEqual([])
    })

    it('drops a frame for an id that it no longer holds: after an unsubscribe, and from an old socket', () => {
        const { connection, socket, sockets } = openFake()
        const { handlers, seen } = record()
        const end = connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const old = aggs(socket(0))[0]
        socket(0).receive({ t: 'aggSnapshot', agg: old?.id, seq: 1, groups: [group('alice', 1)] })
        end()
        socket(0).receive({ t: 'aggChange', agg: old?.id, seq: 2, upserts: [group('bob', 1)], deletes: [] })
        socket(0).receive({ t: 'aggSnapshot', agg: old?.id, seq: 3, groups: [] })
        socket(0).receive({ t: 'error', code: 'invalid_aggregate', message: 'x', id: old?.id })
        expect(seen.snapshots).toHaveLength(1)
        expect(seen.changes).toEqual([])
        expect(seen.errors).toEqual([])
        expect(reports).toEqual([])

        // A second aggregate; its socket closes and the next one carries a new id: a late frame of the old id is dropped.
        const second = record()
        connection.aggregate('notes/notes', QUERY, second.handlers)
        const first = aggs(socket(0))[1]
        socket(0).fireClose()
        vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(1).fireOpen()
        socket(1).receive(ready(0, SESSION, true))
        const renewed = aggs(socket(1))[0]
        expect(renewed?.id).not.toBe(first?.id)
        socket(1).receive({ t: 'aggSnapshot', agg: first?.id, seq: 4, groups: [group('zed', 9)] })
        socket(1).receive({ t: 'aggChange', agg: first?.id, seq: 5, upserts: [group('zed', 9)], deletes: [] })
        expect(second.seen.snapshots).toEqual([])
        expect(second.seen.changes).toEqual([])
        expect(sockets).toHaveLength(2)
        expect(reports).toEqual([])
    })

    it('an aggChange before the aggSnapshot of the same id is dropped and reported (the server never sends it)', () => {
        const { connection, socket } = openFake()
        const { handlers, seen } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const frame = aggs(socket(0))[0]
        socket(0).receive({ t: 'aggChange', agg: frame?.id, seq: 2, upserts: [group('bob', 1)], deletes: [] })
        expect(seen.changes).toEqual([])
        expect(reports.map((error) => error.code)).toEqual(['invalid_message'])
        // The aggregate lives on: its snapshot is applied, and a change after it too.
        socket(0).receive({ t: 'aggSnapshot', agg: frame?.id, seq: 3, groups: [group('bob', 2)] })
        socket(0).receive({ t: 'aggChange', agg: frame?.id, seq: 4, upserts: [group('bob', 3)], deletes: [] })
        expect(seen.snapshots).toHaveLength(1)
        expect(seen.changes).toHaveLength(1)
    })

    it('after each ready, resumed or not, the aggregate is sent again with a new id and no since', () => {
        const { connection, socket } = openFake()
        const { handlers } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(5, SESSION, false))
        socket(0).receive({ t: 'aggSnapshot', agg: aggs(socket(0))[0]?.id, seq: 5, groups: [] })
        socket(0).fireClose()
        vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(1).fireOpen()
        socket(1).receive(ready(9, SESSION, true))
        socket(1).receive({ t: 'aggSnapshot', agg: aggs(socket(1))[0]?.id, seq: 9, groups: [] })
        socket(1).fireClose()
        vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(2).fireOpen()
        socket(2).receive(ready(1, 'd'.repeat(32), false))
        const ids = [0, 1, 2].map((index) => aggs(socket(index)).map((frame) => frame.id))
        expect(ids.map((list) => list.length)).toEqual([1, 1, 1])
        expect(new Set(ids.flat()).size).toBe(3)
        for (const index of [0, 1, 2]) {
            expect(aggs(socket(index))[0]).not.toHaveProperty('since')
            expect(aggs(socket(index))[0]).toMatchObject({ collection: 'notes/notes', where: null, groupBy: ['owner'] })
        }
        expect(reports).toEqual([])
    })

    it('a rate_limited error for the agg sends it again after RATE_RETRY_MS, as a sub, and is no error for the app', () => {
        const { connection, socket } = openFake()
        const { handlers, seen } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const first = aggs(socket(0))[0]
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'slow down', id: first?.id })
        vi.advanceTimersByTime(RATE_RETRY_MS - 1)
        expect(aggs(socket(0))).toHaveLength(1)
        vi.advanceTimersByTime(1)
        const sent = aggs(socket(0))
        expect(sent).toHaveLength(2)
        expect(sent[1]?.id).not.toBe(first?.id)
        socket(0).receive({ t: 'aggSnapshot', agg: sent[1]?.id, seq: 1, groups: [group('alice', 1)] })
        expect(seen.snapshots).toEqual([[group('alice', 1)]])
        expect(seen.errors).toEqual([])
        expect(reports).toEqual([])
    })

    it('an error that ends the aggregate goes to onError, and the aggregate is not sent again after a reconnect', () => {
        const { connection, socket } = openFake()
        const { handlers, seen } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const frame = aggs(socket(0))[0]
        socket(0).receive({ t: 'error', code: 'too_many_aggregates', message: 'full', id: frame?.id })
        expect(seen.errors.map((error) => error.code)).toEqual(['too_many_aggregates'])
        // A refusal of the first agg has onError: it is not also a protocol error.
        expect(reports).toEqual([])
        vi.advanceTimersByTime(60_000)
        expect(aggs(socket(0))).toHaveLength(1)
        socket(0).fireClose()
        vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(1).fireOpen()
        socket(1).receive(ready(0, SESSION, true))
        expect(aggs(socket(1))).toEqual([])
    })

    it('an error after the first snapshot goes to onError and is also a protocol error, as for a sub', () => {
        const { connection, socket } = openFake()
        const { handlers, seen } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const frame = aggs(socket(0))[0]
        socket(0).receive({ t: 'aggSnapshot', agg: frame?.id, seq: 1, groups: [] })
        socket(0).receive({ t: 'error', code: 'aggregate_overflow', message: 'sum of "n" is too large', id: frame?.id })
        expect(seen.errors.map((error) => error.code)).toEqual(['aggregate_overflow'])
        expect(reports.map((error) => error.code)).toEqual(['aggregate_overflow'])
    })

    it('unsubscribe sends unsub with the wire id once, and sends nothing for an agg that still waits for a token', () => {
        const { connection, socket } = openFake()
        const { handlers } = record()
        const end = connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const frame = aggs(socket(0))[0]
        end()
        end()
        expect(socket(0).frames().filter((item) => item.t === 'unsub')).toEqual([{ t: 'unsub', id: frame?.id }])

        // A waiting agg: its socket has no token left.
        const waiting = openFake()
        waiting.socket(0).fireOpen()
        waiting.socket(0).receive(ready(0, SESSION, false, { ...LIMITS, rateBurst: 2, ratePerSecond: 5 }))
        const stop = waiting.connection.aggregate('notes/notes', QUERY, handlers)
        stop()
        vi.advanceTimersByTime(10_000)
        expect(waiting.socket(0).frames().map((item) => item.t)).toEqual(['hello'])
    })

    it('an aggregate that is too large for the server fails with frame_too_large after the call returns, and is not sent', async () => {
        const { connection, socket } = openFake()
        const { handlers, seen } = record()
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION, false, { ...LIMITS, maxFrameBytes: 100 }))
        connection.aggregate('notes/notes', { where: null, groupBy: [], measures: [{ fn: 'count', as: 'x'.repeat(200) }] }, handlers)
        // Not inside the call: the caller can be in a store write.
        expect(seen.errors).toEqual([])
        await Promise.resolve()
        expect(seen.errors.map((error) => error.code)).toEqual(['frame_too_large'])
        expect(aggs(socket(0))).toEqual([])
    })

    it('a subscription that is too large for the server fails with frame_too_large after the call returns, once, and is not sent', async () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION, false, { ...LIMITS, maxFrameBytes: 300 }))
        const errors: string[] = []
        const where: Expr = { in: [{ field: 'id' }, Array.from({ length: 30 }, (_, index) => ({ value: testId(`n${index}`) }))] }
        connection.subscribe('notes/notes', { where }, {
            onSnapshot: () => {},
            onDelta: () => {},
            onInsert: () => {},
            onUpdate: () => {},
            onDelete: () => {},
            onError: (error) => errors.push(error.code),
        })
        expect(errors).toEqual([])
        await Promise.resolve()
        expect(errors).toEqual(['frame_too_large'])
        expect(socket(0).frames().filter((frame) => frame.t === 'sub')).toEqual([])
    })

    it('a close 1009 ends the first agg that the server did not answer with frame_too_large', () => {
        const { connection, socket } = openFake()
        const { handlers, seen } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        socket(0).fireClose(1009)
        expect(seen.errors.map((error) => error.code)).toEqual(['frame_too_large'])
        vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(1).fireOpen()
        socket(1).receive(ready(0, SESSION, true))
        expect(aggs(socket(1))).toEqual([])
    })

    it('an unsupported_protocol error ends every aggregate with that error, and a later aggregate gets it at once (after the call returns)', async () => {
        const { connection, socket } = openFake()
        const { handlers, seen } = record()
        connection.aggregate('notes/notes', QUERY, handlers)
        socket(0).fireOpen()
        socket(0).receive({ t: 'error', code: 'unsupported_protocol', message: 'this server speaks 1 to 1', supported: { min: 1, max: 1 } })
        expect(seen.errors.map((error) => error.code)).toEqual(['unsupported_protocol'])
        const later = record()
        connection.aggregate('notes/notes', QUERY, later.handlers)
        await Promise.resolve()
        expect(later.seen.errors.map((error) => error.code)).toEqual(['unsupported_protocol'])
    })

    it('a handler that throws is reported and does not stop the later frames', () => {
        const { connection, socket } = openFake()
        const changes: number[] = []
        connection.aggregate('notes/notes', QUERY, {
            onSnapshot: () => {
                throw new Error('store refused')
            },
            onChange: (upserts) => changes.push(upserts.length),
        })
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        const frame = aggs(socket(0))[0]
        socket(0).receive({ t: 'aggSnapshot', agg: frame?.id, seq: 1, groups: [] })
        expect(reports.map((error) => error.code)).toEqual(['handler_failed'])
        socket(0).receive({ t: 'aggChange', agg: frame?.id, seq: 2, upserts: [group('a', 1)], deletes: [] })
        expect(changes).toEqual([1])
    })
})

describe('hello', () => {
    it('the report of a ready that is not valid holds no user id and no tag', async () => {
        const fakes = fakeSockets()
        const reported: FerrobaseError[] = []
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => reported.push(error) })
        const socket = fakes.sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        await socket.sentFrame((frame) => frame.t === 'hello')
        const userTag = 'c'.repeat(32)
        socket.receive({ ...ready(), user: { id: 'user-secret', role: 'member' }, userTag, limits: null })
        connection.close()
        expect(reported.map((error) => error.code)).toEqual(['invalid_message'])
        expect(reported[0]?.message).toContain('ready')
        expect(reported[0]?.message).not.toContain('user-secret')
        expect(reported[0]?.message).not.toContain(userTag.slice(0, 8))
    })

    it('hello_carries_the_build', () => {
        const hellos: Record<string, unknown>[] = []
        for (const build of ['abc', undefined]) {
            const fakes = fakeSockets()
            const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, build, platform: 'ios' })
            const socket = fakes.sockets[0]
            if (!socket) throw new Error('no socket')
            socket.fireOpen()
            const first = socket.frames()[0] as Record<string, unknown> | undefined
            connection.close()
            if (!first) throw new Error('no frame after open')
            hellos.push(first)
        }
        expect(hellos[0]).toMatchObject({ t: 'hello', build: 'abc', platform: 'ios' })
        expect(hellos[1]).toMatchObject({ t: 'hello', build: null, platform: 'ios' })
        expect(hellos[1]).not.toHaveProperty('bundleId')
    })
})
