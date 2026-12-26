import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, FerrobaseError, type Row } from '../src/index.ts'
import { MAX_WRITE_WAIT_MS, newWriteKey, RATE_RETRY_MS } from '../src/connection.ts'
import { fakeSockets, fakeToken, ready } from './fake-socket.ts'
import { connectAs, note, testId, waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'
import { Gate } from './sockets.ts'

// An insert of the note named `name` of the user named `owner` (see `note`).
const insert = (name: string, owner = 'alice') => [{ op: 'insert' as const, collection: 'notes/notes', row: note(name, owner) }]

describe('a write that waits for the reconnect, on a real server', () => {
    let server: TestServer
    const connections: Connection[] = []

    // A connection of the user named `name`: its user id is `testId(name)`.
    function open(name: string, gate?: Gate): Connection {
        const connection = connectAs(server, testId(name), { webSocketFactory: gate?.factory })
        connections.push(connection)
        return connection
    }

    // The rows that a new subscription of another user holds now.
    async function rowsNow(): Promise<Row[]> {
        const bob = open('bob')
        let rows: Row[] | null = null
        const stop = bob.subscribe('notes/notes', { where: null }, {
            onSnapshot: (snapshot) => (rows = snapshot),
            onInsert: () => {},
            onUpdate: () => {},
            onDelta: () => {},
            onDelete: () => {},
        })
        await waitFor(() => rows !== null, 'the snapshot of bob')
        stop()
        return rows as unknown as Row[]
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

    it('a write whose answer was lost resolves after the reconnect, the row exists once, no unknown_outcome', async () => {
        const gate = new Gate()
        gate.dropped.add('writeResult')
        gate.dropped.add('commit')
        const alice = open('alice', gate)
        await waitFor(() => alice.status() === 'open', 'alice to be open')
        let outcome: 'pending' | 'resolved' | FerrobaseError = 'pending'
        const result = alice.write(insert('n1')).then(
            () => (outcome = 'resolved'),
            (error: FerrobaseError) => (outcome = error)
        )
        // The server committed: another user sees the row. Alice got no answer.
        const bob = open('bob')
        const seen: string[] = []
        bob.subscribe('notes/notes', { where: null }, {
            onSnapshot: (rows) => seen.push(...rows.map((row) => String(row.id))),
            onInsert: (row) => seen.push(String(row.id)),
            onUpdate: () => {},
            onDelta: () => {},
            onDelete: () => {},
        })
        await waitFor(() => seen.includes(testId('n1')), 'the committed row')
        expect(outcome).toBe('pending')

        gate.offline = true
        gate.current?.close()
        await waitFor(() => alice.status() === 'closed', 'the close')
        expect(outcome).toBe('pending')
        gate.offline = false
        gate.dropped.clear()
        await result
        expect(outcome).toBe('resolved')
        expect((await rowsNow()).map((row) => row.id)).toEqual([testId('n1')])
    })

    it('a write that was not sent when the socket closed is sent after the reconnect', async () => {
        const gate = new Gate()
        gate.offline = true
        const alice = open('alice', gate)
        expect(alice.status()).toBe('connecting')
        const result = alice.write(insert('n1'))
        await waitFor(() => alice.status() === 'closed', 'the failed connect')
        gate.offline = false
        await result
        expect((await rowsNow()).map((row) => row.id)).toEqual([testId('n1')])
    })
})

describe('a write that waits for the reconnect, on a fake socket', () => {
    const connections: Connection[] = []
    const WAIT_MS = 5_000
    // The first back-off is 250 ms ±20 %: 300 ms always passes it.
    const FIRST_BACKOFF_MS = 300

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    function openFake(maxWriteWaitMs = WAIT_MS, onProtocolError?: (error: FerrobaseError) => void) {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, maxWriteWaitMs, onProtocolError })
        connections.push(connection)
        const at = (index: number) => {
            const socket = fakes.sockets[index]
            if (!socket) throw new Error(`no socket ${index}`)
            return socket
        }
        return { connection, sockets: fakes.sockets, at }
    }

    const writeFrames = (socket: { frames(): { t: string; id?: string }[] }) =>
        socket.frames().filter((frame) => frame.t === 'write') as unknown as { id: string; key: string; ops: { row: Row }[] }[]

    const failure = (code: string) => (error: unknown) => error instanceof FerrobaseError && error.code === code

    it('newWriteKey makes 32 lowercase hex characters, a new one each time', () => {
        const keys = new Set(Array.from({ length: 50 }, () => newWriteKey()))
        expect(keys.size).toBe(50)
        for (const key of keys) {
            expect(key).toMatch(/^[0-9a-f]{32}$/)
        }
        expect(MAX_WRITE_WAIT_MS).toBe(60_000)
    })

    it('a write sends a key, and the same key again after a reconnect', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        const pending = connection.write(insert('n1'))
        const [first] = writeFrames(at(0))
        expect(first?.key).toMatch(/^[0-9a-f]{32}$/)
        at(0).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        at(1).fireOpen()
        at(1).receive(ready(7, 'a'.repeat(32), true))
        const [again] = writeFrames(at(1))
        expect(again?.key).toBe(first?.key)
        expect(again?.ops).toEqual(first?.ops)
        at(1).receive({ t: 'writeResult', id: again?.id, ok: true, seq: 5 })
        await expect(pending).resolves.toBeUndefined()
    })

    it('a replayed answer with the original seq settles only after the resumed subscriptions are in', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready(3))
        let snapshots = 0
        connection.subscribe('notes/notes', { where: null }, {
            onSnapshot: () => (snapshots += 1),
            onInsert: () => {},
            onUpdate: () => {},
            onDelta: () => {},
            onDelete: () => {},
        })
        const subId = at(0).frames().find((frame) => frame.t === 'sub')?.id
        at(0).receive({ t: 'snapshot', sub: subId, rows: [], seq: 3 })
        let outcome = 'pending'
        const pending = connection.write(insert('n1')).then(() => (outcome = 'resolved'))
        at(0).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        at(1).fireOpen()
        // The new ready is above the write's number; the answer comes before the snapshot.
        at(1).receive(ready(9, 'a'.repeat(32), true))
        const resub = at(1).frames().find((frame) => frame.t === 'sub')?.id
        const [again] = writeFrames(at(1))
        at(1).receive({ t: 'writeResult', id: again?.id, ok: true, seq: 4 })
        await Promise.resolve()
        expect(outcome).toBe('pending')
        at(1).receive({ t: 'snapshot', sub: resub, rows: [], seq: 9 })
        await pending
        expect(outcome).toBe('resolved')
        expect(snapshots).toBe(2)
    })

    it('a write that waited past the limit after it was sent rejects with unknown_outcome, and one never sent with offline', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        const sent = connection.write(insert('n1'))
        const sentRejection = expect(sent).rejects.toSatisfy(failure('unknown_outcome'))
        at(0).fireClose()
        // The write below is made while the socket is connecting, so it is queued and never sent.
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const unsent = connection.write(insert('n2'))
        const unsentRejection = expect(unsent).rejects.toSatisfy(failure('offline'))
        // Each new socket fails before it opens.
        at(1).fireError()
        vi.advanceTimersByTime(WAIT_MS)
        // Each write counts from its own creation: the unsent one was made 250 ms later.
        await sentRejection
        await unsentRejection
        expect(writeFrames(at(0))).toHaveLength(1)
    })

    it('a write that waits less than the limit is not rejected', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        const pending = connection.write(insert('n1'))
        at(0).fireClose()
        vi.advanceTimersByTime(WAIT_MS - 1)
        let outcome = 'pending'
        pending.then(
            () => (outcome = 'resolved'),
            () => (outcome = 'rejected')
        )
        await Promise.resolve()
        expect(outcome).toBe('pending')
        vi.advanceTimersByTime(1)
        await expect(pending).rejects.toSatisfy(failure('unknown_outcome'))
    })

    it('a write in the back-off gap waits, and is sent after the reconnect', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        at(0).fireClose()
        expect(connection.status()).toBe('closed')
        let outcome = 'pending'
        const pending = connection.write(insert('n1')).then(
            () => (outcome = 'resolved'),
            (error: FerrobaseError) => (outcome = error.code)
        )
        await Promise.resolve()
        expect(outcome).toBe('pending')
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        at(1).fireOpen()
        at(1).receive(ready(2))
        const [sent] = writeFrames(at(1))
        expect(sent?.ops[0]?.row.id).toBe(testId('n1'))
        at(1).receive({ t: 'writeResult', id: sent?.id, ok: true, seq: 3 })
        at(1).receive({ t: 'commit', seq: 3 })
        await pending
        expect(outcome).toBe('resolved')
    })

    it('write() after close() rejects at once with offline', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        connection.close()
        at(0).fireClose()
        await expect(connection.write(insert('n1'))).rejects.toSatisfy(failure('offline'))
    })

    it('a write on an open socket that never answers fails with unknown_outcome at the limit', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        let outcome = 'pending'
        const pending = connection.write(insert('n1'))
        pending.catch((error: FerrobaseError) => (outcome = error.code))
        vi.advanceTimersByTime(WAIT_MS - 1)
        await Promise.resolve()
        expect(outcome).toBe('pending')
        vi.advanceTimersByTime(1)
        await expect(pending).rejects.toSatisfy(failure('unknown_outcome'))
    })

    it('a write while the connect hangs fails with offline at the limit', async () => {
        const { connection } = openFake()
        const pending = connection.write(insert('n1'))
        const rejection = expect(pending).rejects.toSatisfy(failure('offline'))
        vi.advanceTimersByTime(WAIT_MS)
        await rejection
    })

    it('a resend that the server applies fresh (seq above ready.seq) resolves only after its commit frame', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready(3))
        connection.subscribe('notes/notes', { where: null }, { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {} })
        const subId = at(0).frames().find((frame) => frame.t === 'sub')?.id
        at(0).receive({ t: 'snapshot', sub: subId, rows: [], seq: 3 })
        let outcome = 'pending'
        const pending = connection.write(insert('n1')).then(() => (outcome = 'resolved'))
        // The socket drops before the server reads the write.
        at(0).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        at(1).fireOpen()
        at(1).receive(ready(9, 'a'.repeat(32), true))
        const resub = at(1).frames().find((frame) => frame.t === 'sub')?.id
        at(1).receive({ t: 'snapshot', sub: resub, rows: [], seq: 9 })
        const [again] = writeFrames(at(1))
        at(1).receive({ t: 'writeResult', id: again?.id, ok: true, seq: 10 })
        await Promise.resolve()
        expect(outcome).toBe('pending')
        at(1).receive({ t: 'commit', seq: 10 })
        await pending
        expect(outcome).toBe('resolved')
    })

    it('no timer is left after a write resolves, rejects, or the connection closes', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        // An open socket has one timer of its own: the keepalive (one at a time). A write adds one more while it waits.
        const keepalive = vi.getTimerCount()
        expect(keepalive).toBe(1)
        const resolved = connection.write(insert('n1'))
        expect(vi.getTimerCount()).toBe(keepalive + 1)
        const [first] = writeFrames(at(0))
        at(0).receive({ t: 'writeResult', id: first?.id, ok: true, seq: 1 })
        at(0).receive({ t: 'commit', seq: 1 })
        await resolved
        expect(vi.getTimerCount()).toBe(keepalive)
        const rejected = connection.write(insert('n2'))
        const rejection = expect(rejected).rejects.toSatisfy(failure('rule_denied'))
        const second = writeFrames(at(0))[1]
        at(0).receive({ t: 'writeResult', id: second?.id, ok: false, error: { code: 'rule_denied', message: 'no' } })
        await rejection
        expect(vi.getTimerCount()).toBe(keepalive)
        const open = connection.write(insert('n3'))
        const closed = expect(open).rejects.toSatisfy(failure('unknown_outcome'))
        connection.close()
        at(0).fireClose()
        await closed
        expect(vi.getTimerCount()).toBe(0)
    })

    it('resent writes go before new writes, in their first order, with their first keys', () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        for (const id of ['a', 'b']) {
            connection.write(insert(id)).catch(() => {})
        }
        const before = writeFrames(at(0))
        expect(before).toHaveLength(2)
        at(0).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        // A new write while the new socket connects.
        connection.write(insert('c')).catch(() => {})
        at(1).fireOpen()
        at(1).receive(ready())
        const after = writeFrames(at(1))
        expect(after.map((frame) => frame.ops[0]?.row.id)).toEqual([testId('a'), testId('b'), testId('c')])
        expect(after.slice(0, 2).map((frame) => frame.key)).toEqual(before.map((frame) => frame.key))
        expect(new Set(after.map((frame) => frame.key)).size).toBe(3)
    })

    it('a refused connection fails the waiting writes at once: a sent one with unknown_outcome, an unsent one with the error', async () => {
        // The refusal goes to `onProtocolError` too; the test takes it, so the default reporter does not print it.
        const reported: string[] = []
        const { connection, at } = openFake(WAIT_MS, (error) => reported.push(error.code))
        at(0).fireOpen()
        at(0).receive(ready())
        const sent = connection.write(insert('n1'))
        const sentRejection = expect(sent).rejects.toSatisfy(failure('unknown_outcome'))
        at(0).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        const unsent = connection.write(insert('n2'))
        const unsentRejection = expect(unsent).rejects.toSatisfy(failure('unsupported_protocol'))
        at(1).fireOpen()
        at(1).receive({ t: 'error', code: 'unsupported_protocol', message: 'protocol 6 is not served' })
        await sentRejection
        await unsentRejection
        expect(reported).toEqual(['unsupported_protocol'])
    })

    it('a write answered with a refusal after the reconnect rejects with that refusal', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        const pending = connection.write(insert('n1'))
        const rejection = expect(pending).rejects.toSatisfy(failure('rejected'))
        at(0).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        at(1).fireOpen()
        at(1).receive(ready())
        const [again] = writeFrames(at(1))
        at(1).receive({ t: 'writeResult', id: again?.id, ok: false, error: { code: 'rejected', message: 'no' } })
        await rejection
    })

    it('a write refused with server_error is not sent again: a hook that throws throws again, and the app gets the error at once', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        const pending = connection.write(insert('n1'))
        const rejection = expect(pending).rejects.toSatisfy(failure('server_error'))
        const [first] = writeFrames(at(0))
        at(0).receive({ t: 'writeResult', id: first?.id, ok: false, error: { code: 'server_error', message: 'the server could not do this write' } })
        await rejection
        vi.advanceTimersByTime(10 * RATE_RETRY_MS)
        expect(writeFrames(at(0))).toHaveLength(1)
    })

    it('a write refused with write_too_large is not sent again: the same write is too large again', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        const pending = connection.write(insert('n1'))
        const rejection = expect(pending).rejects.toSatisfy(failure('write_too_large'))
        const [first] = writeFrames(at(0))
        at(0).receive({ t: 'writeResult', id: first?.id, ok: false, error: { code: 'write_too_large', message: 'too large' } })
        await rejection
        vi.advanceTimersByTime(10 * RATE_RETRY_MS)
        expect(writeFrames(at(0))).toHaveLength(1)
    })

    it('hook_timeout rejects a direct write at once, with no second send', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        const pending = connection.write(insert('n1'))
        const rejection = expect(pending).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'hook_timeout' && error.reason === 'commit'
        )
        const [first] = writeFrames(at(0))
        at(0).receive({
            t: 'writeResult',
            id: first?.id,
            ok: false,
            error: { code: 'hook_timeout', message: 'the server could not do this write in time', reason: 'commit' },
        })
        vi.advanceTimersByTime(10 * RATE_RETRY_MS)
        expect(writeFrames(at(0))).toHaveLength(1)
        await rejection
        const later = connection.write(insert('n2'))
        const [, second] = writeFrames(at(0))
        expect(second?.key).not.toBe(first?.key)
        at(0).receive({ t: 'writeResult', id: second?.id, ok: true, seq: 1 })
        at(0).receive({ t: 'commit', seq: 1 })
        await expect(later).resolves.toBeUndefined()
    })

    for (const code of ['server_busy', 'write_conflict']) {
        it(`a write refused with ${code} (not stored with its key) is sent again with the same key, and resolves`, async () => {
            const { connection, at } = openFake()
            at(0).fireOpen()
            at(0).receive(ready())
            const pending = connection.write(insert('n1'))
            const [first] = writeFrames(at(0))
            at(0).receive({ t: 'writeResult', id: first?.id, ok: false, error: { code, message: 'not now' } })
            vi.advanceTimersByTime(RATE_RETRY_MS - 1)
            expect(writeFrames(at(0))).toHaveLength(1)
            vi.advanceTimersByTime(1)
            const [, again] = writeFrames(at(0))
            expect(again?.key).toBe(first?.key)
            at(0).receive({ t: 'writeResult', id: again?.id, ok: true, seq: 1 })
            at(0).receive({ t: 'commit', seq: 1 })
            await expect(pending).resolves.toBeUndefined()
        })
    }

    it('a write refused with server_busy 5 times in a row is sent 5 times again, and the sixth refusal goes to the app', async () => {
        const { connection, at } = openFake(120_000)
        at(0).fireOpen()
        at(0).receive(ready())
        const pending = connection.write(insert('n1'))
        const rejection = expect(pending).rejects.toSatisfy(failure('server_busy'))
        for (let attempt = 0; attempt < 6; attempt++) {
            const frames = writeFrames(at(0))
            expect(frames).toHaveLength(attempt + 1)
            at(0).receive({ t: 'writeResult', id: frames.at(-1)?.id, ok: false, error: { code: 'server_busy', message: 'busy' } })
            vi.advanceTimersByTime(RATE_RETRY_MS * 2 ** attempt)
        }
        await rejection
        expect(writeFrames(at(0))).toHaveLength(6)
    })

    it('a write refused with rejected is not sent again: the app gets the error with its field and reason', async () => {
        const { connection, at } = openFake()
        at(0).fireOpen()
        at(0).receive(ready())
        const pending = connection.write(insert('n1'))
        const rejection = expect(pending).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'rejected' && error.field === 'title' && error.reason === 'empty'
        )
        const [first] = writeFrames(at(0))
        at(0).receive({ t: 'writeResult', id: first?.id, ok: false, error: { code: 'rejected', message: 'no', field: 'title', reason: 'empty' } })
        await rejection
        vi.advanceTimersByTime(10 * RATE_RETRY_MS)
        expect(writeFrames(at(0))).toHaveLength(1)
    })
})
