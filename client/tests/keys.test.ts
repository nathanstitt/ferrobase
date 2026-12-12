// Key subscriptions in the connection (2b spec sections 8, 9, 11.2 and 12), on a fake socket: the test writes
// every server frame itself, so each order is exact. The caller of `subscribeKeys` (tests/key-caller.ts) owns a
// KeyLedger, as the collection of Task 9 will.
import { afterEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, type FerrobaseError, KEY_ADD_CHUNK, type KeyQuery, RATE_RETRY_MS, type Row, STORAGE_RETRY_ATTEMPTS } from '../src/index.ts'
import { keyCaller } from './key-caller.ts'
import { sendStateOf } from '../src/connection.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

const SESSION = 'c'.repeat(32)

// One frame that the client sent, with the fields of `sub` and `keys`.
interface Sent {
    t: string
    id?: string
    sub?: string
    collection?: string
    keys?: { field: string; values: string[] }
    n?: number
    add?: string[]
    remove?: string[]
    since?: number
    expand?: string[]
    where?: unknown
}

// The microtask turn of `change` ends: the changes of the tick go into frames.
const tick = () => Promise.resolve()

const ids = (...names: string[]) => names.map(testId)
const row = (name: string, extra: Row = {}): Row => ({ id: testId(name), name, _version: 1, ...extra })

describe('key subscriptions on a fake socket', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    function openFake(options: { limits?: object; keyLimits?: { values?: number; bytes?: number }; seq?: number } = {}) {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const reports: FerrobaseError[] = []
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            onProtocolError: (error) => reports.push(error),
            keyLimits: options.keyLimits,
        })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        socket(0).fireOpen()
        socket(0).receive(ready(options.seq ?? 10, SESSION, false, options.limits ?? LIMITS))
        return { connection, socket, reports }
    }

    // The frames after `hello`, from index `from` of the socket's frames after it.
    const sent = (socket: FakeSocket, from = 0) => (socket.frames() as Sent[]).filter((frame) => frame.t !== 'hello' && frame.t !== 'ping').slice(from)

    function reconnect(socket: (index: number) => FakeSocket, from: number, resumed: boolean, seq = 100) {
        socket(from).fireClose()
        vi.advanceTimersByTime(250)
        const next = socket(from + 1)
        next.fireOpen()
        next.receive(ready(seq, SESSION, resumed))
        return next
    }

    // A key subscription of `names`, answered by a snapshot at `seq`. Gives its wire id.
    async function answered(connection: Connection, socket: FakeSocket, names: string[], seq = 10, query?: KeyQuery) {
        const caller = keyCaller(connection, 'notes/authors', query)
        caller.need(names)
        await tick()
        const id = sent(socket).at(-1)?.id
        if (id === undefined) throw new Error('no sub')
        socket.receive({ t: 'snapshot', sub: id, rows: names.map((name) => row(name)), seq })
        return { ...caller, id }
    }

    it('the first change goes out as a sub with keys and no where; its snapshot gives onRows with its values and n, which the ledger makes live', async () => {
        const { connection, socket, reports } = openFake()
        const caller = keyCaller(connection)
        caller.need(['a'])
        caller.need(['b'])
        expect(sent(socket(0))).toEqual([])
        await tick()
        const [sub] = sent(socket(0))
        expect(sent(socket(0))).toEqual([{ t: 'sub', id: sub?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('a', 'b') } }])
        expect(caller.seen.sent).toEqual([{ values: ids('a', 'b'), n: 1 }])
        socket(0).receive({ t: 'snapshot', sub: sub?.id, rows: [row('a')], seq: 12 })
        expect(caller.seen.rows).toEqual([{ values: ids('a', 'b'), rows: [row('a')], full: true, seq: 12, n: 1 }])
        expect(caller.seen.answered).toEqual([ids('a', 'b')])
        expect([caller.ledger.isLive(testId('a')), caller.ledger.isLive(testId('b'))]).toEqual([true, true])
        expect(reports).toEqual([])
    })

    it('a sub with expand sends its paths; a sub carries at most KEY_ADD_CHUNK values and the rest follow in keys frames after it', async () => {
        const { connection, socket, reports } = openFake()
        const caller = keyCaller(connection, 'notes/comments', { field: 'note', expand: ['author'] })
        const names = Array.from({ length: 1201 }, (_, index) => `v${index}`)
        caller.need(names)
        await tick()
        const [sub, first, second, ...rest] = sent(socket(0))
        expect(KEY_ADD_CHUNK).toBe(500)
        expect(rest).toEqual([])
        expect(sub).toEqual({ t: 'sub', id: sub?.id, collection: 'notes/comments', keys: { field: 'note', values: ids(...names.slice(0, 500)) }, expand: ['author'] })
        expect(first).toEqual({ t: 'keys', sub: sub?.id, n: 2, add: ids(...names.slice(500, 1000)) })
        expect(second).toEqual({ t: 'keys', sub: sub?.id, n: 3, add: ids(...names.slice(1000)) })
        expect(caller.seen.sent.map((write) => [write.n, write.values.length])).toEqual([[1, 500], [2, 500], [3, 201]])
        expect(reports).toEqual([])
    })

    it('the changes of one tick go out together: one keys frame for each chunk of 500 added values, with the removed values in the first frame', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['a', 'b'])
        const names = Array.from({ length: 1001 }, (_, index) => `v${index}`)
        caller.need(names.slice(0, 600))
        caller.release(['a'])
        caller.need(names.slice(600))
        await tick()
        expect(sent(socket(0), 1)).toEqual([
            { t: 'keys', sub: caller.id, n: 2, add: ids(...names.slice(0, 500)), remove: ids('a') },
            { t: 'keys', sub: caller.id, n: 3, add: ids(...names.slice(500, 1000)) },
            { t: 'keys', sub: caller.id, n: 4, add: ids(...names.slice(1000)) },
        ])
        // A tick with only a removal: one frame with no add.
        caller.release(['b'])
        await tick()
        expect(sent(socket(0), 4)).toEqual([{ t: 'keys', sub: caller.id, n: 5, remove: ids('b') }])
        expect(reports).toEqual([])
    })

    it('a keys frame is never written before its sub: with no token both wait, and they leave in order as tokens come', async () => {
        // A burst of 2 gives a capacity of 1 token, and `hello` took it: each frame waits 25 ms for a token.
        const { connection, socket, reports } = openFake({ limits: { ...LIMITS, rateBurst: 2 } })
        const caller = keyCaller(connection)
        caller.need(['a'])
        await tick()
        caller.need(['b'])
        await tick()
        caller.need(['c'])
        await tick()
        expect(sent(socket(0))).toEqual([])
        vi.advanceTimersByTime(25)
        expect(sent(socket(0)).map((frame) => frame.t)).toEqual(['sub'])
        vi.advanceTimersByTime(25)
        vi.advanceTimersByTime(25)
        const [sub, b, c] = sent(socket(0))
        expect([b, c]).toEqual([
            { t: 'keys', sub: sub?.id, n: 2, add: ids('b') },
            { t: 'keys', sub: sub?.id, n: 3, add: ids('c') },
        ])
        expect(reports).toEqual([])
    })

    it('a value that a later tick takes out before its frame is written leaves that frame; a sub that loses every value is not sent', async () => {
        const { connection, socket, reports } = openFake({ limits: { ...LIMITS, rateBurst: 2 } })
        const caller = keyCaller(connection)
        caller.need(['a', 'b'])
        await tick()
        caller.release(['a'])
        await tick()
        vi.advanceTimersByTime(25)
        const [sub] = sent(socket(0))
        expect(sub).toEqual({ t: 'sub', id: sub?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('b') } })
        // A second key subscription whose only value goes before its sub is written: nothing is sent, also no unsub.
        const other = keyCaller(connection, 'notes/notes')
        other.need(['c'])
        await tick()
        other.release(['c'])
        await tick()
        vi.advanceTimersByTime(100)
        expect(sent(socket(0))).toEqual([sub])
        expect(reports).toEqual([])
    })

    it('a sub refused with rate_limited goes again after RATE_RETRY_MS with a new id and every value; the keys frames behind the old sub are void, and their errors are nothing', async () => {
        const { connection, socket, reports } = openFake()
        const caller = keyCaller(connection)
        caller.need(['a'])
        await tick()
        caller.need(['b'])
        await tick()
        const [old, keys] = sent(socket(0))
        expect(keys).toEqual({ t: 'keys', sub: old?.id, n: 2, add: ids('b') })
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'm', id: old?.id })
        // The server answers the keys of a sub that it did not take.
        socket(0).receive({ t: 'error', code: 'invalid_message', message: 'no key subscription', id: old?.id, n: 2 })
        caller.need(['c'])
        await tick()
        expect(sent(socket(0), 2)).toEqual([])
        vi.advanceTimersByTime(RATE_RETRY_MS)
        const [again, ...rest] = sent(socket(0), 2)
        expect(rest).toEqual([])
        expect(again).toEqual({ t: 'sub', id: again?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('a', 'b', 'c') } })
        expect(again?.id).not.toBe(old?.id)
        socket(0).receive({ t: 'snapshot', sub: again?.id, rows: [], seq: 11 })
        expect(caller.seen.rows.map((frame) => [frame.n, frame.values])).toEqual([[3, ids('a', 'b', 'c')]])
        expect(['a', 'b', 'c'].map((name) => caller.ledger.isLive(testId(name)))).toEqual([true, true, true])
        expect([caller.seen.keysErrors, caller.seen.errors, reports]).toEqual([[], [], []])
    })

    it('a sub refused with storage goes again after RATE_RETRY_MS with a new id and every value, as rate_limited does', async () => {
        const { connection, socket, reports } = openFake()
        const caller = keyCaller(connection)
        caller.need(['a'])
        await tick()
        const [old] = sent(socket(0))
        socket(0).receive({ t: 'error', code: 'storage', message: 'm', id: old?.id })
        expect(sent(socket(0), 1)).toEqual([])
        vi.advanceTimersByTime(RATE_RETRY_MS)
        const [again, ...rest] = sent(socket(0), 1)
        expect(rest).toEqual([])
        expect(again).toEqual({ t: 'sub', id: again?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('a') } })
        expect(again?.id).not.toBe(old?.id)
        socket(0).receive({ t: 'snapshot', sub: again?.id, rows: [], seq: 11 })
        expect(caller.ledger.isLive(testId('a'))).toBe(true)
        expect([caller.seen.keysErrors, caller.seen.errors, reports]).toEqual([[], [], []])
    })

    it('a keyed gives onRows its values, rows, deletes, full, seq, n and expanded', async () => {
        const { connection, socket } = openFake()
        const caller = await answered(connection, socket(0), ['x'])
        caller.need(['a'], () => 10)
        await tick()
        const expanded = [{ path: 'user', collection: 'core/users', rows: [{ id: testId('u'), _version: 1 }] }]
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 2, seq: 10, values: ids('a'), rows: [row('a')], deletes: ids('d'), full: false, expanded })
        expect(caller.seen.rows.at(-1)).toEqual({ values: ids('a'), rows: [row('a')], deletes: ids('d'), full: false, seq: 10, n: 2, expanded })
        expect(caller.ledger.isLive(testId('a'))).toBe(true)
    })

    it('add, remove and add again before the first answer: the old keyed is given with its old n and the ledger drops it; the last one makes the value live', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['x'])
        caller.need(['a'])
        await tick()
        caller.release(['a'])
        await tick()
        caller.need(['a'])
        await tick()
        expect(sent(socket(0), 1)).toEqual([
            { t: 'keys', sub: caller.id, n: 2, add: ids('a') },
            { t: 'keys', sub: caller.id, n: 3, remove: ids('a') },
            // The remove of frame 3 has no answer yet: the server may still hold the value, so it is removed again first.
            { t: 'keys', sub: caller.id, n: 4, add: ids('a'), remove: ids('a') },
        ])
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 2, seq: 10, values: ids('a'), rows: [row('a')], full: true })
        expect(caller.seen.answered.at(-1)).toEqual([])
        expect(caller.ledger.isLive(testId('a'))).toBe(false)
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 4, seq: 10, values: ids('a'), rows: [row('a')], full: true })
        expect(caller.seen.answered.at(-1)).toEqual(ids('a'))
        expect(caller.ledger.isLive(testId('a'))).toBe(true)
        // A keyed with an n that no frame had is given too: the caller decides.
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 99, seq: 10, values: ids('a'), rows: [], full: true })
        expect(caller.seen.rows.at(-1)?.n).toBe(99)
        expect(caller.seen.answered.at(-1)).toEqual([])
        expect(reports).toEqual([])
    })

    it('since: values with one since share a frame, values with no since have their own; only a number of a frame of this socket is sent', async () => {
        const { connection, socket, reports } = openFake({ seq: 10 })
        const caller = await answered(connection, socket(0), ['x'], 10)
        socket(0).receive({ t: 'commit', seq: 12 })
        const since: Record<string, number> = { [testId('a')]: 12, [testId('b')]: 12, [testId('c')]: 11, [testId('e')]: 5, [testId('f')]: 13 }
        caller.need(['a', 'c', 'd', 'b', 'e', 'f'], (value) => since[value])
        await tick()
        // 5 is older than this socket's ready (10) and 13 is newer than any of its frames: neither is sent.
        expect(sent(socket(0), 1)).toEqual([
            { t: 'keys', sub: caller.id, n: 2, add: ids('a', 'b'), since: 12 },
            { t: 'keys', sub: caller.id, n: 3, add: ids('c'), since: 11 },
            { t: 'keys', sub: caller.id, n: 4, add: ids('d', 'e', 'f') },
        ])
        // The first values of a new key subscription: its sub carries their since.
        const fresh = keyCaller(connection, 'notes/notes')
        fresh.need(['g'], () => 12)
        await tick()
        expect(sent(socket(0)).at(-1)).toMatchObject({ t: 'sub', keys: { field: 'id', values: ids('g') }, since: 12 })
        expect(reports).toEqual([])
    })

    it('since on a resumed socket: a number of an earlier socket is sent', async () => {
        const { connection, socket } = openFake({ seq: 10 })
        const caller = await answered(connection, socket(0), ['x'], 10)
        const second = reconnect(socket, 0, true, 50)
        second.receive({ t: 'delta', sub: sent(second)[0]?.id, since: 10, seq: 50, rows: [], deletes: [] })
        caller.need(['a'], () => 10)
        await tick()
        expect(sent(second).at(-1)).toMatchObject({ t: 'keys', add: ids('a'), since: 10 })
    })

    it('an error of a keys frame (invalid_keys, too_many_rows, forbidden) gives onKeysError the values of that frame; the subscription stays and later frames go', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['x'])
        for (const name of ['a', 'b', 'c']) {
            caller.need([name])
            await tick()
        }
        socket(0).receive({ t: 'error', code: 'invalid_keys', message: 'm', id: caller.id, n: 2 })
        socket(0).receive({ t: 'error', code: 'too_many_rows', message: 'm', id: caller.id, n: 3 })
        socket(0).receive({ t: 'error', code: 'forbidden', message: 'm', id: caller.id, n: 4 })
        expect(caller.seen.keysErrors).toEqual([
            { code: 'invalid_keys', values: ids('a') },
            { code: 'too_many_rows', values: ids('b') },
            { code: 'forbidden', values: ids('c') },
        ])
        expect(caller.seen.errors).toEqual([])
        caller.need(['d'])
        await tick()
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'keys', sub: caller.id, n: 5, add: ids('d') })
        expect(sent(socket(0)).filter((frame) => frame.t === 'unsub')).toEqual([])
        expect(reports).toEqual([])
    })

    it('the removed values of a refused frame are sent again, unless a later frame removed and added them again', async () => {
        const { connection, socket } = openFake()
        const caller = await answered(connection, socket(0), ['x', 'y', 'z'])
        caller.need(['a'])
        caller.release(['y', 'z'])
        await tick()
        caller.need(['z'])
        await tick()
        expect(sent(socket(0), 1)).toEqual([
            { t: 'keys', sub: caller.id, n: 2, add: ids('a'), remove: ids('y', 'z') },
            { t: 'keys', sub: caller.id, n: 3, add: ids('z'), remove: ids('z') },
        ])
        socket(0).receive({ t: 'error', code: 'invalid_keys', message: 'm', id: caller.id, n: 2 })
        expect(caller.seen.keysErrors).toEqual([{ code: 'invalid_keys', values: ids('a') }])
        await tick()
        expect(sent(socket(0), 3)).toEqual([{ t: 'keys', sub: caller.id, n: 4, remove: ids('y') }])
    })

    describe('storage is retried a bounded number of times (fix pass 2, F2)', () => {
        it(`a keys frame refused with storage goes again STORAGE_RETRY_ATTEMPTS (${STORAGE_RETRY_ATTEMPTS}) times, each wait twice the one before; then its values are refused for good`, async () => {
            const { connection, socket, reports } = openFake()
            const caller = await answered(connection, socket(0), ['x'])
            caller.need(['a', 'b'])
            await tick()
            let delay = RATE_RETRY_MS
            for (let attempt = 0; attempt < STORAGE_RETRY_ATTEMPTS; attempt += 1) {
                const frame = sent(socket(0)).at(-1)
                expect(frame?.add).toEqual(ids('a', 'b'))
                const count = sent(socket(0)).length
                socket(0).receive({ t: 'error', code: 'storage', message: 'm', id: caller.id, n: frame?.n })
                await tick()
                // Nothing goes before the wait ends.
                vi.advanceTimersByTime(delay - 1)
                await tick()
                expect(sent(socket(0)).length).toBe(count)
                vi.advanceTimersByTime(1)
                await tick()
                expect(sent(socket(0)).length).toBe(count + 1)
                delay *= 2
            }
            const last = sent(socket(0)).at(-1)
            const count = sent(socket(0)).length
            socket(0).receive({ t: 'error', code: 'storage', message: 'm', id: caller.id, n: last?.n })
            await tick()
            // No retry waits: no timer of the connection is armed, and nothing more was sent.
            expect(sendStateOf(connection).timers).toBe(0)
            expect(sent(socket(0)).length).toBe(count)
            expect(caller.seen.keysErrors).toEqual([{ code: 'storage', values: ids('a', 'b') }])
            expect([caller.seen.errors, reports]).toEqual([[], []])
        })

        it('a sub refused with storage goes again STORAGE_RETRY_ATTEMPTS times; then the values that it carried are refused for good, and the key subscription stays', async () => {
            const { connection, socket, reports } = openFake()
            const caller = keyCaller(connection)
            caller.need(['a'])
            await tick()
            let delay = RATE_RETRY_MS
            for (let attempt = 0; attempt < STORAGE_RETRY_ATTEMPTS; attempt += 1) {
                const sub = sent(socket(0)).at(-1)
                expect(sub?.keys?.values).toEqual(ids('a'))
                socket(0).receive({ t: 'error', code: 'storage', message: 'm', id: sub?.id })
                await tick()
                vi.advanceTimersByTime(delay)
                await tick()
                delay *= 2
            }
            const last = sent(socket(0)).at(-1)
            const count = sent(socket(0)).length
            socket(0).receive({ t: 'error', code: 'storage', message: 'm', id: last?.id })
            await tick()
            // No retry waits: no timer of the connection is armed, and nothing more was sent.
            expect(sendStateOf(connection).timers).toBe(0)
            expect(sent(socket(0)).length).toBe(count)
            expect(caller.seen.keysErrors).toEqual([{ code: 'storage', values: ids('a') }])
            expect([caller.seen.errors, reports]).toEqual([[], []])
            // The key subscription stays: a new value goes in a new sub.
            caller.need(['b'])
            await tick()
            expect(sent(socket(0)).at(-1)?.keys?.values).toEqual(ids('b'))
        })

        it('a keys frame that the server stopped goes out again, with the bound of storage', async () => {
            const { connection, socket, reports } = openFake()
            const caller = await answered(connection, socket(0), ['x'])
            caller.need(['a', 'b'])
            await tick()
            let delay = RATE_RETRY_MS
            for (let attempt = 0; attempt < STORAGE_RETRY_ATTEMPTS; attempt += 1) {
                const frame = sent(socket(0)).at(-1)
                expect(frame?.add).toEqual(ids('a', 'b'))
                const count = sent(socket(0)).length
                socket(0).receive({ t: 'error', code: 'server_busy', message: 'the server stopped this read; send it again', id: caller.id, n: frame?.n })
                await tick()
                expect(caller.seen.keysErrors).toEqual([])
                vi.advanceTimersByTime(delay - 1)
                await tick()
                expect(sent(socket(0)).length).toBe(count)
                vi.advanceTimersByTime(1)
                await tick()
                expect(sent(socket(0)).length).toBe(count + 1)
                delay *= 2
            }
            const last = sent(socket(0)).at(-1)
            const count = sent(socket(0)).length
            socket(0).receive({ t: 'error', code: 'server_busy', message: 'm', id: caller.id, n: last?.n })
            await tick()
            expect(sendStateOf(connection).timers).toBe(0)
            expect(sent(socket(0)).length).toBe(count)
            expect(caller.seen.keysErrors).toEqual([{ code: 'server_busy', values: ids('a', 'b') }])
            expect([caller.seen.errors, reports]).toEqual([[], []])
        })

        it('rate_limited has no bound: it heals', async () => {
            const { connection, socket } = openFake()
            const caller = await answered(connection, socket(0), ['x'])
            caller.need(['a'])
            await tick()
            for (let attempt = 0; attempt < STORAGE_RETRY_ATTEMPTS + 3; attempt += 1) {
                const frame = sent(socket(0)).at(-1)
                expect(frame?.add).toEqual(ids('a'))
                socket(0).receive({ t: 'error', code: 'rate_limited', message: 'm', id: caller.id, n: frame?.n })
                await tick()
                vi.advanceTimersByTime(RATE_RETRY_MS)
                await tick()
            }
            expect(caller.seen.keysErrors).toEqual([])
        })
    })

    it('rate_limited and storage of a keys frame send its values again after RATE_RETRY_MS with a new n; a value released meanwhile is not sent; the removes go again after rate_limited, not after storage', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['x', 'y'])
        caller.need(['a', 'b'])
        caller.release(['y'])
        await tick()
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'keys', sub: caller.id, n: 2, add: ids('a', 'b'), remove: ids('y') })
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'm', id: caller.id, n: 2 })
        caller.release(['b'])
        await tick()
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'keys', sub: caller.id, n: 3, remove: ids('b') })
        vi.advanceTimersByTime(RATE_RETRY_MS - 1)
        expect(sent(socket(0))).toHaveLength(3)
        vi.advanceTimersByTime(1)
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'keys', sub: caller.id, n: 4, add: ids('a'), remove: ids('y') })
        socket(0).receive({ t: 'error', code: 'storage', message: 'm', id: caller.id, n: 4 })
        vi.advanceTimersByTime(RATE_RETRY_MS)
        // After `storage` the server kept the remove (2b spec section 9.4).
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'keys', sub: caller.id, n: 5, add: ids('a') })
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 5, seq: 10, values: ids('a'), rows: [row('a')], full: true })
        expect(caller.ledger.isLive(testId('a'))).toBe(true)
        expect([caller.seen.keysErrors, caller.seen.errors, reports]).toEqual([[], [], []])
    })

    it('an error with the id of the key subscription and no n is about its sub: the subscription ends, onError, and no frame of it goes any more', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['x'])
        socket(0).receive({ t: 'error', code: 'forbidden', message: 'm', id: caller.id })
        expect(caller.seen.errors).toEqual(['forbidden'])
        // An established subscription that ends is also reported.
        expect(reports.map((error) => error.code)).toEqual(['forbidden'])
        caller.need(['a'])
        await tick()
        expect(sent(socket(0))).toHaveLength(1)
        expect(reconnect(socket, 0, true).frames().filter((frame) => frame.t === 'sub')).toEqual([])
    })

    it('a refused first sub ends the key subscription with onError, and is not reported', async () => {
        const { connection, socket, reports } = openFake()
        const caller = keyCaller(connection)
        caller.need(['a'])
        await tick()
        socket(0).receive({ t: 'error', code: 'invalid_keys', message: 'm', id: sent(socket(0))[0]?.id })
        expect(caller.seen.errors).toEqual(['invalid_keys'])
        expect(reports).toEqual([])
    })

    describe('too_many_rows with limit answer is about the rows of one answer (final review I3)', () => {
        it('a keys frame refused with too_many_rows goes again in halves, down to one value; only a single value that is refused reaches onKeysError', async () => {
            const { connection, socket, reports } = openFake()
            const caller = await answered(connection, socket(0), ['x'])
            caller.need(['a', 'b', 'c', 'd'], () => 10)
            await tick()
            expect(sent(socket(0), 1)).toEqual([{ t: 'keys', sub: caller.id, n: 2, add: ids('a', 'b', 'c', 'd'), since: 10 }])
            socket(0).receive({ t: 'error', code: 'too_many_rows', message: 'm', limit: 'answer', id: caller.id, n: 2 })
            await tick()
            expect(sent(socket(0), 2)).toEqual([
                { t: 'keys', sub: caller.id, n: 3, add: ids('a', 'b'), since: 10 },
                { t: 'keys', sub: caller.id, n: 4, add: ids('c', 'd'), since: 10 },
            ])
            socket(0).receive({ t: 'keyed', sub: caller.id, n: 3, seq: 11, values: ids('a', 'b'), rows: [row('a'), row('b')], deletes: [], full: false })
            socket(0).receive({ t: 'error', code: 'too_many_rows', message: 'm', limit: 'answer', id: caller.id, n: 4 })
            await tick()
            expect(sent(socket(0), 4)).toEqual([
                { t: 'keys', sub: caller.id, n: 5, add: ids('c'), since: 10 },
                { t: 'keys', sub: caller.id, n: 6, add: ids('d'), since: 10 },
            ])
            socket(0).receive({ t: 'keyed', sub: caller.id, n: 5, seq: 12, values: ids('c'), rows: [row('c')], deletes: [], full: false })
            socket(0).receive({ t: 'error', code: 'too_many_rows', message: 'm', limit: 'answer', id: caller.id, n: 6 })
            await tick()
            expect(caller.seen.keysErrors).toEqual([{ code: 'too_many_rows', limit: 'answer', values: ids('d') }])
            expect(['a', 'b', 'c', 'd'].map((name) => caller.ledger.isLive(testId(name)))).toEqual([true, true, true, false])
            expect(sent(socket(0), 6)).toEqual([])
            expect([caller.seen.errors, reports]).toEqual([[], []])
        })

        it("a part's sub refused with too_many_rows does not end the key subscription: it goes again with one value and the rest in keys frames; a single value that is refused reaches onKeysError, and the next sub takes the next value", async () => {
            const { connection, socket, reports } = openFake()
            const caller = keyCaller(connection)
            caller.need(['a', 'b', 'c'])
            await tick()
            const [first] = sent(socket(0))
            expect(first?.keys?.values).toEqual(ids('a', 'b', 'c'))
            socket(0).receive({ t: 'error', code: 'too_many_rows', message: 'm', limit: 'answer', id: first?.id })
            await tick()
            const [second, keys, ...rest] = sent(socket(0), 1)
            expect(rest).toEqual([])
            expect(second).toEqual({ t: 'sub', id: second?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('a') } })
            expect(keys).toEqual({ t: 'keys', sub: second?.id, n: 3, add: ids('b', 'c') })
            socket(0).receive({ t: 'error', code: 'too_many_rows', message: 'm', limit: 'answer', id: second?.id })
            // The keys frame behind the refused sub is void: its error is nothing.
            socket(0).receive({ t: 'error', code: 'invalid_message', message: 'm', id: second?.id, n: 3 })
            await tick()
            expect(caller.seen.keysErrors).toEqual([{ code: 'too_many_rows', limit: 'answer', values: ids('a') }])
            const [third, thirdKeys, ...more] = sent(socket(0), 3)
            expect(more).toEqual([])
            expect(third).toEqual({ t: 'sub', id: third?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('b') } })
            expect(thirdKeys).toEqual({ t: 'keys', sub: third?.id, n: 5, add: ids('c') })
            socket(0).receive({ t: 'snapshot', sub: third?.id, seq: 12, rows: [row('b')] })
            socket(0).receive({ t: 'keyed', sub: third?.id, n: 5, seq: 12, values: ids('c'), rows: [row('c')], full: true })
            expect(['a', 'b', 'c'].map((name) => caller.ledger.isLive(testId(name)))).toEqual([false, true, true])
            expect([caller.seen.errors, reports]).toEqual([[], []])
            // After a reconnect the key subscription keeps one value in its sub. The caller still counts a: it goes again.
            const next = reconnect(socket, 0, false)
            const [sub, nextKeys] = sent(next)
            expect(sub?.keys?.values).toEqual(ids('a'))
            expect(nextKeys).toEqual({ t: 'keys', sub: sub?.id, n: 7, add: ids('b', 'c') })
        })

        it('a resumed sub with live values and since that is refused with too_many_rows goes again with one value; the other live values follow in keys frames with the same since', async () => {
            const { connection, socket, reports } = openFake()
            const caller = await answered(connection, socket(0), ['a', 'b', 'c'], 10)
            socket(0).receive({ t: 'commit', seq: 12 })
            const second = reconnect(socket, 0, true)
            const [sub] = sent(second)
            expect(sub).toEqual({ t: 'sub', id: sub?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('a', 'b', 'c') }, since: 12 })
            second.receive({ t: 'error', code: 'too_many_rows', message: 'm', limit: 'answer', id: sub?.id })
            await tick()
            const [again, keys, ...rest] = sent(second, 1)
            expect(rest).toEqual([])
            expect(again).toEqual({ t: 'sub', id: again?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('a') }, since: 12 })
            expect(keys).toEqual({ t: 'keys', sub: again?.id, n: 4, add: ids('b', 'c'), since: 12 })
            second.receive({ t: 'delta', sub: again?.id, since: 12, seq: 100, rows: [], deletes: [] })
            second.receive({ t: 'keyed', sub: again?.id, n: 4, seq: 100, values: ids('b', 'c'), rows: [], deletes: [], full: false })
            expect(['a', 'b', 'c'].map((name) => caller.ledger.isLive(testId(name)))).toEqual([true, true, true])
            expect([caller.seen.keysErrors, caller.seen.errors, reports]).toEqual([[], [], []])
        })
    })

    describe('too_many_rows for the subscription or the connection, and invalid_keys for the connection, refuse at once (fix pass 2, F1 and F4)', () => {
        const FINAL_ROWS: [string, Record<string, string>][] = [
            ['subscription', { code: 'too_many_rows', limit: 'subscription' }],
            ['connection', { code: 'too_many_rows', limit: 'connection' }],
            ['no limit', { code: 'too_many_rows' }],
        ]
        const expectedError = (error: Record<string, string>) => (error.limit === undefined ? { code: error.code } : { code: error.code, limit: error.limit })

        it.each(FINAL_ROWS)('a keys frame refused with too_many_rows (%s) refuses its values at once: no half and no other frame', async (_name, error) => {
            const { connection, socket, reports } = openFake()
            const caller = await answered(connection, socket(0), ['x'])
            caller.need(['a', 'b', 'c', 'd'])
            await tick()
            expect(sent(socket(0), 1)).toEqual([{ t: 'keys', sub: caller.id, n: 2, add: ids('a', 'b', 'c', 'd') }])
            socket(0).receive({ t: 'error', message: 'm', id: caller.id, n: 2, ...error })
            await tick()
            expect(sent(socket(0), 2)).toEqual([])
            expect(caller.seen.keysErrors).toEqual([{ ...expectedError(error), values: ids('a', 'b', 'c', 'd') }])
            expect(caller.ledger.isLive(testId('x'))).toBe(true)
            expect([caller.seen.errors, reports]).toEqual([[], []])
        })

        const SUB_REFUSALS: [string, Record<string, string>][] = [...FINAL_ROWS, ['invalid_keys connection', { code: 'invalid_keys', limit: 'connection' }]]

        it.each(SUB_REFUSALS)("a part's sub refused (%s) refuses only that sub's values: the other parts and their live values stay; at the next ready the values go again once, in their normal chunk, and a refusal there is final at once", async (_name, error) => {
            const { connection, socket, reports } = openFake({ keyLimits: { values: 3 } })
            const caller = keyCaller(connection)
            caller.need(['a', 'b', 'c', 'd', 'e'])
            await tick()
            const [first, second] = sent(socket(0))
            expect([first?.keys?.values, second?.keys?.values]).toEqual([ids('a', 'b', 'c'), ids('d', 'e')])
            socket(0).receive({ t: 'snapshot', sub: second?.id, rows: [row('d'), row('e')], seq: 10 })
            socket(0).receive({ t: 'error', message: 'm', id: first?.id, ...error })
            await tick()
            expect(caller.seen.keysErrors).toEqual([{ ...expectedError(error), values: ids('a', 'b', 'c') }])
            expect(sent(socket(0), 2)).toEqual([])
            expect(['a', 'b', 'c', 'd', 'e'].map((name) => caller.ledger.isLive(testId(name)))).toEqual([false, false, false, true, true])
            expect([caller.seen.errors, reports]).toEqual([[], []])
            // The caller still counts a, b and c: the next ready sends them again, in one sub (not one value).
            const next = reconnect(socket, 0, false)
            const subs = sent(next).filter((frame) => frame.t === 'sub')
            const again = subs.find((frame) => frame.keys?.values.includes(testId('a')))
            expect(again?.keys?.values).toEqual(ids('a', 'b', 'c'))
            const before = sent(next).length
            next.receive({ t: 'error', message: 'm', id: again?.id, ...error })
            await tick()
            expect(sent(next, before)).toEqual([])
            expect(caller.seen.keysErrors).toEqual([
                { ...expectedError(error), values: ids('a', 'b', 'c') },
                { ...expectedError(error), values: ids('a', 'b', 'c') },
            ])
            expect([caller.seen.errors, reports]).toEqual([[], []])
        })

        it('an answered part that the server ends with too_many_rows (subscription, no n) refuses its values; the other parts stay', async () => {
            const { connection, socket, reports } = openFake({ keyLimits: { values: 2 } })
            const caller = keyCaller(connection)
            caller.need(['a', 'b', 'c'])
            await tick()
            const [first, second] = sent(socket(0))
            socket(0).receive({ t: 'snapshot', sub: first?.id, rows: [row('a'), row('b')], seq: 10 })
            socket(0).receive({ t: 'snapshot', sub: second?.id, rows: [row('c')], seq: 10 })
            socket(0).receive({ t: 'error', code: 'too_many_rows', limit: 'subscription', message: 'm', id: first?.id })
            await tick()
            expect(caller.seen.keysErrors).toEqual([{ code: 'too_many_rows', limit: 'subscription', values: ids('a', 'b') }])
            expect(sent(socket(0), 2)).toEqual([])
            expect(caller.ledger.isLive(testId('c'))).toBe(true)
            expect([caller.seen.errors, reports]).toEqual([[], []])
        })

        it('invalid_keys with limit set on a sub still ends the key subscription (the split of the client is wrong for the server)', async () => {
            const { connection, socket } = openFake()
            const caller = keyCaller(connection)
            caller.need(['a'])
            await tick()
            const [first] = sent(socket(0))
            socket(0).receive({ t: 'error', code: 'invalid_keys', limit: 'set', message: 'm', id: first?.id })
            await tick()
            expect(caller.seen.errors).toEqual(['invalid_keys'])
        })
    })

    it('change frames reach onInsert, onUpdate (with expanded) and onDelete; a frame for a key subscription that the client no longer holds is nothing', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['x'])
        const expanded = [{ path: 'user', collection: 'core/users', rows: [] }]
        socket(0).receive({ t: 'change', sub: caller.id, seq: 11, event: 'insert', row: row('y'), expanded })
        socket(0).receive({ t: 'change', sub: caller.id, seq: 11, event: 'update', row: row('x') })
        socket(0).receive({ t: 'change', sub: caller.id, seq: 11, event: 'delete', id: testId('y') })
        socket(0).receive({ t: 'commit', seq: 11 })
        expect(caller.seen.changes).toEqual([`insert ${testId('y')}`, `update ${testId('x')}`, `delete ${testId('y')}`])
        expect(caller.seen.expanded).toEqual([expanded, undefined])
        caller.sub.end()
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'unsub', id: caller.id })
        socket(0).receive({ t: 'change', sub: caller.id, seq: 12, event: 'delete', id: testId('x') })
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 2, seq: 12, values: [], rows: [], full: true })
        socket(0).receive({ t: 'error', code: 'invalid_keys', message: 'm', id: caller.id, n: 2 })
        expect(caller.seen.changes).toHaveLength(3)
        expect(caller.seen.rows).toHaveLength(1)
        expect(caller.seen.keysErrors).toEqual([])
        expect(reports).toEqual([])
        caller.need(['z'])
        await tick()
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'unsub', id: caller.id })
    })

    it('after a resumed ready: onReset(true) runs first; the sub carries the live values with since, and the values that were not live go in a keys after it', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['a', 'b'], 10)
        caller.need(['c'])
        await tick()
        socket(0).receive({ t: 'commit', seq: 12 })
        const second = reconnect(socket, 0, true)
        expect(caller.seen.resets).toEqual([true])
        const [sub, keys, ...rest] = sent(second)
        expect(rest).toEqual([])
        expect(sub).toEqual({ t: 'sub', id: sub?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('a', 'b') }, since: 12 })
        expect(keys).toEqual({ t: 'keys', sub: sub?.id, n: 4, add: ids('c') })
        second.receive({ t: 'delta', sub: sub?.id, since: 12, seq: 100, rows: [], deletes: ids('q') })
        expect(caller.seen.rows.at(-1)).toEqual({ values: ids('a', 'b'), rows: [], deletes: ids('q'), full: false, seq: 100, n: 3 })
        expect(['a', 'b', 'c'].map((name) => caller.ledger.isLive(testId(name)))).toEqual([true, true, false])
        expect(reports).toEqual([])
    })

    it('after a ready that is not resumed: every value goes in the sub with no since; the subscriptions with expand go first', async () => {
        const { connection, socket, reports } = openFake()
        connection.subscribe('notes/notes', { where: null }, { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {} })
        const plainKeys = await answered(connection, socket(0), ['a', 'b'], 10)
        const expandingKeys = await answered(connection, socket(0), ['c'], 10, { field: 'id', expand: ['user'] })
        connection.subscribe('notes/notes', { where: null, expand: ['author'] }, { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {} })
        socket(0).receive({ t: 'commit', seq: 12 })
        const second = reconnect(socket, 0, false)
        expect(plainKeys.seen.resets).toEqual([false])
        expect(sent(second).map((frame) => [frame.keys?.values ?? null, frame.expand ?? null, frame.since ?? null])).toEqual([
            [null, ['author'], null],
            [ids('c'), ['user'], null],
            [null, null, null],
            [ids('a', 'b'), null, null],
        ])
        expect(expandingKeys.seen.resets).toEqual([false])
        expect(reports).toEqual([])
    })

    it('a set that passes the value limit gets a second key subscription; a part with no value left ends; end() ends the others', async () => {
        const { connection, socket, reports } = openFake({ keyLimits: { values: 3 } })
        const caller = keyCaller(connection)
        caller.need(['a', 'b', 'c', 'd', 'e'])
        await tick()
        const [first, second] = sent(socket(0))
        expect([first?.keys?.values, second?.keys?.values]).toEqual([ids('a', 'b', 'c'), ids('d', 'e')])
        expect(first?.id).not.toBe(second?.id)
        socket(0).receive({ t: 'snapshot', sub: first?.id, rows: [], seq: 10 })
        socket(0).receive({ t: 'snapshot', sub: second?.id, rows: [], seq: 10 })
        expect(caller.seen.rows.map((frame) => [frame.n, frame.values])).toEqual([[1, ids('a', 'b', 'c')], [2, ids('d', 'e')]])
        caller.need(['f'])
        await tick()
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'keys', sub: second?.id, n: 3, add: ids('f') })
        caller.release(['a', 'b', 'c'])
        await tick()
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'unsub', id: first?.id })
        caller.sub.end()
        expect(sent(socket(0)).at(-1)).toEqual({ t: 'unsub', id: second?.id })
        expect(reports).toEqual([])
    })

    it('the key limits of ready (keyValues, keySetBytes) are the limits of one key subscription when the app gives none', async () => {
        const { connection, socket } = openFake({ limits: { ...LIMITS, keyValues: 3, keySetBytes: 1_048_576 } })
        const caller = keyCaller(connection)
        caller.need(['a', 'b', 'c', 'd'])
        await tick()
        const [first, second] = sent(socket(0))
        expect([first?.keys?.values, second?.keys?.values]).toEqual([ids('a', 'b', 'c'), ids('d')])
    })

    it('the byte limit of a set opens a second key subscription too', async () => {
        // A test id is 26 bytes: 60 bytes hold two of them.
        const { connection, socket } = openFake({ keyLimits: { bytes: 60 } })
        const caller = keyCaller(connection)
        caller.need(['a', 'b', 'c'])
        await tick()
        expect(sent(socket(0)).map((frame) => frame.keys?.values)).toEqual([ids('a', 'b'), ids('c')])
    })

    it('a key subscription on a connection closed for good fails at once with onError, and sends nothing', async () => {
        const { connection, socket } = openFake()
        connection.close()
        const caller = keyCaller(connection)
        caller.need(['a'])
        await tick()
        expect(caller.seen.errors).toEqual(['offline'])
        expect(sent(socket(0))).toEqual([])
    })

    it('a live value released and needed again in one tick goes in the remove AND the add of one keys frame; its keyed makes it live again', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['a'])
        caller.release(['a'])
        caller.need(['a'])
        await tick()
        expect(sent(socket(0), 1)).toEqual([{ t: 'keys', sub: caller.id, n: 2, add: ids('a'), remove: ids('a') }])
        expect(caller.seen.sent.at(-1)).toEqual({ values: ids('a'), n: 2 })
        expect(caller.ledger.isLive(testId('a'))).toBe(false)
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 2, seq: 11, values: ids('a'), rows: [row('a')], full: true })
        expect(caller.ledger.isLive(testId('a'))).toBe(true)
        expect(reports).toEqual([])
    })

    it('a value released in the same synchronous block in which a write flushes the queue is not in the keys frame that the flush writes', async () => {
        // A burst of 2 gives a capacity of 1 token, and `hello` took it: each frame waits 25 ms for a token.
        const { connection, socket, reports } = openFake({ limits: { ...LIMITS, rateBurst: 2 } })
        const caller = keyCaller(connection)
        caller.need(['a'])
        await tick()
        vi.advanceTimersByTime(25)
        const [sub] = sent(socket(0))
        socket(0).receive({ t: 'snapshot', sub: sub?.id, rows: [], seq: 10 })
        caller.need(['v'])
        await tick()
        expect(sent(socket(0))).toHaveLength(1)
        // A token is there, but the timer of the queue has not run yet.
        vi.setSystemTime(Date.now() + 25)
        caller.release(['v'])
        connection.write([{ op: 'insert', collection: 'notes/notes', row: { id: testId('n1'), title: 'x' } }]).catch(() => {})
        await tick()
        vi.advanceTimersByTime(100)
        expect(sent(socket(0)).filter((frame) => frame.t === 'keys')).toEqual([])
        expect(caller.seen.sent.map((write) => write.values)).toEqual([ids('a')])
        expect(reports).toEqual([])
    })

    it('a value re-added while a keys frame that removed it waits for its answer goes in the remove and the add of its frame, also when that remove is refused (rate_limited)', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['x', 'r'])
        caller.release(['r'])
        await tick()
        caller.need(['r'])
        await tick()
        expect(sent(socket(0), 1)).toEqual([
            { t: 'keys', sub: caller.id, n: 2, remove: ids('r') },
            { t: 'keys', sub: caller.id, n: 3, add: ids('r'), remove: ids('r') },
        ])
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'm', id: caller.id, n: 2 })
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 3, seq: 11, values: ids('r'), rows: [row('r')], full: true })
        expect(caller.ledger.isLive(testId('r'))).toBe(true)
        vi.advanceTimersByTime(RATE_RETRY_MS)
        await tick()
        // The remove of the refused frame is not sent again: the value is needed, and frame 3 replaced it.
        expect(sent(socket(0), 3)).toEqual([])
        expect([caller.seen.keysErrors, caller.seen.errors, reports]).toEqual([[], [], []])
    })

    it('a value re-added while an invalid_keys frame removed it (the server changed nothing) goes in the remove and the add of its frame', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['x', 'r'])
        caller.release(['r'])
        caller.need(['q'])
        await tick()
        caller.need(['r'])
        await tick()
        expect(sent(socket(0), 1)).toEqual([
            { t: 'keys', sub: caller.id, n: 2, add: ids('q'), remove: ids('r') },
            { t: 'keys', sub: caller.id, n: 3, add: ids('r'), remove: ids('r') },
        ])
        socket(0).receive({ t: 'error', code: 'invalid_keys', message: 'm', id: caller.id, n: 2 })
        expect(caller.seen.keysErrors).toEqual([{ code: 'invalid_keys', values: ids('q') }])
        socket(0).receive({ t: 'keyed', sub: caller.id, n: 3, seq: 11, values: ids('r'), rows: [row('r')], full: true })
        expect(caller.ledger.isLive(testId('r'))).toBe(true)
        await tick()
        expect(sent(socket(0), 3)).toEqual([])
        expect([caller.seen.errors, reports]).toEqual([[], []])
    })

    it('removed values go in chunks of KEY_ADD_CHUNK; a frame that only removes and is refused with rate_limited goes again after RATE_RETRY_MS', async () => {
        const { connection, socket, reports } = openFake()
        const names = Array.from({ length: 1001 }, (_, index) => `v${index}`)
        const caller = keyCaller(connection)
        caller.need(['x', ...names])
        await tick()
        // The sub carries 500 values, and two keys frames the rest.
        const id = sent(socket(0))[0]?.id
        socket(0).receive({ t: 'snapshot', sub: id, rows: [], seq: 10 })
        socket(0).receive({ t: 'keyed', sub: id, n: 2, seq: 10, values: ids(...names.slice(499, 999)), rows: [], full: true })
        socket(0).receive({ t: 'keyed', sub: id, n: 3, seq: 10, values: ids(...names.slice(999)), rows: [], full: true })
        caller.release(names)
        await tick()
        expect(sent(socket(0), 3)).toEqual([
            { t: 'keys', sub: id, n: 4, remove: ids(...names.slice(0, 500)) },
            { t: 'keys', sub: id, n: 5, remove: ids(...names.slice(500, 1000)) },
            { t: 'keys', sub: id, n: 6, remove: ids(...names.slice(1000)) },
        ])
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'm', id, n: 6 })
        vi.advanceTimersByTime(RATE_RETRY_MS)
        await tick()
        expect(sent(socket(0), 6)).toEqual([{ t: 'keys', sub: id, n: 7, remove: ids(names[1000] ?? '') }])
        expect([caller.seen.keysErrors, caller.seen.errors, reports]).toEqual([[], [], []])
    })

    it('a close 1009 after a keys frame that only removes blames that frame: it is the first frame with no answer', async () => {
        const { connection, socket, reports } = openFake()
        const caller = await answered(connection, socket(0), ['x', 'y'])
        caller.release(['y'])
        await tick()
        const settled: string[] = []
        connection.write([{ op: 'insert', collection: 'notes/notes', row: { id: testId('n1'), title: 'x' } }]).then(
            () => settled.push('resolved'),
            (error: FerrobaseError) => settled.push(error.code)
        )
        socket(0).fireClose(1009)
        await tick()
        expect(reports.map((error) => error.code)).toEqual(['frame_too_large'])
        expect(settled).toEqual([])
        expect(caller.seen.errors).toEqual([])
    })

    it('a keys frame that the send queue finds too large inside a write of the app reaches onKeysError after the write returns', async () => {
        const { connection, socket, reports } = openFake({ limits: { ...LIMITS, rateBurst: 3, maxFrameBytes: 600 } })
        const caller = await answered(connection, socket(0), ['x'])
        // The bucket is empty now: the next keys frame waits in the send queue.
        const names = Array.from({ length: 30 }, (_, index) => `k${index}`)
        caller.need(names)
        await tick()
        expect(sent(socket(0)).filter((frame) => frame.t === 'keys')).toEqual([])
        // A token comes back with the clock (no timer runs), and the app's write sends the queue: the keys frame is
        // prepared inside the write, and it is too large.
        vi.setSystemTime(Date.now() + 10_000)
        void connection.write([{ op: 'insert', collection: 'notes/notes', row: { id: testId('n1'), title: 'x' } }]).catch(() => undefined)
        expect([caller.seen.keysErrors, caller.seen.errors, reports]).toEqual([[], [], []])
        await tick()
        expect(caller.seen.keysErrors.map((error) => error.code)).toEqual(['frame_too_large'])
    })

    describe('the items of the review of Task 8', () => {
        it('M1: a value that is not a ULID never goes in a frame: onKeysError gets it at the end of the tick with a local invalid_keys; the other values go', async () => {
            const { connection, socket, reports } = openFake()
            const caller = keyCaller(connection)
            for (const value of ['not-a-ulid', testId('z').toLowerCase(), testId('a')]) {
                caller.ledger.need(value)
            }
            caller.sub.change(caller.ledger.flush())
            expect(caller.seen.keysErrors).toEqual([])
            await tick()
            expect(sent(socket(0))).toEqual([{ t: 'sub', id: sent(socket(0))[0]?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('a') } }])
            expect(caller.seen.keysErrors).toEqual([{ code: 'invalid_keys', values: ['not-a-ulid', testId('z').toLowerCase()] }])
            // A later add of one (also after a reconnect) is refused the same way; its release sends nothing.
            caller.ledger.release('not-a-ulid')
            caller.sub.change(caller.ledger.flush())
            await tick()
            expect(sent(socket(0))).toHaveLength(1)
            const second = reconnect(socket, 0, false)
            await tick()
            expect(sent(second).map((frame) => frame.keys?.values)).toEqual([ids('a')])
            expect(caller.seen.keysErrors.at(-1)).toEqual({ code: 'invalid_keys', values: [testId('z').toLowerCase()] })
            expect([caller.seen.errors, reports]).toEqual([[], []])
        })

        it('M1: a remove-only frame that the server refuses (not for rate or storage) sends its removes again in halves; a refused remove of one value ends the key subscription', async () => {
            const { connection, socket, reports } = openFake()
            const caller = await answered(connection, socket(0), ['x', 'a', 'b', 'c', 'd'])
            caller.release(['a', 'b', 'c', 'd'])
            await tick()
            expect(sent(socket(0), 1)).toEqual([{ t: 'keys', sub: caller.id, n: 2, remove: ids('a', 'b', 'c', 'd') }])
            socket(0).receive({ t: 'error', code: 'invalid_message', message: 'm', id: caller.id, n: 2 })
            expect(sent(socket(0), 2)).toEqual([
                { t: 'keys', sub: caller.id, n: 3, remove: ids('a', 'b') },
                { t: 'keys', sub: caller.id, n: 4, remove: ids('c', 'd') },
            ])
            // A value of a half that the caller needs again meanwhile is removed and added by its own frame.
            caller.need(['d'])
            await tick()
            expect(sent(socket(0), 4)).toEqual([{ t: 'keys', sub: caller.id, n: 5, add: ids('d'), remove: ids('d') }])
            // The server reads in order: it refuses frame 3, then frame 4. Of frame 4, d is in frame 5 now.
            socket(0).receive({ t: 'error', code: 'invalid_keys', message: 'm', id: caller.id, n: 3 })
            socket(0).receive({ t: 'error', code: 'invalid_keys', message: 'm', id: caller.id, n: 4 })
            expect(sent(socket(0), 5)).toEqual([
                { t: 'keys', sub: caller.id, n: 6, remove: ids('a') },
                { t: 'keys', sub: caller.id, n: 7, remove: ids('b') },
                { t: 'keys', sub: caller.id, n: 8, remove: ids('c') },
            ])
            expect([caller.seen.keysErrors, caller.seen.errors, reports]).toEqual([[], [], []])
            // No value may stay on the server with no count: a refused remove of one value ends the subscription.
            socket(0).receive({ t: 'error', code: 'invalid_message', message: 'm', id: caller.id, n: 6 })
            expect(caller.seen.errors).toEqual(['invalid_message'])
            expect(reports.map((error) => error.code)).toEqual(['invalid_message'])
            expect(sent(socket(0)).at(-1)).toEqual({ t: 'unsub', id: caller.id })
        })

        it('M2: a remove-only frame leaves the frames that a close 1009 can blame when the server answers a frame written after it', async () => {
            const { connection, socket, reports } = openFake()
            const caller = await answered(connection, socket(0), ['x', 'y'])
            caller.release(['y'])
            await tick()
            // A frame of another subscription, written after the remove-only frame, is answered: the server read both.
            const other = keyCaller(connection, 'notes/notes')
            other.need(['z'])
            await tick()
            socket(0).receive({ t: 'snapshot', sub: sent(socket(0)).at(-1)?.id, rows: [], seq: 11 })
            const settled: string[] = []
            connection.write([{ op: 'insert', collection: 'notes/notes', row: { id: testId('n1'), title: 'x' } }]).then(
                () => settled.push('resolved'),
                (error: FerrobaseError) => settled.push(error.code)
            )
            socket(0).fireClose(1009)
            await tick()
            // The write is the first frame with no answer: it is the frame that the server refused.
            expect(settled).toEqual(['frame_too_large'])
            expect(reports).toEqual([])
            expect([caller.seen.errors, other.seen.errors]).toEqual([[], []])
        })

        it('M3: a value released and needed again goes back to the part whose server set may still hold it, also when a new value of the tick came first', async () => {
            const { connection, socket, reports } = openFake({ keyLimits: { values: 3 } })
            const caller = keyCaller(connection)
            caller.need(['a', 'b', 'c', 'd'])
            await tick()
            const [first, second] = sent(socket(0))
            socket(0).receive({ t: 'snapshot', sub: first?.id, rows: [], seq: 10 })
            socket(0).receive({ t: 'snapshot', sub: second?.id, rows: [], seq: 10 })
            caller.need(['e'])
            caller.release(['a'])
            caller.need(['a'])
            await tick()
            expect(sent(socket(0), 2)).toEqual([
                { t: 'keys', sub: first?.id, n: 3, add: ids('a'), remove: ids('a') },
                { t: 'keys', sub: second?.id, n: 4, add: ids('e') },
            ])
            expect(reports).toEqual([])
        })

        it('M4: a remove that waits for its retry (rate_limited) counts against the limit of its part: a new value goes to another part', async () => {
            const { connection, socket, reports } = openFake({ keyLimits: { values: 3 } })
            const caller = await answered(connection, socket(0), ['a', 'b', 'c'])
            caller.release(['c'])
            await tick()
            expect(sent(socket(0), 1)).toEqual([{ t: 'keys', sub: caller.id, n: 2, remove: ids('c') }])
            socket(0).receive({ t: 'error', code: 'rate_limited', message: 'm', id: caller.id, n: 2 })
            caller.need(['d'])
            await tick()
            const [sub] = sent(socket(0), 2)
            expect(sub).toEqual({ t: 'sub', id: sub?.id, collection: 'notes/authors', keys: { field: 'id', values: ids('d') } })
            expect(sub?.id).not.toBe(caller.id)
            vi.advanceTimersByTime(RATE_RETRY_MS)
            await tick()
            expect(sent(socket(0), 3)).toEqual([{ t: 'keys', sub: caller.id, n: 4, remove: ids('c') }])
            expect(reports).toEqual([])
        })

        it('M5: more than KEY_ADD_CHUNK removes with re-adds among them: the re-added values go in the remove and the add of the first frame, the rest in chunks', async () => {
            const { connection, socket, reports } = openFake()
            const names = Array.from({ length: 1001 }, (_, index) => `v${index}`)
            const caller = keyCaller(connection)
            caller.need(names)
            await tick()
            const id = sent(socket(0))[0]?.id
            socket(0).receive({ t: 'snapshot', sub: id, rows: [], seq: 10 })
            socket(0).receive({ t: 'keyed', sub: id, n: 2, seq: 10, values: ids(...names.slice(500, 1000)), rows: [], full: true })
            socket(0).receive({ t: 'keyed', sub: id, n: 3, seq: 10, values: ids(...names.slice(1000)), rows: [], full: true })
            const readded = ['v0', 'v600', 'v1000']
            caller.release(names)
            caller.need(readded)
            await tick()
            const rest = names.filter((name) => !readded.includes(name))
            expect(sent(socket(0), 3)).toEqual([
                { t: 'keys', sub: id, n: 4, add: ids(...readded), remove: ids(...readded, ...rest.slice(0, 497)) },
                { t: 'keys', sub: id, n: 5, remove: ids(...rest.slice(497, 997)) },
                { t: 'keys', sub: id, n: 6, remove: ids(...rest.slice(997)) },
            ])
            expect(caller.seen.sent.at(-1)).toEqual({ values: ids(...readded), n: 4 })
            expect(reports).toEqual([])
        })
    })

    it('an onReset that throws ends that key subscription with onError (handler_failed); its values are not sent', async () => {
        const { connection, socket, reports } = openFake()
        const errors: string[] = []
        let fail = false
        const sub = connection.subscribeKeys(
            'notes/authors',
            { field: 'id' },
            {
                onRows: () => {},
                onInsert: () => {},
                onUpdate: () => {},
                onDelete: () => {},
                onSent: () => {},
                onKeysError: () => {},
                onReset: () => {
                    if (fail) throw new Error('reset failed')
                    return []
                },
                onError: (error) => errors.push(error.code),
            }
        )
        sub.change({ add: ids('a'), remove: [] })
        await tick()
        const [first] = sent(socket(0))
        socket(0).receive({ t: 'snapshot', sub: first?.id, rows: [], seq: 10 })
        fail = true
        const second = reconnect(socket, 0, true)
        expect(errors).toEqual(['handler_failed'])
        expect(reports.map((error) => error.code)).toEqual(['handler_failed'])
        expect(sent(second)).toEqual([])
        sub.change({ add: ids('b'), remove: [] })
        await tick()
        expect(sent(second)).toEqual([])
    })
})
