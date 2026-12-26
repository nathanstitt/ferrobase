// The client's `watch()` (change signals, protocol 9): a fake socket and fake timers, so each frame, close and wait is made by
// the test.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, type FerrobaseError, RATE_RETRY_MS, RECONNECT_DELAYS_MS } from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready } from './fake-socket.ts'

type Frame = { t: string; id?: string; collections?: string[]; protocol?: number }

const framesOf = (socket: FakeSocket, t: string): Frame[] => (socket.frames() as Frame[]).filter((frame) => frame.t === t)

const REFUSED = { collection: 'crm/contacts', code: 'not_allowed', message: 'the collection has no read rule' }

describe('watch() on a fake socket', () => {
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

    function openReady() {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            now: () => Date.now(),
        })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        socket(0).fireOpen()
        socket(0).receive(ready(0, 'a'.repeat(32), false, LIMITS))
        return { connection, socket }
    }

    async function reconnect(socket: (index: number) => FakeSocket, index: number) {
        socket(index - 1).fireClose(1006)
        await vi.advanceTimersByTimeAsync(Math.ceil((RECONNECT_DELAYS_MS[0] ?? 0) * 1.2) + 1)
        socket(index).fireOpen()
        socket(index).receive(ready(0, 'a'.repeat(32), true, LIMITS))
    }

    /** What the handlers of a watch got. */
    function recorder() {
        const changes: string[][] = []
        const refusals: unknown[] = []
        const errors: string[] = []
        return {
            changes,
            refusals,
            errors,
            handlers: {
                onChange: (collections: string[]) => changes.push(collections),
                onRefused: (refused: unknown) => refusals.push(refused),
                onError: (error: FerrobaseError) => errors.push(error.code),
            },
        }
    }

    const watchId = (socket: FakeSocket, index = 0): string => framesOf(socket, 'watch')[index]?.id ?? ''

    it('a changed frame calls onChange with its names', () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        connection.watch(['reports/reports', 'crm/contacts'], seen.handlers)
        expect(framesOf(socket(0), 'watch')).toEqual([{ t: 'watch', id: expect.any(String), collections: ['reports/reports', 'crm/contacts'] }])
        const id = watchId(socket(0))
        socket(0).receive({ t: 'watching', id, refused: [] })
        // The first answer is not a change.
        expect(seen.changes).toEqual([])
        socket(0).receive({ t: 'changed', id, collections: ['crm/contacts'] })
        expect(seen.changes).toEqual([['crm/contacts']])
        expect(seen.refusals).toEqual([])
        expect(seen.errors).toEqual([])
    })

    it('refused names go to onRefused and the rest stay', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        connection.watch(['reports/reports', 'crm/contacts'], seen.handlers)
        const id = watchId(socket(0))
        socket(0).receive({ t: 'watching', id, refused: [REFUSED] })
        expect(seen.refusals).toEqual([[REFUSED]])
        socket(0).receive({ t: 'changed', id, collections: ['reports/reports'] })
        expect(seen.changes).toEqual([['reports/reports']])
        // After a reconnect the refused name is not one of the changes.
        await reconnect(socket, 1)
        socket(1).receive({ t: 'watching', id: watchId(socket(1)), refused: [REFUSED] })
        expect(seen.changes).toEqual([['reports/reports'], ['reports/reports']])
        expect(seen.refusals).toEqual([[REFUSED], [REFUSED]])
        expect(seen.errors).toEqual([])
    })

    it('a reconnect sends watch again with a new id and calls onChange with all accepted names once', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        connection.watch(['reports/reports', 'crm/contacts', 'reports/reports'], seen.handlers)
        const first = watchId(socket(0))
        socket(0).receive({ t: 'watching', id: first, refused: [] })
        await reconnect(socket, 1)
        expect(framesOf(socket(1), 'watch')).toHaveLength(1)
        const second = watchId(socket(1))
        expect(second).not.toBe(first)
        expect(seen.changes).toEqual([])
        // A late frame of the old id is nothing.
        socket(1).receive({ t: 'changed', id: first, collections: ['crm/contacts'] })
        socket(1).receive({ t: 'watching', id: second, refused: [] })
        socket(1).receive({ t: 'watching', id: second, refused: [] })
        expect(seen.changes).toEqual([['reports/reports', 'crm/contacts']])
    })

    it('the result sends unwatch and no handler runs after it', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        const stop = connection.watch(['reports/reports'], seen.handlers)
        const id = watchId(socket(0))
        socket(0).receive({ t: 'watching', id, refused: [] })
        stop()
        stop()
        expect(framesOf(socket(0), 'unwatch')).toEqual([{ t: 'unwatch', id }])
        socket(0).receive({ t: 'changed', id, collections: ['reports/reports'] })
        socket(0).receive({ t: 'error', id, code: 'invalid_message', message: 'late' })
        await reconnect(socket, 1)
        expect(framesOf(socket(1), 'watch')).toEqual([])
        expect(seen.changes).toEqual([])
        expect(seen.errors).toEqual([])
    })

    it('a whole-watch error calls onError once and ends the handle', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        const stop = connection.watch(['reports/reports'], seen.handlers)
        const id = watchId(socket(0))
        socket(0).receive({ t: 'error', id, code: 'too_many_subscriptions', message: 'full' })
        socket(0).receive({ t: 'error', id, code: 'too_many_subscriptions', message: 'again' })
        socket(0).receive({ t: 'changed', id, collections: ['reports/reports'] })
        stop()
        expect(framesOf(socket(0), 'unwatch')).toEqual([])
        await reconnect(socket, 1)
        expect(framesOf(socket(1), 'watch')).toEqual([])
        expect(seen.errors).toEqual(['too_many_subscriptions'])
        expect(seen.changes).toEqual([])
        // The close of the connection ends a live watch with `closed`, and a later watch with `offline`.
        const open = recorder()
        connection.watch(['reports/reports'], open.handlers)
        connection.close()
        const after = recorder()
        connection.watch(['reports/reports'], after.handlers)
        await vi.advanceTimersByTimeAsync(0)
        expect(open.errors).toEqual(['closed'])
        expect(after.errors).toEqual(['offline'])
    })

    it('a watch made while the socket is down calls onChange with all accepted names once at its watching', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        socket(0).fireClose(1006)
        connection.watch(['reports/reports', 'crm/contacts'], seen.handlers)
        await vi.advanceTimersByTimeAsync(Math.ceil((RECONNECT_DELAYS_MS[0] ?? 0) * 1.2) + 1)
        socket(1).fireOpen()
        socket(1).receive(ready(0, 'a'.repeat(32), true, LIMITS))
        expect(seen.changes).toEqual([])
        const id = watchId(socket(1))
        socket(1).receive({ t: 'watching', id, refused: [REFUSED] })
        socket(1).receive({ t: 'watching', id, refused: [REFUSED] })
        expect(seen.changes).toEqual([['reports/reports']])
    })

    it('a watch stopped while its frame waits in the send queue sends nothing', async () => {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            now: () => Date.now(),
        })
        connections.push(connection)
        const socket = fakes.sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(ready(0, 'a'.repeat(32), false, { ...LIMITS, ratePerSecond: 1, rateBurst: 1 }))
        const seen = recorder()
        connection.watch(['reports/reports'], seen.handlers)
        const stop = connection.watch(['crm/contacts'], seen.handlers)
        // The twin of the check: the second frame still waits.
        expect(framesOf(socket, 'watch').map((frame) => frame.collections)).not.toContainEqual(['crm/contacts'])
        stop()
        await vi.advanceTimersByTimeAsync(10_000)
        expect(framesOf(socket, 'watch').map((frame) => frame.collections)).toEqual([['reports/reports']])
        expect(framesOf(socket, 'unwatch')).toEqual([])
    })

    it('a watch that the rate refuses goes again with a new id and then reports every name', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        connection.watch(['reports/reports'], seen.handlers)
        const first = watchId(socket(0))
        socket(0).receive({ t: 'error', id: first, code: 'rate_limited', message: 'slow down' })
        await vi.advanceTimersByTimeAsync(RATE_RETRY_MS + 1)
        expect(framesOf(socket(0), 'watch')).toHaveLength(2)
        const second = watchId(socket(0), 1)
        expect(second).not.toBe(first)
        socket(0).receive({ t: 'watching', id: second, refused: [] })
        socket(0).receive({ t: 'watching', id: second, refused: [] })
        expect(seen.errors).toEqual([])
        // A write during the wait of the rate had no signal.
        expect(seen.changes).toEqual([['reports/reports']])
    })

    it('protocol 9 in hello', () => {
        const { socket } = openReady()
        expect(socket(0).frames()[0]).toMatchObject({ t: 'hello', protocol: 9 })
    })
})
