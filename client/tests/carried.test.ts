// Items of the review of Task 9: a carried write and two resumed subscriptions; the back-off list is
// fixed; and a store that throws in a handler leaves no open transaction, keeps the holder state equal to
// the store, and rejects a first load. Fake sockets, fake timers, and a fake store.
import type { LoadSubsetOptions } from '@tanstack/db'
import { afterEach, describe, expect, it, vi } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, ferrobaseCollection, FerrobaseError, RECONNECT_DELAYS_MS, type Row, type SubscriptionHandlers } from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

const SESSION = 'a'.repeat(32)
const NOOP = { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {} }

describe('a carried write and two resumed subscriptions', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    it('a write that the server committed while the socket was down stays pending after the first delta and settles after the second', async () => {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, random: () => 0.5 })
        connections.push(connection)
        const socket = (index: number) => fakes.sockets[index] as FakeSocket
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION, false))
        connection.subscribe('notes/notes', { where: null }, NOOP)
        connection.subscribe('notes/notes', { where: { eq: [{ field: 'private' }, { value: false }] } }, NOOP)
        for (const sub of socket(0).frames().filter((frame) => frame.t === 'sub')) {
            socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 0 })
        }
        let settled = false
        const result = connection.write([{ op: 'insert', collection: 'notes/notes', row: { id: testId('n1'), title: 'x' } }]).then(() => (settled = true))
        const write = socket(0).frames().find((frame) => frame.t === 'write')
        // The server committed it as seq 1; the socket closes before the commit frame.
        socket(0).receive({ t: 'writeResult', id: write?.id, ok: true, seq: 1 })
        socket(0).fireClose(1006)
        vi.advanceTimersByTime(300)
        socket(1).fireOpen()
        socket(1).receive(ready(1, SESSION, true))
        const resumed = socket(1).frames().filter((frame) => frame.t === 'sub') as unknown as { id: string; since?: number }[]
        expect(resumed.map((sub) => sub.since)).toEqual([0, 0])
        expect(socket(1).frames().filter((frame) => frame.t === 'write')).toEqual([])
        socket(1).receive({ t: 'delta', sub: resumed[0]?.id, since: 0, seq: 1, rows: [{ id: testId('n1'), title: 'x', _version: 1 }], deletes: [] })
        await vi.advanceTimersByTimeAsync(0)
        expect(settled).toBe(false)
        socket(1).receive({ t: 'delta', sub: resumed[1]?.id, since: 0, seq: 1, rows: [], deletes: [] })
        await result
        expect(settled).toBe(true)
    })

    it('the back-off list cannot be changed at run time', () => {
        expect(Object.isFrozen(RECONNECT_DELAYS_MS)).toBe(true)
        expect(() => (RECONNECT_DELAYS_MS as number[]).push(1)).toThrow()
        expect([...RECONNECT_DELAYS_MS]).toEqual([250, 500, 1000, 2000, 5000, 10_000])
    })
})

// A store as strict as TanStack DB's: an insert of a held key, and an update or a delete of a key that it
// does not hold, throw; so does any write of the key `testId('bad')`. A commit with an aborted signal drops the open
// transaction. It records how many transactions are open.
function strictStore() {
    const rows = new Map<string, Row>()
    let next: Map<string, Row> | null = null
    type Message = { type: 'insert' | 'update'; value: Row } | { type: 'delete'; key: string }
    const params = {
        // The adapter reads the rows that the store holds (`base`): a row that it holds is written as an update.
        collection: { base: rows, _state: { pendingSyncedTransactions: [], optimisticUpserts: new Map(), optimisticDeletes: new Set() } },
        begin: () => {
            if (next !== null) throw new Error('a transaction is open already')
            next = new Map(rows)
        },
        write: (message: Message) => {
            if (next === null) throw new Error('no open transaction')
            const key = message.type === 'delete' ? message.key : String(message.value.id)
            if (key === testId('bad')) throw new Error('the store refuses the row bad')
            if (message.type === 'insert' && next.has(key)) throw new Error(`insert of a held key ${key}`)
            if (message.type !== 'insert' && !next.has(key)) throw new Error(`${message.type} of a key that is not held: ${key}`)
            if (message.type === 'delete') {
                next.delete(key)
            } else {
                next.set(key, message.value)
            }
        },
        commit: (signal?: AbortSignal) => {
            if (next === null) throw new Error('no open transaction')
            const staged = next
            next = null
            if (signal?.aborted) {
                const aborted = Promise.reject(new DOMException('aborted', 'AbortError'))
                void aborted.catch(() => undefined)
                return aborted
            }
            rows.clear()
            for (const [key, row] of staged) rows.set(key, row)
            return true
        },
        markReady: () => {},
        reportError: () => {},
        reportHealthy: () => {},
        fail: () => {},
        truncate: () => {},
        invalidateLoadedSubsets: () => {},
    }
    return { params, ids: () => [...rows.keys()].sort(), isOpen: () => next !== null }
}

// A connection that only records the handlers of each subscription.
function recordingConnection() {
    const handlers: SubscriptionHandlers[] = []
    const connection: Connection = {
        yjs: {} as Connection['yjs'],
        call: () => Promise.reject(new Error('this connection takes no call')),
        channel: () => {
            throw new Error('this connection takes no channel')
        },
        watch: () => {
            throw new Error('this connection takes no watch')
        },
        subscribe: (_collection, _query, subscription) => {
            handlers.push(subscription)
            return () => {}
        },
        aggregate: () => () => {},
        subscribeKeys: () => ({ change: () => {}, end: () => {} }),
        write: () => Promise.resolve(),
        status: () => 'open',
        close: () => {},
        signOut: () => Promise.resolve(),
        reconnectNow: () => {},
    }
    return { connection, handlers }
}

// A row named `name`: its id is `testId(name)`.
const row = (name: string): Row => ({ id: testId(name), title: name, private: false, owner: testId('alice'), _version: 1 })

describe('a store that throws inside a handler', () => {
    function start() {
        const { connection, handlers } = recordingConnection()
        const store = strictStore()
        const options = ferrobaseCollection({ connection, package: 'notes', collection: schema.notes })
        const sync = options.sync.sync(store.params as unknown as Parameters<typeof options.sync.sync>[0]) as {
            loadSubset(options: LoadSubsetOptions): Promise<void>
        }
        const handler = (index: number) => handlers[index] as SubscriptionHandlers
        return { sync, store, handler, subscribed: () => handlers.length }
    }

    it('a first snapshot that the store refuses once starts a new sync run: the subset subscribes again, and its next snapshot resolves the load', async () => {
        const { sync, store, handler, subscribed } = start()
        const load = sync.loadSubset({} as LoadSubsetOptions)
        expect(() => handler(0).onSnapshot([row('a'), row('bad')])).toThrow()
        expect(store.isOpen()).toBe(false)
        expect(store.ids()).toEqual([])
        // The recovery: the same query subscribes again from nothing.
        expect(subscribed()).toBe(2)
        handler(1).onSnapshot([row('a')])
        await load
        expect(store.ids()).toEqual([testId('a')])
    })

    it('a first snapshot that the store refuses again during the recovery rejects the load (the loop guard), and a new load works', async () => {
        const { sync, store, handler } = start()
        const load = sync.loadSubset({} as LoadSubsetOptions)
        const outcome = load.then(
            () => 'resolved',
            (error: FerrobaseError) => error.code
        )
        expect(() => handler(0).onSnapshot([row('a'), row('bad')])).toThrow()
        expect(() => handler(1).onSnapshot([row('a'), row('bad')])).toThrow()
        expect(await outcome).toBe('handler_failed')
        expect(store.isOpen()).toBe(false)
        expect(store.ids()).toEqual([])
        // The holder state did not keep `a`: the new load's snapshot inserts it (an update would throw).
        const again = sync.loadSubset({} as LoadSubsetOptions)
        const last = handler(2)
        last.onSnapshot([row('a')])
        await again
        expect(store.ids()).toEqual([testId('a')])
    })

    it('a change that the store refuses leaves no open transaction, and the new sync run takes the rows of its snapshot', async () => {
        const { sync, store, handler } = start()
        void sync.loadSubset({} as LoadSubsetOptions)
        handler(0).onSnapshot([row('a')])
        expect(() => handler(0).onInsert(row('bad'))).toThrow()
        expect(store.isOpen()).toBe(false)
        expect(store.ids()).toEqual([testId('a')])
        // The kept row `a` is written as an update (an insert would throw).
        handler(1).onSnapshot([row('a'), row('b')])
        await settle()
        expect(store.ids()).toEqual([testId('a'), testId('b')])
    })

    it('a delta that the store refuses changes nothing; after the new snapshot a row that no holder takes leaves', async () => {
        const { sync, store, handler } = start()
        void sync.loadSubset({} as LoadSubsetOptions)
        handler(0).onSnapshot([row('a')])
        expect(() => handler(0).onDelta([row('b'), row('bad')], [testId('a')])).toThrow()
        expect(store.isOpen()).toBe(false)
        expect(store.ids()).toEqual([testId('a')])
        handler(1).onSnapshot([row('b')])
        await settle()
        expect(store.ids()).toEqual([testId('b')])
    })
})

// Lets the store's receipts and the ghost sweep run.
function settle(): Promise<void> {
    return new Promise((resolve) => setImmediate(resolve))
}
