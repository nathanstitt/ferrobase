// The client paces its `sub` and `write` frames by the rate that `ready.limits` tells, so that the server
// refuses none with `rate_limited`; and a `rate_limited` answer is transient: the frame goes out again
// after a wait, and the app gets no error (spec section 10). A fake socket and fake timers.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, FerrobaseError, RATE_RETRY_MS, type Row } from '../src/index.ts'
import { type FakeSocket, fakeSockets, LIMITS, ready } from './fake-socket.ts'

const insertOps = (id: string) => [{ op: 'insert' as const, collection: 'notes/notes', row: { id, title: 'x' } as Row }]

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
            userId: 'alice',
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
        expect(written).toEqual(Array.from({ length: 150 }, (_, index) => `n${index}`))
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
        socket(0).receive({ t: 'snapshot', sub: again?.id, rows: [{ id: 'n1', title: 'x' }], seq: 0 })
        expect(snapshots).toEqual([[{ id: 'n1', title: 'x' }]])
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
        const connection = connect({ url: 'ws://fake/ws', userId: 'alice', webSocketFactory: fakes.factory, maxWriteWaitMs: 5_000, now: () => Date.now() })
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
        const second = connection.write([{ op: 'update', collection: 'notes/notes', id: 'n1', set: { title: 'y' } }]).then(() => settled.push('second'))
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
        const second = connection.write([{ op: 'update', collection: 'notes/notes', id: 'n1', set: { title: 'y' } }])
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
