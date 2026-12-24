// The keepalive of the connection (spec section 10), and what the connection does for each close code of
// the server. A fake socket and fake timers: the test fires each event itself, and time moves only when
// the test moves it.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
    type Connection,
    connect,
    FerrobaseError,
    PING_AFTER_MS,
    PONG_TIMEOUT_MS,
    RECONNECT_DELAYS_MS,
    type Row,
} from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

const NOOP = {
    onSnapshot: () => {},
    onDelta: () => {},
    onInsert: () => {},
    onUpdate: () => {},
    onDelete: () => {},
}

const pings = (socket: FakeSocket) => socket.frames().filter((frame) => frame.t === 'ping').length
const insertOps = (row: Row) => [{ op: 'insert' as const, collection: 'notes/notes', row }]

describe('keepalive and close codes', () => {
    const connections: Connection[] = []
    let reports: FerrobaseError[] = []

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

    // A connection on fake sockets. `random` gives a jitter factor of exactly 1.
    function openFake(options: { open?: boolean; ready?: boolean; reconnectDelaysMs?: readonly number[] } = {}) {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            onProtocolError: (error) => reports.push(error),
            reconnectDelaysMs: options.reconnectDelaysMs,
        })
        connections.push(connection)
        const socket = (index: number) => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        if (options.open !== false) {
            socket(0).fireOpen()
        }
        if (options.open !== false && options.ready !== false) {
            socket(0).receive(ready())
        }
        return { connection, socket, count: () => fakes.sockets.length }
    }

    it('reconnectDelaysMs gives the waits of the back-off, from a copy of the list, and the last one repeats', () => {
        const delays = [40, 70]
        const { socket, count } = openFake({ reconnectDelaysMs: delays })
        // A change of the caller's list after connect does not reach the connection.
        delays[0] = 5_000
        delays[1] = 5_000
        socket(0).fireClose()
        vi.advanceTimersByTime(39)
        expect(count()).toBe(1)
        vi.advanceTimersByTime(1)
        expect(count()).toBe(2)
        socket(1).fireClose()
        vi.advanceTimersByTime(70)
        expect(count()).toBe(3)
        socket(2).fireClose()
        vi.advanceTimersByTime(69)
        expect(count()).toBe(3)
        vi.advanceTimersByTime(1)
        expect(count()).toBe(4)
    })

    it('refuses at connect a reconnectDelaysMs that is empty or holds a wait that is not a finite number of 0 or more', () => {
        const lists: unknown[][] = [[], [-1], [10, Number.NaN], [Number.POSITIVE_INFINITY], ['10'], [10, undefined]]
        for (const list of lists) {
            expect(() => openFake({ reconnectDelaysMs: list as number[] }), JSON.stringify(list)).toThrow(RangeError)
        }
        expect(() => openFake({ reconnectDelaysMs: [] })).toThrow('reconnectDelaysMs must be a list of at least one wait in ms')
        expect(() => openFake({ reconnectDelaysMs: [-1] })).toThrow('each wait of reconnectDelaysMs must be a finite number of 0 or more ms, not -1')
        // A wait of 0 is a wait.
        const { count, socket } = openFake({ reconnectDelaysMs: [0] })
        socket(0).fireClose()
        vi.advanceTimersByTime(0)
        expect(count()).toBe(2)
    })

    it('the constants are 25 s and 10 s', () => {
        expect([PING_AFTER_MS, PONG_TIMEOUT_MS]).toEqual([25_000, 10_000])
    })

    it('sends a ping when no frame came for PING_AFTER_MS, and not before', () => {
        const { socket } = openFake()
        vi.advanceTimersByTime(PING_AFTER_MS - 1)
        expect(pings(socket(0))).toBe(0)
        vi.advanceTimersByTime(1)
        expect(pings(socket(0))).toBe(1)
        expect(socket(0).sent.at(-1)).toBe('{"t":"ping"}')
    })

    it('a pong starts the time again, and the next ping comes PING_AFTER_MS after it', () => {
        const { socket } = openFake()
        vi.advanceTimersByTime(PING_AFTER_MS)
        vi.advanceTimersByTime(1_000)
        socket(0).receive({ t: 'pong' })
        // The pong time of the first ping would end now; the socket stays.
        vi.advanceTimersByTime(PONG_TIMEOUT_MS)
        expect(socket(0).closeCalls).toBe(0)
        vi.advanceTimersByTime(PING_AFTER_MS - PONG_TIMEOUT_MS - 1)
        expect(pings(socket(0))).toBe(1)
        vi.advanceTimersByTime(1)
        expect(pings(socket(0))).toBe(2)
    })

    it('any frame starts the time again, not only a pong', () => {
        const { socket } = openFake()
        vi.advanceTimersByTime(20_000)
        socket(0).receive({ t: 'commit', seq: 1 })
        vi.advanceTimersByTime(PING_AFTER_MS - 1)
        expect(pings(socket(0))).toBe(0)
        vi.advanceTimersByTime(1)
        expect(pings(socket(0))).toBe(1)
        // A frame that is not valid is still a sign of life.
        socket(0).receive({ t: 'nonsense' })
        vi.advanceTimersByTime(PONG_TIMEOUT_MS)
        expect(socket(0).closeCalls).toBe(0)
        expect(reports.map((error) => error.code)).toEqual(['invalid_message'])
    })

    it('closes the socket and reconnects with the first back-off when no frame comes PONG_TIMEOUT_MS after the ping', () => {
        const { connection, socket, count } = openFake()
        vi.advanceTimersByTime(PING_AFTER_MS)
        vi.advanceTimersByTime(PONG_TIMEOUT_MS - 1)
        expect(socket(0).closeCalls).toBe(0)
        expect(connection.status()).toBe('open')
        vi.advanceTimersByTime(1)
        expect(socket(0).closeCalls).toBe(1)
        // The connection does not wait for the close event of a dead socket.
        expect(connection.status()).toBe('closed')
        const first = RECONNECT_DELAYS_MS[0] ?? 0
        vi.advanceTimersByTime(first - 1)
        expect(count()).toBe(1)
        vi.advanceTimersByTime(1)
        expect(count()).toBe(2)
        // The close event of the dead socket, when it comes late, changes nothing.
        socket(0).fireClose()
        vi.advanceTimersByTime(60_000)
        expect(count()).toBe(2)
        expect(reports).toEqual([])
    })

    it('goes on with the back-off while the connection stays dead, and a ready starts it again', () => {
        const { socket, count } = openFake()
        vi.advanceTimersByTime(PING_AFTER_MS + PONG_TIMEOUT_MS)
        vi.advanceTimersByTime(250)
        expect(count()).toBe(2)
        // The new socket opens and says nothing: the keepalive finds it dead after 35 s, and the wait is 500 ms now.
        socket(1).fireOpen()
        vi.advanceTimersByTime(PING_AFTER_MS + PONG_TIMEOUT_MS)
        expect(socket(1).closeCalls).toBe(1)
        expect(pings(socket(1))).toBe(0)
        vi.advanceTimersByTime(499)
        expect(count()).toBe(2)
        vi.advanceTimersByTime(1)
        expect(count()).toBe(3)
        socket(2).fireOpen()
        socket(2).receive(ready())
        socket(2).fireClose()
        vi.advanceTimersByTime(250)
        expect(count()).toBe(4)
    })

    it('a connection that opens and never gets its ready is closed, and sends no ping before the ready', () => {
        const { socket } = openFake({ ready: false })
        vi.advanceTimersByTime(PING_AFTER_MS + PONG_TIMEOUT_MS - 1)
        expect(socket(0).closeCalls).toBe(0)
        vi.advanceTimersByTime(1)
        expect(socket(0).closeCalls).toBe(1)
        expect(pings(socket(0))).toBe(0)
    })

    it('close() stops the timers: no ping, no reconnect', () => {
        const { connection, socket, count } = openFake()
        vi.advanceTimersByTime(PING_AFTER_MS)
        connection.close()
        socket(0).fireClose()
        vi.advanceTimersByTime(10 * (PING_AFTER_MS + PONG_TIMEOUT_MS))
        expect(pings(socket(0))).toBe(1)
        expect(count()).toBe(1)
    })

    it('the close code 4001 stops the connection for good, also with no error frame before it', () => {
        const { connection, socket, count } = openFake()
        const errors: FerrobaseError[] = []
        connection.subscribe('notes/notes', { where: null }, { ...NOOP, onError: (error) => errors.push(error) })
        socket(0).fireClose(4001)
        vi.advanceTimersByTime(10 * (PING_AFTER_MS + PONG_TIMEOUT_MS))
        expect(count()).toBe(1)
        expect(connection.status()).toBe('closed')
        expect(errors.map((error) => error.code)).toEqual(['unsupported_protocol'])
        expect(reports.map((error) => error.code)).toEqual(['unsupported_protocol'])
        return expect(connection.write(insertOps({ id: testId('n1') }))).rejects.toMatchObject({ code: 'unsupported_protocol' })
    })

    it('the close code 4002 (a refused token) gets a new token at once; a second 4002 in sequence stops the connection (signed_out)', () => {
        const { connection, socket, count } = openFake({ ready: false })
        socket(0).fireClose(4002)
        // The token source answers at once, so the second socket is there with no wait.
        expect(count()).toBe(2)
        expect(reports).toEqual([])
        socket(1).fireOpen()
        socket(1).fireClose(4002)
        vi.advanceTimersByTime(10 * (PING_AFTER_MS + PONG_TIMEOUT_MS))
        expect(count()).toBe(2)
        expect(connection.status()).toBe('closed')
        expect(reports.map((error) => error.code)).toEqual(['signed_out'])
        return expect(connection.write(insertOps({ id: testId('n1') }))).rejects.toMatchObject({ code: 'signed_out' })
    })

    it('an invalid_token error and then close 4002 report nothing and connect again; after a ready, a 4002 is a first one again', () => {
        const { socket, count } = openFake({ ready: false })
        socket(0).receive({ t: 'error', code: 'invalid_token', message: 'the token is not valid' })
        socket(0).fireClose(4002)
        expect(count()).toBe(2)
        expect(reports).toEqual([])
        socket(1).fireOpen()
        socket(1).receive(ready())
        socket(1).fireClose(4002)
        expect(count()).toBe(3)
        expect(reports).toEqual([])
    })

    // Seed 7011 of the queue property test: the server restarts with a new database id two times before the client got
    // a `ready`. The new token after the first 4002 got no answer (its socket closed with another code), so the 4002 of
    // a later socket is a first one: one more new token, not "signed out".
    it('a 4002, then a close of the next socket with another code before its ready: a later 4002 is a first one again', () => {
        const { connection, socket, count } = openFake({ ready: false })
        socket(0).fireClose(4002)
        expect(count()).toBe(2)
        socket(1).fireOpen()
        socket(1).fireClose(1001)
        vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
        expect(count()).toBe(3)
        socket(2).fireOpen()
        socket(2).fireClose(4002)
        // A first 4002: the token source gives a new token at once, and the connection connects again.
        expect(reports).toEqual([])
        expect(count()).toBe(4)
        expect(connection.status()).not.toBe('closed')
    })

    it('an invalid_token error before each of two 4002 in sequence stops the connection, reported once with that code', () => {
        const { connection, socket, count } = openFake({ ready: false })
        socket(0).receive({ t: 'error', code: 'invalid_token', message: 'the token is not valid' })
        socket(0).fireClose(4002)
        socket(1).fireOpen()
        socket(1).receive({ t: 'error', code: 'invalid_token', message: 'the token is not valid' })
        socket(1).fireClose(4002)
        vi.advanceTimersByTime(10 * (PING_AFTER_MS + PONG_TIMEOUT_MS))
        expect(count()).toBe(2)
        expect(connection.status()).toBe('closed')
        expect(reports.map((error) => error.code)).toEqual(['signed_out'])
        expect(reports[0]?.message).toContain('invalid_token')
        return expect(connection.write(insertOps({ id: testId('n1') }))).rejects.toMatchObject({ code: 'signed_out' })
    })

    it('an error with no id before ready, then another close, is reported once and the client reconnects', () => {
        const { socket, count } = openFake({ ready: false })
        socket(0).receive({ t: 'error', code: 'storage', message: 'the server has no schema version' })
        socket(0).fireClose(1013)
        expect(reports.map((error) => error.code)).toEqual(['storage'])
        vi.advanceTimersByTime(300)
        expect(count()).toBe(2)
    })

    it('the close codes 1013 and 4000 reconnect with the back-off', () => {
        const { socket, count } = openFake()
        socket(0).fireClose(1013)
        vi.advanceTimersByTime(249)
        expect(count()).toBe(1)
        vi.advanceTimersByTime(1)
        expect(count()).toBe(2)
        // No ready on the second socket: the next wait is the second one.
        socket(1).fireOpen()
        socket(1).fireClose(4000)
        vi.advanceTimersByTime(499)
        expect(count()).toBe(2)
        vi.advanceTimersByTime(1)
        expect(count()).toBe(3)
        expect(reports).toEqual([])
    })

    it('too_many_connections with close 1013 is reported once over many back-off attempts, and again after a ready', () => {
        const { socket } = openFake({ ready: false })
        for (let index = 0; index < 4; index += 1) {
            socket(index).receive({ t: 'error', code: 'too_many_connections', message: 'a user holds at most 32 connections' })
            socket(index).fireClose(1013)
            vi.advanceTimersByTime(20_000)
            socket(index + 1).fireOpen()
        }
        expect(reports.map((error) => error.code)).toEqual(['too_many_connections'])
        // A ready ends the episode: a later refusal is a new one, and is reported.
        socket(4).receive(ready())
        socket(4).fireClose(1006)
        vi.advanceTimersByTime(20_000)
        socket(5).fireOpen()
        socket(5).receive({ t: 'error', code: 'too_many_connections', message: 'a user holds at most 32 connections' })
        expect(reports.map((error) => error.code)).toEqual(['too_many_connections', 'too_many_connections'])
    })

    describe('a frame that is too large', () => {
        const bigRow = (bytes: number): Row => ({ id: testId('n1'), title: 'x'.repeat(bytes) })

        it('a write over the limit that ready told rejects at once with frame_too_large and sends nothing', async () => {
            const { connection, socket } = openFake({ ready: false })
            socket(0).receive(ready(0, 'a'.repeat(32), false, { ...LIMITS, maxFrameBytes: 1000 }))
            const sentBefore = socket(0).sent.length
            await expect(connection.write(insertOps(bigRow(2000)))).rejects.toMatchObject({ code: 'frame_too_large' })
            // The limit is in bytes: 400 characters of 3 bytes are 1200 bytes.
            await expect(connection.write(insertOps({ id: testId('n2'), title: '€'.repeat(400) }))).rejects.toMatchObject({ code: 'frame_too_large' })
            expect(socket(0).sent.length).toBe(sentBefore)
            // A small write goes out.
            void connection.write(insertOps({ id: testId('n3'), title: 'ok' }))
            expect(socket(0).frames().at(-1)?.t).toBe('write')
        })

        it('before the first ready, the limit is the default of 1 MiB', async () => {
            const { connection, socket } = openFake({ open: false })
            await expect(connection.write(insertOps(bigRow(1_048_576)))).rejects.toMatchObject({ code: 'frame_too_large' })
            expect(socket(0).sent).toEqual([])
        })

        it('a sub over the limit ends with frame_too_large through its onError (after the call returns) and is not sent', async () => {
            const { connection, socket } = openFake({ ready: false })
            socket(0).receive(ready(0, 'a'.repeat(32), false, { ...LIMITS, maxFrameBytes: 1000 }))
            const errors: FerrobaseError[] = []
            connection.subscribe(
                'notes/notes',
                { where: { eq: [{ field: 'title' }, { value: 'x'.repeat(2000) }] } },
                { ...NOOP, onError: (error) => errors.push(error) }
            )
            expect(errors).toEqual([])
            await Promise.resolve()
            expect(errors.map((error) => error.code)).toEqual(['frame_too_large'])
            expect(socket(0).frames().filter((frame) => frame.t === 'sub')).toEqual([])
        })

        it('a write that was made while offline and is too large for the new limit rejects, and the rest go out', async () => {
            const { connection, socket, count } = openFake({ ready: false })
            socket(0).receive(ready())
            socket(0).fireClose()
            const big = connection.write(insertOps(bigRow(5000)))
            const small = connection.write(insertOps({ id: testId('n2'), title: 'ok' }))
            vi.advanceTimersByTime(250)
            expect(count()).toBe(2)
            socket(1).fireOpen()
            // The server now takes at most 1000 bytes.
            socket(1).receive(ready(0, 'a'.repeat(32), true, { ...LIMITS, maxFrameBytes: 1000 }))
            await expect(big).rejects.toMatchObject({ code: 'frame_too_large' })
            const writes = socket(1).frames().filter((frame) => frame.t === 'write')
            expect(writes).toHaveLength(1)
            const id = writes[0]?.id
            socket(1).receive({ t: 'writeResult', id, ok: true, seq: 1 })
            socket(1).receive({ t: 'commit', seq: 1 })
            await expect(small).resolves.toBeUndefined()
        })

        it('the close code 1009 rejects the first frame that the server did not answer, and sends the others again', async () => {
            const { connection, socket, count } = openFake()
            const errors: FerrobaseError[] = []
            const first = connection.write(insertOps({ id: testId('n1'), title: 'first' }))
            const second = connection.write(insertOps({ id: testId('n2'), title: 'second' }))
            const sent = socket(0).frames().filter((frame) => frame.t === 'write')
            expect(sent).toHaveLength(2)
            // The server answered nothing for the first write, so the first one is the frame that it refused to read.
            const [firstFrame, secondFrame] = [JSON.parse(socket(0).sent[socket(0).sent.length - 2] ?? '{}'), JSON.parse(socket(0).sent.at(-1) ?? '{}')]
            expect([firstFrame.ops[0].row.id, secondFrame.ops[0].row.id]).toEqual([testId('n1'), testId('n2')])
            const settled = first.then(
                () => 'resolved',
                (error: FerrobaseError) => {
                    errors.push(error)
                    return 'rejected'
                }
            )
            socket(0).fireClose(1009)
            await expect(settled).resolves.toBe('rejected')
            expect(errors.map((error) => error.code)).toEqual(['frame_too_large'])
            vi.advanceTimersByTime(250)
            expect(count()).toBe(2)
            socket(1).fireOpen()
            socket(1).receive(ready())
            const again = socket(1).frames().filter((frame) => frame.t === 'write')
            expect(again).toHaveLength(1)
            expect(JSON.parse(socket(1).sent.at(-1) ?? '{}').ops[0].row.id).toBe(testId('n2'))
            socket(1).receive({ t: 'writeResult', id: again[0]?.id, ok: true, seq: 1 })
            socket(1).receive({ t: 'commit', seq: 1 })
            await expect(second).resolves.toBeUndefined()
        })

        it('the close code 1009 ends a sub that has no snapshot yet, and a sub that has one is sent again', () => {
            const { connection, socket, count } = openFake()
            const firstErrors: FerrobaseError[] = []
            let snapshots = 0
            connection.subscribe('notes/notes', { where: null }, { ...NOOP, onSnapshot: () => (snapshots += 1) })
            const answered = socket(0).frames().find((frame) => frame.t === 'sub')
            socket(0).receive({ t: 'snapshot', sub: answered?.id, rows: [], seq: 0 })
            connection.subscribe('notes/other', { where: null }, { ...NOOP, onError: (error) => firstErrors.push(error) })
            socket(0).fireClose(1009)
            expect(firstErrors.map((error) => error.code)).toEqual(['frame_too_large'])
            vi.advanceTimersByTime(250)
            expect(count()).toBe(2)
            socket(1).fireOpen()
            socket(1).receive(ready())
            const subs = socket(1).frames().filter((frame) => frame.t === 'sub')
            expect(subs).toHaveLength(1)
            expect(snapshots).toBe(1)
        })
    })
})
