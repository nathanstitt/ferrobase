// The client's `call()` (protocol 8, 2d-1 spec sections 8.4 and 8.5). The first tests use a fake socket and fake timers:
// each answer, each close and each wait is made by the test, so no test sleeps. The last test runs against the real server.
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { CALL_WAIT_MS_MARGIN, type Connection, callWaitMs, connect, FerrobaseError } from '../src/index.ts'
import type { RpcFunction, RpcMap } from '../src/rpc.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready } from './fake-socket.ts'
import { connectAs, testId } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

// C6: the map that `ferrobase types` writes for a package, here made by hand from two functions.
type Rpc = RpcMap<{
    add: RpcFunction<'notes.add', { title: string }, { id: string }>
    count: RpcFunction<'notes.count', null, number>
}>

/** Never run: `tsc` checks each line, and each `@ts-expect-error` must be an error. */
export function typeChecks(connection: Connection<Rpc>): void {
    const added: Promise<{ id: string }> = connection.call('notes.add', { title: 'a' })
    const counted: Promise<number> = connection.call('notes.count', null)
    // @ts-expect-error the title is a string
    connection.call('notes.add', { title: 1 })
    // @ts-expect-error a name that no function has
    connection.call('notes.missing', null)
    // @ts-expect-error the result is not a string
    const wrong: Promise<string> = connection.call('notes.count', null)
    void [added, counted, wrong]
}

/** What a call settled with: `resolved` and the value, or the error. */
type Outcome = { resolved: unknown } | { error: FerrobaseError }

const settle = (call: Promise<unknown>): Promise<Outcome> =>
    call.then(
        (resolved) => ({ resolved }),
        (error: FerrobaseError) => ({ error })
    )

const isCall = (frame: { t?: unknown }) => frame.t === 'call'

describe('call() on a fake socket', () => {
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

    function openFake() {
        const fakes = fakeSockets()
        const connection = connect<Rpc>({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            now: () => Date.now(),
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        return { connection, socket, fakes }
    }

    /** A connection whose first socket is ready. `limits` replaces the limits of the test server. */
    function openReady(limits: object = LIMITS) {
        const opened = openFake()
        opened.socket(0).fireOpen()
        opened.socket(0).receive(ready(0, 'a'.repeat(32), false, limits))
        return opened
    }

    const callFrames = (socket: FakeSocket) => socket.frames().filter(isCall) as unknown as { t: string; id: string; name: string; args: unknown }[]

    it('call_resolves_with_the_value', async () => {
        const { connection, socket } = openReady()
        const settled = settle(connection.call('notes.add', { title: 'a' }))
        const [frame] = callFrames(socket(0))
        expect(frame).toMatchObject({ t: 'call', name: 'notes.add', args: { title: 'a' } })
        expect(frame?.id).toMatch(/^c/)
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: true, value: { id: 'x' }, seq: 3 })
        expect(await settled).toEqual({ resolved: { id: 'x' } })
        expect(reports).toEqual([])
    })

    it('each call has a new id, and an answer finds its own call', async () => {
        const { connection, socket } = openReady()
        const first = settle(connection.call('notes.count', null))
        const second = settle(connection.call('notes.count', null))
        const [one, two] = callFrames(socket(0))
        expect(one?.id).toBeDefined()
        expect(two?.id).toBeDefined()
        expect(one?.id).not.toBe(two?.id)
        // The answers come in the other order.
        socket(0).receive({ t: 'callResult', id: two?.id, ok: true, value: 2 })
        socket(0).receive({ t: 'callResult', id: one?.id, ok: true, value: 1 })
        expect(await first).toEqual({ resolved: 1 })
        expect(await second).toEqual({ resolved: 2 })
    })

    it('an_error_rejects_with_code_and_seq', async () => {
        const { connection, socket } = openReady()
        const settled = settle(connection.call('notes.add', { title: 'a' }))
        const [frame] = callFrames(socket(0))
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: false, error: { code: 'rejected', message: 'the note is locked', reason: 'locked', seq: 41 } })
        const outcome = await settled
        if (!('error' in outcome)) throw new Error('the call resolved')
        expect(outcome.error).toBeInstanceOf(FerrobaseError)
        expect(outcome.error).toMatchObject({ code: 'rejected', message: 'the note is locked', reason: 'locked', seq: 41 })
    })

    it('an error with no seq has no seq on the error object', async () => {
        const { connection, socket } = openReady()
        const settled = settle(connection.call('notes.count', null))
        const [frame] = callFrames(socket(0))
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: false, error: { code: 'unknown_function', message: 'no such function' } })
        const outcome = await settled
        if (!('error' in outcome)) throw new Error('the call resolved')
        expect(outcome.error.code).toBe('unknown_function')
        expect(outcome.error.seq).toBeUndefined()
    })

    it('an error frame with the id of the call rejects it with the code of the error', async () => {
        const { connection, socket } = openReady()
        const settled = settle(connection.call('notes.count', null))
        const [frame] = callFrames(socket(0))
        // The server refused the call before it ran it: the answer is an `error` frame, not a `callResult`.
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'slow down', id: frame?.id })
        const outcome = await settled
        if (!('error' in outcome)) throw new Error('the call resolved')
        expect(outcome.error).toMatchObject({ code: 'rate_limited', message: 'slow down' })
        // A later `callResult` of the same id is nothing.
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: true, value: 1 })
        expect(reports).toEqual([])
    })

    it('an error frame with another id leaves the call pending', async () => {
        const { connection, socket } = openReady()
        const settled = settle(connection.call('notes.count', null))
        const [frame] = callFrames(socket(0))
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'slow down', id: 'c999' })
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: true, value: 5 })
        expect(await settled).toEqual({ resolved: 5 })
    })

    it('a session_ended answer and the close 4003 reject the call with session_ended', async () => {
        const { connection, socket } = openReady()
        const settled = settle(connection.call('notes.count', null))
        const [frame] = callFrames(socket(0))
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: false, error: { code: 'session_ended', message: 'the session ended' } })
        socket(0).fireClose(4003)
        const outcome = await settled
        if (!('error' in outcome)) throw new Error('the call resolved')
        expect(outcome.error.code).toBe('session_ended')
    })

    it('no_socket_is_offline', async () => {
        const { connection, socket } = openFake()
        // A call that is not settled when the microtasks have run is queued: the test fails on this check, not on a time-out.
        const settledNow = async (call: Promise<unknown>): Promise<Outcome | 'pending'> => {
            let outcome: Outcome | 'pending' = 'pending'
            void settle(call).then((settled) => {
                outcome = settled
            })
            await vi.advanceTimersByTimeAsync(0)
            return outcome
        }
        // The socket is not open yet.
        expect(await settledNow(connection.call('notes.count', null))).toMatchObject({ error: { code: 'offline' } })
        socket(0).fireOpen()
        // The socket is open, with no `ready`.
        expect(await settledNow(connection.call('notes.count', null))).toMatchObject({ error: { code: 'offline' } })
        socket(0).receive(ready())
        // After the `ready`, the call goes out: the two calls before it left nothing in a queue.
        const settled = settle(connection.call('notes.count', null))
        const sent = callFrames(socket(0))
        expect(sent).toHaveLength(1)
        socket(0).receive({ t: 'callResult', id: sent[0]?.id, ok: true, value: 0 })
        expect(await settled).toEqual({ resolved: 0 })
    })

    it('a call after close() is offline', async () => {
        const { connection, socket } = openReady()
        connection.close()
        socket(0).fireClose(1000)
        expect(await settle(connection.call('notes.count', null))).toMatchObject({ error: { code: 'offline' } })
        expect(callFrames(socket(0))).toHaveLength(0)
    })

    it('a_call_that_waits_past_call_wait_ms_rejects (not sent: offline)', async () => {
        // A rate of 0 and a burst of 2: the client's copy of the bucket holds one token, `hello` takes it, and no token comes.
        const { connection, socket } = openReady({ ...LIMITS, ratePerSecond: 0, rateBurst: 2 })
        const wait = callWaitMs(LIMITS)
        expect(wait).toBe(LIMITS.callLimitMs + CALL_WAIT_MS_MARGIN)
        const settled = settle(connection.call('notes.count', null))
        let done = false
        void settled.then(() => {
            done = true
        })
        await vi.advanceTimersByTimeAsync(wait - 1)
        expect(done).toBe(false)
        await vi.advanceTimersByTimeAsync(1)
        expect(await settled).toMatchObject({ error: { code: 'offline' } })
        expect(callFrames(socket(0))).toHaveLength(0)
    })

    it('a_call_that_waits_past_call_wait_ms_rejects (sent: unknown_outcome)', async () => {
        const { connection, socket } = openReady()
        const wait = callWaitMs(LIMITS)
        const settled = settle(connection.call('notes.count', null))
        const [frame] = callFrames(socket(0))
        expect(frame).toBeDefined()
        let done = false
        void settled.then(() => {
            done = true
        })
        await vi.advanceTimersByTimeAsync(wait - 1)
        expect(done).toBe(false)
        await vi.advanceTimersByTimeAsync(1)
        expect(await settled).toMatchObject({ error: { code: 'unknown_outcome' } })
        // The answer that comes too late is nothing.
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: true, value: 1 })
        expect(reports).toEqual([])
    })

    it('the wait of a call follows the call limit of the last ready', async () => {
        const { connection, socket } = openReady({ ...LIMITS, callLimitMs: 2_000 })
        const settled = settle(connection.call('notes.count', null))
        expect(callFrames(socket(0))).toHaveLength(1)
        await vi.advanceTimersByTimeAsync(2_000 + CALL_WAIT_MS_MARGIN)
        expect(await settled).toMatchObject({ error: { code: 'unknown_outcome' } })
    })

    it('a call that the server answers before the wait resolves, and its timer is gone', async () => {
        const { connection, socket } = openReady()
        const settled = settle(connection.call('notes.count', null))
        const [frame] = callFrames(socket(0))
        await vi.advanceTimersByTimeAsync(callWaitMs(LIMITS) - 1)
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: true, value: 7 })
        expect(await settled).toEqual({ resolved: 7 })
        // The wait passes: the settled call does not settle again, and nothing is reported.
        await vi.advanceTimersByTimeAsync(10)
        expect(reports).toEqual([])
    })

    it('a_close_before_the_answer_is_unknown_outcome', async () => {
        const { connection, socket, fakes } = openReady()
        const settled = settle(connection.call('notes.add', { title: 'a' }))
        expect(callFrames(socket(0))).toHaveLength(1)
        socket(0).fireClose(1006)
        expect(await settled).toMatchObject({ error: { code: 'unknown_outcome' } })
        // The connection opens a new socket; the call is not sent on it.
        await vi.advanceTimersByTimeAsync(30_000)
        expect(fakes.sockets).toHaveLength(2)
        socket(1).fireOpen()
        socket(1).receive(ready(0, 'b'.repeat(32), false, LIMITS))
        expect(socket(1).frames().map((frame) => frame.t)).toEqual(['hello'])
        // The old answer on the new socket is nothing.
        socket(1).receive({ t: 'callResult', id: callFrames(socket(0))[0]?.id, ok: true, value: { id: 'x' } })
        expect(reports).toEqual([])
    })

    it('a close before a call went out is offline, and the call is not sent on the next socket', async () => {
        const { connection, socket, fakes } = openReady({ ...LIMITS, ratePerSecond: 0, rateBurst: 2 })
        const settled = settle(connection.call('notes.count', null))
        expect(callFrames(socket(0))).toHaveLength(0)
        socket(0).fireClose(1006)
        expect(await settled).toMatchObject({ error: { code: 'offline' } })
        await vi.advanceTimersByTimeAsync(30_000)
        expect(fakes.sockets).toHaveLength(2)
        socket(1).fireOpen()
        socket(1).receive(ready(0, 'b'.repeat(32), false, LIMITS))
        expect(callFrames(socket(1))).toHaveLength(0)
    })

    it('a call with a frame over the limit of the server is not sent', async () => {
        const { connection, socket } = openReady({ ...LIMITS, maxFrameBytes: 1_000 })
        const big = await settle(connection.call('notes.add', { title: 'x'.repeat(2_000) }))
        expect(big).toMatchObject({ error: { code: 'frame_too_large' } })
        expect(callFrames(socket(0))).toHaveLength(0)
        // A call that fits goes out.
        const small = settle(connection.call('notes.add', { title: 'x' }))
        const [frame] = callFrames(socket(0))
        socket(0).receive({ t: 'callResult', id: frame?.id, ok: true, value: { id: 'y' } })
        expect(await small).toEqual({ resolved: { id: 'y' } })
    })

    it('close() rejects a call that has no answer', async () => {
        const { connection, socket } = openReady()
        const settled = settle(connection.call('notes.count', null))
        expect(callFrames(socket(0))).toHaveLength(1)
        connection.close()
        socket(0).fireClose(1000)
        expect(await settled).toMatchObject({ error: { code: 'unknown_outcome' } })
    })
})

describe('call() against the real server', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeAll(async () => {
        server = await startServer()
    })

    afterAll(async () => {
        await server.stop()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    it('a_call_write_is_in_the_live_query_before_call_resolves', async () => {
        const connection = connectAs(server, testId('alice')) as Connection<Rpc>
        connections.push(connection)
        const titles = new Map<string, string>()
        const snapshot = new Promise<void>((resolve, reject) => {
            connection.subscribe(
                'notes/notes',
                { where: null },
                {
                    onSnapshot: (rows) => {
                        for (const row of rows) titles.set(String(row.id), String(row.title))
                        resolve()
                    },
                    onDelta: () => {},
                    onInsert: (row) => {
                        titles.set(String(row.id), String(row.title))
                    },
                    onUpdate: () => {},
                    onDelete: () => {},
                    onError: reject,
                }
            )
        })
        await snapshot
        const { id } = await connection.call('notes.add', { title: 'from a call' })
        // Read at once: the server held the answer until its commit went out on the stream.
        expect(titles.get(id)).toBe('from a call')
    })
})
