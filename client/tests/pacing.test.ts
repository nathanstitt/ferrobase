// The client paces its `sub` and `write` frames by the rate that `ready.limits` tells, so that the server
// refuses none with `rate_limited`; and a `rate_limited` answer is transient: the frame goes out again
// after a wait, and the app gets no error (spec section 10). A fake socket and fake timers.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, FerrobaseError, RATE_RETRY_MS, type Row } from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

// An insert of the note named `name`: its id is `testId(name)`.
const insertOps = (name: string) => [{ op: 'insert' as const, collection: 'notes/notes', row: { id: testId(name), title: 'x' } as Row }]

// The frames that take a token of the server's bucket after `hello`: everything but `unsub` and `ping`.
const costs = (frame: { t: string }) => frame.t !== 'unsub' && frame.t !== 'ping'

// The server's token bucket (rate and burst of `ready.limits`, full at the socket's open), replayed over
// the times at which the client sent each frame: the index of the first frame that it would refuse, or null.
function firstRefused(socket: FakeSocket, openedAt: number, rate: number, burst: number): number | null {
    let tokens = burst
    let last = openedAt
    const frames = socket.frames()
    for (let index = 0; index < frames.length; index += 1) {
        const frame = frames[index]
        const at = socket.sentAt[index] ?? last
        tokens = Math.min(burst, tokens + ((at - last) * rate) / 1000)
        last = at
        if (frame && costs(frame)) {
            if (tokens < 1) {
                return index
            }
            tokens -= 1
        }
    }
    return null
}

describe('pacing and rate_limited', () => {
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
        return { connection, socket }
    }

    const NOOP = { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {} }

    it('the token frame takes a token of the bucket, as the other frames do', async () => {
        const { connection, socket } = openFake()
        const openedAt = Date.now()
        socket(0).fireOpen()
        socket(0).receive(ready(0, 'a'.repeat(32), false, { ...LIMITS, ratePerSecond: 1, rateBurst: 5 }))
        // The client's copy of the bucket holds 4 (the margin); `hello` took one, and these 3 subscriptions take the rest.
        for (let index = 0; index < 3; index += 1) {
            connection.subscribe('notes/notes', { where: { eq: [{ field: 'title' }, { value: `t${index}` }] } }, NOOP)
        }
        const asked = connection.requestToken?.()
        if (asked === undefined) throw new Error('a connection has requestToken')
        const isToken = (frame: { t?: unknown }) => frame.t === 'token'
        expect(socket(0).frames().filter(isToken)).toHaveLength(0)
        vi.advanceTimersByTime(10_000)
        const frame = await socket(0).sentFrame(isToken)
        expect(firstRefused(socket(0), openedAt, 1, 5)).toBeNull()
        socket(0).receive({ t: 'token', id: frame.id, token: 'next', expiresAt: 1 })
        await expect(asked).resolves.toEqual({ token: 'next', expiresAt: 1 })
    })

    it('a phone back online with 60 subscriptions and 150 writes: the server refuses none, the order is kept, and every write resolves', async () => {
        const { connection, socket } = openFake()
        const openedAt = Date.now()
        socket(0).fireOpen()
        // Made while the socket waits for its ready.
        for (let index = 0; index < 60; index += 1) {
            connection.subscribe('notes/notes', { where: { eq: [{ field: 'title' }, { value: `t${index}` }] } }, NOOP)
        }
        const outcomes: string[] = []
        const writes = Array.from({ length: 150 }, (_, index) =>
            connection.write(insertOps(`n${index}`)).then(
                () => outcomes.push('ok'),
                (error: FerrobaseError) => outcomes.push(error.code)
            )
        )
        socket(0).receive(ready(0, 'a'.repeat(32), false, LIMITS))
        // Not all at once: the burst of 200 holds hello and fewer than 210 frames.
        expect(socket(0).frames().length).toBeLessThan(211)
        vi.advanceTimersByTime(10_000)
        const frames = socket(0).frames()
        expect(frames.length).toBe(211)
        expect(firstRefused(socket(0), openedAt, LIMITS.ratePerSecond, LIMITS.rateBurst)).toBeNull()
        // The order: hello, the 60 subs in the order of the app, then the 150 writes in the order of the app.
        expect(frames[0]?.t).toBe('hello')
        expect(frames.slice(1, 61).every((frame) => frame.t === 'sub')).toBe(true)
        const written = frames.slice(61).map((frame) => (frame as unknown as { ops: { row: Row }[] }).ops[0]?.row.id)
        expect(written).toEqual(Array.from({ length: 150 }, (_, index) => testId(`n${index}`)))
        // The server answers every write.
        frames.slice(61).forEach((frame, index) => socket(0).receive({ t: 'writeResult', id: frame.id, ok: true, seq: index + 1 }))
        socket(0).receive({ t: 'commit', seq: 150 })
        await Promise.all(writes)
        expect(outcomes).toEqual(Array.from({ length: 150 }, () => 'ok'))
        expect(reports).toEqual([])
    })

    it('a write refused with rate_limited is sent again with the same key after a wait, and resolves', async () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready())
        let outcome = 'pending'
        const result = connection.write(insertOps('n1')).then(
            () => (outcome = 'resolved'),
            (error: FerrobaseError) => (outcome = error.code)
        )
        const first = socket(0).frames().at(-1) as unknown as { t: string; id: string; key: string }
        expect(first.t).toBe('write')
        socket(0).receive({ t: 'writeResult', id: first.id, ok: false, error: { code: 'rate_limited', message: 'slow down' } })
        await Promise.resolve()
        expect(outcome).toBe('pending')
        vi.advanceTimersByTime(RATE_RETRY_MS - 1)
        expect(socket(0).frames().filter((frame) => frame.t === 'write').length).toBe(1)
        vi.advanceTimersByTime(1)
        const again = socket(0).frames().at(-1) as unknown as { t: string; id: string; key: string }
        expect([again.t, again.key]).toEqual(['write', first.key])
        socket(0).receive({ t: 'writeResult', id: again.id, ok: true, seq: 1 })
        socket(0).receive({ t: 'commit', seq: 1 })
        await result
        expect(outcome).toBe('resolved')
        expect(reports).toEqual([])
    })

    it('a sub refused with rate_limited is sent again after a wait, and its load resolves', () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready())
        const snapshots: Row[][] = []
        const errors: FerrobaseError[] = []
        connection.subscribe('notes/notes', { where: null }, { ...NOOP, onSnapshot: (rows) => snapshots.push(rows), onError: (error) => errors.push(error) })
        const first = socket(0).frames().at(-1)
        expect(first?.t).toBe('sub')
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'slow down', id: first?.id })
        vi.advanceTimersByTime(RATE_RETRY_MS)
        const again = socket(0).frames().at(-1)
        expect(again?.t).toBe('sub')
        expect(again?.id).not.toBe(first?.id)
        socket(0).receive({ t: 'snapshot', sub: again?.id, rows: [{ id: testId('n1'), title: 'x' }], seq: 0 })
        expect(snapshots).toEqual([[{ id: testId('n1'), title: 'x' }]])
        expect(errors).toEqual([])
        expect(reports).toEqual([])
    })

    it('a subscription ended while its sub waits in the send queue sends neither the sub nor an unsub', () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready(0, 'a'.repeat(32), false, { ...LIMITS, ratePerSecond: 1, rateBurst: 3 }))
        const stops = Array.from({ length: 5 }, () => connection.subscribe('notes/notes', { where: null }, NOOP))
        const sentBefore = socket(0).frames().length
        stops[4]?.()
        vi.advanceTimersByTime(60_000)
        const frames = socket(0).frames()
        expect(frames.filter((frame) => frame.t === 'sub').length).toBe(4)
        expect(frames.filter((frame) => frame.t === 'unsub').length).toBe(0)
        expect(frames.length).toBeGreaterThan(sentBefore)
    })

    it('a write that waits in the send queue while the socket is open until its wait limit passes rejects with rate_limited and is never sent', async () => {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, maxWriteWaitMs: 5_000, now: () => Date.now() })
        connections.push(connection)
        const socket = fakes.sockets[0] as FakeSocket
        socket.fireOpen()
        // A rate of 0: after the burst, nothing more goes out.
        socket.receive(ready(0, 'a'.repeat(32), false, { ...LIMITS, ratePerSecond: 0, rateBurst: 3 }))
        const first = connection.write(insertOps('n1'))
        const second = connection.write(insertOps('n2'))
        vi.advanceTimersByTime(5_000)
        await expect(second).rejects.toMatchObject({ code: 'rate_limited' })
        await expect(first).rejects.toMatchObject({ code: 'unknown_outcome' })
        expect(socket.frames().filter((frame) => frame.t === 'write').length).toBe(1)
    })

    it('a write made while an earlier write waits to be sent again goes out after it: the server gets them in the order of the app', async () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready())
        const settled: string[] = []
        const first = connection.write(insertOps('n1')).then(() => settled.push('first'))
        const refused = socket(0).frames().at(-1) as unknown as { id: string; key: string }
        socket(0).receive({ t: 'writeResult', id: refused.id, ok: false, error: { code: 'rate_limited', message: 'slow down' } })
        const second = connection.write([{ op: 'update', collection: 'notes/notes', id: testId('n1'), set: { title: 'y' } }]).then(() => settled.push('second'))
        // The later write waits behind the refused one; a sub is not held back.
        connection.subscribe('notes/notes', { where: null }, NOOP)
        expect(socket(0).frames().filter((frame) => frame.t === 'write')).toHaveLength(1)
        expect(socket(0).frames().at(-1)?.t).toBe('sub')
        vi.advanceTimersByTime(RATE_RETRY_MS)
        const written = socket(0).frames().filter((frame) => frame.t === 'write') as unknown as { id: string; key: string }[]
        expect(written.map((frame) => frame.key)).toEqual([refused.key, refused.key, written[2]?.key])
        expect(written[2]?.key).not.toBe(refused.key)
        socket(0).receive({ t: 'writeResult', id: written[1]?.id, ok: true, seq: 1 })
        socket(0).receive({ t: 'writeResult', id: written[2]?.id, ok: true, seq: 2 })
        socket(0).receive({ t: 'commit', seq: 2 })
        await Promise.all([first, second])
        expect(settled).toEqual(['first', 'second'])
    })

    it('a refused write whose later write the server applied already is not sent again: it rejects with rate_limited', async () => {
        const { connection, socket } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready())
        const first = connection.write(insertOps('n1'))
        const second = connection.write([{ op: 'update', collection: 'notes/notes', id: testId('n1'), set: { title: 'y' } }])
        const [one, two] = socket(0).frames().filter((frame) => frame.t === 'write') as unknown as { id: string; key: string }[]
        socket(0).receive({ t: 'writeResult', id: one?.id, ok: false, error: { code: 'rate_limited', message: 'slow down' } })
        socket(0).receive({ t: 'writeResult', id: two?.id, ok: true, seq: 1 })
        socket(0).receive({ t: 'commit', seq: 1 })
        await second
        await expect(first).rejects.toMatchObject({ code: 'rate_limited' })
        vi.advanceTimersByTime(10 * RATE_RETRY_MS)
        expect(socket(0).frames().filter((frame) => frame.t === 'write')).toHaveLength(2)
    })
})

// The write-order invariant: the client never has a write on the wire, or sends one, while an earlier write
// (by creation order) is unanswered or waits to be sent again; a refused write that a later write overtook
// rejects with rate_limited and is never applied.
describe('write order under rate_limited refusals', () => {
    const connections: Connection[] = []

    beforeEach(() => {
        vi.useFakeTimers()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    function openReady(limits: object = LIMITS) {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, random: () => 0.5, now: () => Date.now(), onProtocolError: () => {} })
        connections.push(connection)
        const socket = fakes.sockets[0] as FakeSocket
        socket.fireOpen()
        socket.receive(ready(0, 'a'.repeat(32), false, limits))
        return { connection, socket }
    }

    const setTitle = (title: string) => [{ op: 'update' as const, collection: 'notes/notes', id: testId('n1'), set: { title } }]
    const writeFrames = (socket: FakeSocket) => socket.frames().filter((frame) => frame.t === 'write') as unknown as { id: string; key: string }[]
    const outcome = (promise: Promise<void>) => promise.then(() => 'ok', (error: FerrobaseError) => error.code)

    it('(a) W1 refused while a sub waits on the server and W2 is queued there: W1 is not sent again before W2 is answered, and rejects when W2 is applied', async () => {
        const { connection, socket } = openReady()
        const w1 = outcome(connection.write(setTitle('x')))
        connection.subscribe('notes/notes', { where: { eq: [{ field: 'title' }, { value: 'X' }] } }, { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {} })
        const w2 = outcome(connection.write(setTitle('y')))
        expect(socket.frames().map((frame) => frame.t).slice(1)).toEqual(['write', 'sub', 'write'])
        const [one, two] = writeFrames(socket)
        socket.receive({ t: 'writeResult', id: one?.id, ok: false, error: { code: 'rate_limited', message: 'slow down' } })
        // The sub waits for a permit for more than 1 s on the server; W2 waits behind it there.
        vi.advanceTimersByTime(3 * RATE_RETRY_MS)
        expect(writeFrames(socket)).toHaveLength(2)
        socket.receive({ t: 'writeResult', id: two?.id, ok: true, seq: 1 })
        socket.receive({ t: 'commit', seq: 1 })
        expect(await w2).toBe('ok')
        expect(await w1).toBe('rate_limited')
        vi.advanceTimersByTime(3 * RATE_RETRY_MS)
        expect(writeFrames(socket).map((frame) => frame.key)).toEqual([one?.key, two?.key])
    })

    it('(b) W1 and W2 both refused, W1 waits for a token when its retry fires: W1 goes out again before W2', async () => {
        // A burst of 4 gives the client 3 tokens, one for hello: W1 and W2 take the other two, and the next
        // token comes 1.25 s later, after both retries have fired.
        const { connection, socket } = openReady({ ...LIMITS, ratePerSecond: 1, rateBurst: 4 })
        const w1 = outcome(connection.write(setTitle('x')))
        const w2 = outcome(connection.write(setTitle('y')))
        const [one, two] = writeFrames(socket)
        socket.receive({ t: 'writeResult', id: one?.id, ok: false, error: { code: 'rate_limited', message: 'slow down' } })
        socket.receive({ t: 'writeResult', id: two?.id, ok: false, error: { code: 'rate_limited', message: 'slow down' } })
        vi.advanceTimersByTime(5_000)
        const sent = writeFrames(socket)
        expect(sent.map((frame) => frame.key)).toEqual([one?.key, two?.key, one?.key, two?.key])
        socket.receive({ t: 'writeResult', id: sent[2]?.id, ok: true, seq: 1 })
        socket.receive({ t: 'writeResult', id: sent[3]?.id, ok: true, seq: 2 })
        socket.receive({ t: 'commit', seq: 2 })
        expect([await w1, await w2]).toEqual(['ok', 'ok'])
    })

    // A small seeded generator (mulberry32), so that each sequence is the same on every run.
    function generator(seed: number): () => number {
        let state = seed >>> 0
        return () => {
            state = (state + 0x6d2b79f5) >>> 0
            let t = state
            t = Math.imul(t ^ (t >>> 15), t | 1)
            t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
            return ((t ^ (t >>> 14)) >>> 0) / 4294967296
        }
    }

    it('random writes to one row with random rate_limited and ok answers and timer firings: every write that resolves was applied in creation order, and a rejected one never', async () => {
        for (let seed = 1; seed <= 250; seed += 1) {
            const random = generator(seed)
            const { connection, socket } = openReady({ ...LIMITS, ratePerSecond: 1 + Math.floor(random() * 20), rateBurst: 3 + Math.floor(random() * 6) })
            const made: Promise<string>[] = []
            // The writes that settled (an `outcome` never rejects): the end below runs until each one did.
            let settled = 0
            // The fake server: it answers the frames in arrival order, applies a key once, and keeps the order.
            const applied: string[] = []
            const stored = new Map<string, number>()
            let answered = 0
            let seq = 0
            const serve = (refuse: boolean) => {
                const frames = socket.frames()
                const writes = frames.filter((frame) => frame.t === 'write') as unknown as { id: string; key: string }[]
                const frame = writes[answered]
                if (!frame) return
                answered += 1
                const known = stored.get(frame.key)
                if (known !== undefined) {
                    socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: known })
                } else if (refuse) {
                    socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code: 'rate_limited', message: 'slow down' } })
                } else {
                    seq += 1
                    stored.set(frame.key, seq)
                    applied.push(frame.key)
                    socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq })
                    socket.receive({ t: 'commit', seq })
                }
            }
            for (let step = 0; step < 40; step += 1) {
                const choice = random()
                if (choice < 0.3 && made.length < 12) {
                    const result = outcome(connection.write(setTitle(`t${made.length}`)))
                    void result.then(() => {
                        settled += 1
                    })
                    made.push(result)
                } else if (choice < 0.55) {
                    serve(true)
                } else if (choice < 0.8) {
                    serve(false)
                } else {
                    vi.advanceTimersByTime(Math.floor(random() * 1500))
                }
            }
            // The end: the server accepts everything, and time passes until every write settled and the server answered every
            // write frame that the client sent. A write can settle (reject) while a frame of it is still on the wire: that
            // frame must reach the server too, else a rejected write that the server applies would pass. The async advance
            // runs the callbacks of the settled writes, so that the loop ends after a few rounds, not all 200.
            for (let round = 0; round < 200 && (settled < made.length || answered < writeFrames(socket).length); round += 1) {
                serve(false)
                await vi.advanceTimersByTimeAsync(1500)
            }
            vi.advanceTimersByTime(120_000)
            const results = await Promise.all(made)
            // Each write sets the title `t<its creation number>`: a frame's title names its write.
            const writeOf = new Map<string, number>()
            for (const frame of socket.frames().filter((frame) => frame.t === 'write') as unknown as { key: string; ops: { set: { title: string } }[] }[]) {
                writeOf.set(frame.key, Number(frame.ops[0]?.set.title.slice(1)))
            }
            const order = applied.map((key) => writeOf.get(key) ?? -1)
            expect(order, `seed ${seed}: the order of the applied writes`).toEqual([...order].sort((a, b) => a - b))
            const appliedWrites = new Set(order)
            results.forEach((result, index) => {
                expect(appliedWrites.has(index), `seed ${seed} write ${index} (${result})`).toBe(result === 'ok')
            })
            connection.close()
        }
    })
})
