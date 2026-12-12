// A subscription with `search` in the connection (1d spec sections 8.1 and 10.3), on a fake socket: the `sub` frames that
// it sends, first and after a reconnect, and what the handlers get.

import { afterEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, type FerrobaseError, RATE_RETRY_MS, type SubscriptionHandlers, type SubscriptionQuery } from '../src/index.ts'
import type { Row } from '../src/protocol.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

// The first back-off is 250 ms ±20 %, so 300 ms always passes it.
const FIRST_BACKOFF_MS = 300

const ORDER = [{ field: 'id', direction: 'desc' as const, nulls: 'last' as const }]
const SEARCH = { text: 'quick fo', prefix: true, fields: ['title'], snippets: [{ field: 'body', tokens: 16 }] }

interface Calls {
    snapshots: { rows: Row[]; until: unknown }[]
    deltas: number
    errors: FerrobaseError[]
}

function recorder(): { calls: Calls; handlers: SubscriptionHandlers } {
    const calls: Calls = { snapshots: [], deltas: 0, errors: [] }
    const handlers: SubscriptionHandlers = {
        onSnapshot: (rows, until) => {
            calls.snapshots.push({ rows, until })
        },
        onDelta: () => {
            calls.deltas += 1
        },
        onInsert: () => {},
        onUpdate: () => {},
        onDelete: () => {},
        onError: (error) => {
            calls.errors.push(error)
        },
    }
    return { calls, handlers }
}

type Frame = Record<string, unknown>

describe('a subscription with search in the connection', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    function openFake() {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        return { connection, socket }
    }

    const subs = (socket: FakeSocket) => (socket.frames() as Frame[]).filter((frame) => frame.t === 'sub')
    const searchQuery: SubscriptionQuery = { where: null, orderBy: ORDER, limit: 50, search: SEARCH }
    const row = (name: string): Row => ({ id: testId(name), title: 'The quick fox', _version: 1, _snippets: { body: ['the ', 'quick', ' fox'] } })

    /** A socket that is open and ready (`resumed: true` with the session `a…a`). */
    function readySocket(socket: FakeSocket, seq: number) {
        socket.fireOpen()
        socket.receive(ready(seq, 'a'.repeat(32), true))
    }

    /** The first socket closes; the second opens and gets a `ready` with `resumed: true`. */
    function reconnect(socket: (index: number) => FakeSocket) {
        socket(0).fireClose()
        vi.advanceTimersByTime(FIRST_BACKOFF_MS)
        readySocket(socket(1), 9)
    }

    it('the_first_sub_of_a_search_has_search_order_and_limit', () => {
        const { connection, socket } = openFake()
        readySocket(socket(0), 1)
        connection.subscribe('notes/notes', searchQuery, recorder().handlers)
        const [sub] = subs(socket(0))
        expect(sub).toEqual({ t: 'sub', id: sub?.id, collection: 'notes/notes', where: null, search: SEARCH, orderBy: ORDER, limit: 50 })
    })

    it('after_a_resumed_ready_the_sub_of_a_search_has_no_since_and_no_until_and_keeps_its_limit', () => {
        vi.useFakeTimers()
        const { connection, socket } = openFake()
        readySocket(socket(0), 1)
        connection.subscribe('notes/notes', searchQuery, recorder().handlers)
        const first = subs(socket(0))[0]
        // The first snapshot has an end: an ordered subscription with no search would send it as `until`.
        socket(0).receive({ t: 'snapshot', sub: first?.id, rows: [row('n2')], seq: 5, until: { value: testId('n2') } })
        reconnect(socket)
        const [again] = subs(socket(1))
        expect(again).toEqual({ t: 'sub', id: again?.id, collection: 'notes/notes', where: null, search: SEARCH, orderBy: ORDER, limit: 50 })
    })

    it('in_the_same_test_a_plain_ordered_subscription_sends_until', () => {
        vi.useFakeTimers()
        const { connection, socket } = openFake()
        readySocket(socket(0), 1)
        connection.subscribe('notes/notes', searchQuery, recorder().handlers)
        connection.subscribe('notes/notes', { where: null, orderBy: ORDER, limit: 50 }, recorder().handlers)
        const [search, plain] = subs(socket(0))
        for (const sub of [search, plain]) {
            socket(0).receive({ t: 'snapshot', sub: sub?.id, rows: [row('n2')], seq: 5, until: { value: testId('n2') } })
        }
        reconnect(socket)
        const sent = subs(socket(1))
        const searchAgain = sent.find((frame) => frame.search !== undefined)
        const plainAgain = sent.find((frame) => frame.search === undefined)
        expect(searchAgain).toMatchObject({ limit: 50 })
        expect(searchAgain).not.toHaveProperty('until')
        expect(searchAgain).not.toHaveProperty('since')
        expect(plainAgain).toMatchObject({ until: { value: testId('n2') }, since: 5 })
        expect(plainAgain).not.toHaveProperty('limit')
    })

    it('a_snapshot_after_a_reconnect_goes_to_on_snapshot', () => {
        vi.useFakeTimers()
        const { connection, socket } = openFake()
        readySocket(socket(0), 1)
        const { calls, handlers } = recorder()
        connection.subscribe('notes/notes', searchQuery, handlers)
        socket(0).receive({ t: 'snapshot', sub: subs(socket(0))[0]?.id, rows: [row('n1')], seq: 5 })
        reconnect(socket)
        socket(1).receive({ t: 'snapshot', sub: subs(socket(1))[0]?.id, rows: [row('n1'), row('n2')], seq: 9 })
        expect(calls.snapshots.map((snapshot) => snapshot.rows.map((held) => held.id))).toEqual([[testId('n1')], [testId('n1'), testId('n2')]])
        expect(calls.snapshots[1]?.rows[1]?._snippets).toEqual({ body: ['the ', 'quick', ' fox'] })
        expect(calls.deltas).toBe(0)
    })

    it('a_search_with_no_order_or_no_limit_or_with_expand_throws_invalid_search', () => {
        const { connection, socket } = openFake()
        readySocket(socket(0), 1)
        for (const query of [
            { where: null, limit: 50, search: SEARCH },
            { where: null, orderBy: ORDER, search: SEARCH },
            { where: null, orderBy: ORDER, limit: 50, expand: ['owner'], search: SEARCH },
        ]) {
            expect(() => connection.subscribe('notes/notes', query, recorder().handlers), JSON.stringify(query)).toThrow(
                expect.objectContaining({ name: 'FerrobaseError', code: 'invalid_search' })
            )
        }
        expect(subs(socket(0))).toEqual([])
    })

    it('a_rate_limited_sub_of_a_search_goes_again_after_RATE_RETRY_MS_with_its_search_and_limit', () => {
        vi.useFakeTimers()
        const { connection, socket } = openFake()
        readySocket(socket(0), 1)
        const { calls, handlers } = recorder()
        connection.subscribe('notes/notes', searchQuery, handlers)
        socket(0).receive({ t: 'error', code: 'rate_limited', message: 'slow down', id: subs(socket(0))[0]?.id })
        vi.advanceTimersByTime(RATE_RETRY_MS - 1)
        expect(subs(socket(0))).toHaveLength(1)
        vi.advanceTimersByTime(1)
        const again = subs(socket(0))[1]
        expect(again).toEqual({ t: 'sub', id: again?.id, collection: 'notes/notes', where: null, search: SEARCH, orderBy: ORDER, limit: 50 })
        expect(calls.errors).toEqual([])
    })

    it('an_invalid_search_error_goes_to_on_error_and_the_sub_is_not_sent_again', () => {
        vi.useFakeTimers()
        const { connection, socket } = openFake()
        readySocket(socket(0), 1)
        const { calls, handlers } = recorder()
        connection.subscribe('notes/notes', searchQuery, handlers)
        const id = subs(socket(0))[0]?.id
        socket(0).receive({ t: 'error', code: 'invalid_search', message: 'invalid search: a search has at most 2 snippets', id })
        expect(calls.errors.map((error) => [error.code, error.message])).toEqual([['invalid_search', 'invalid search: a search has at most 2 snippets']])
        reconnect(socket)
        expect(subs(socket(1))).toEqual([])
    })
})
