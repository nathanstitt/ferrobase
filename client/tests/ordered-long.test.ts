// An ordered live list past 1,000 rows against the real server (lane g194). The server's window holds at most
// `MAX_LIMIT` (1000) rows from its `limit`, and a connection holds at most 100 subscriptions. Core asks for more: a
// window of 1,001 rows, a repair of the whole prefix after a live change, a prefix read when a page ends on null, and
// one cursor page for each page of an infinite list. The adapter serves each from contiguous server windows. A second
// connection makes the changes; each test waits on the live query's result and on the adapter's loads, never on a time.

import { createCollection, createLiveQueryCollection } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { type Connection, ferrobaseCollection, type Row } from '../src/index.ts'
import kinds from './fixtures/kinds/schema.ts'
import { connectAs, mounted, testId, waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

interface SentFrame {
    t: string
    id?: string
    collection?: string
    orderBy?: unknown[]
    limit?: number
}

/** A socket factory that records each frame the client sends. */
function recording(frames: SentFrame[]): (url: string) => WebSocket {
    return (url) => {
        const socket = new WebSocket(url)
        const send = socket.send.bind(socket)
        socket.send = (data) => {
            if (typeof data === 'string') {
                frames.push(JSON.parse(data) as SentFrame)
            }
            send(data)
        }
        return socket
    }
}

type Order = { direction: 'asc' | 'desc'; nulls: 'first' | 'last' }

// The id of the word of number `index`: `w` and five digits (the id order is not the value order).
const wordId = (index: number) => testId(`w${String(index).padStart(5, '0')}`)
// A value that sorts as its number: `v` and five digits.
const valueOf = (index: number) => `v${String(index).padStart(5, '0')}`

/** The ids of `rows` in the order of the list: by value (text by code point, all ASCII here), nulls as `order` says, then by id. */
function sorted(rows: Iterable<Row>, order: Order): string[] {
    const sign = order.direction === 'asc' ? 1 : -1
    return [...rows]
        .sort((a, b) => {
            const x = a.value as string | null
            const y = b.value as string | null
            if (x === null || y === null) {
                if (x === y) return String(a.id) < String(b.id) ? -1 : 1
                return (x === null) === (order.nulls === 'first') ? -1 : 1
            }
            if (x !== y) return x < y ? -sign : sign
            return String(a.id) < String(b.id) ? -1 : 1
        })
        .map((row) => String(row.id))
}

/** A random number source with a seed, so that a failure can run again with the same changes. */
function seeded(seed: number): () => number {
    let state = seed >>> 0
    return () => {
        state = (state * 1664525 + 1013904223) >>> 0
        return state / 2 ** 32
    }
}

describe('an ordered live list past 1,000 rows on the real server', () => {
    let server: TestServer
    const connections: Connection[] = []
    let frames: SentFrame[] = []

    beforeEach(async () => {
        frames = []
        server = await startServer()
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    function open(name: string, record = false): Connection {
        const connection = connectAs(server, testId(name), { webSocketFactory: record ? recording(frames) : undefined })
        connections.push(connection)
        return connection
    }

    const wordSubs = () => frames.filter((frame) => frame.t === 'sub' && frame.collection === 'kinds/words')
    const liveSubs = () => frames.filter((frame) => frame.t === 'sub').length - frames.filter((frame) => frame.t === 'unsub').length

    /** Bob's connection with the rows written, in batches: it makes every change of a test. `rows` keeps what the server holds. */
    async function writer(rows: Map<string, Row>) {
        const bob = open('bob')
        const all = [...rows.values()]
        for (let start = 0; start < all.length; start += 500) {
            await bob.write(all.slice(start, start + 500).map((row) => ({ op: 'insert' as const, collection: 'kinds/words', row })))
        }
        return {
            insert: (row: Row) => {
                rows.set(String(row.id), row)
                return bob.write([{ op: 'insert', collection: 'kinds/words', row }])
            },
            update: (id: string, value: string | null) => {
                const row = rows.get(id)
                if (!row) throw new Error(`no row ${id}`)
                rows.set(id, { ...row, value })
                return bob.write([{ op: 'update', collection: 'kinds/words', id, set: { value } }])
            },
            remove: (id: string) => {
                rows.delete(id)
                return bob.write([{ op: 'delete', collection: 'kinds/words', id }])
            },
        }
    }

    /** `count` words with the values `v00000` and up, and `nulls` more words with a null value. */
    function words(count: number, nulls = 0): Map<string, Row> {
        const rows = new Map<string, Row>()
        for (let index = 0; index < count + nulls; index += 1) {
            rows.set(wordId(index), { id: wordId(index), user: null, value: index < count ? valueOf(index) : null })
        }
        return rows
    }

    /** Alice's list of words ordered by value, with `limit` rows, and helpers to grow it and to wait for it. */
    function list(limit: number, order: Order = { direction: 'asc', nulls: 'first' }) {
        const collection = createCollection(ferrobaseCollection({ connection: open('alice', true), package: 'kinds', collection: kinds.words }))
        const view = mounted(
            createLiveQueryCollection((q) =>
                q
                    .from({ word: collection })
                    .orderBy(({ word }) => word.value, order)
                    .limit(limit)
            )
        )
        const ids = () => view.toArray.map((row) => row.id)
        async function idle(): Promise<void> {
            for (;;) {
                const before = frames.length
                await waitFor(() => !collection.isLoadingSubset, 'the loads to settle', 60_000)
                await new Promise((resolve) => setTimeout(resolve, 0))
                if (!collection.isLoadingSubset && frames.length === before) {
                    return
                }
            }
        }
        /** The list shows the first `shown` ids of `expected`, and its loads have settled. */
        async function shows(expected: readonly string[], what: string): Promise<void> {
            await waitFor(
                () => JSON.stringify(ids()) === JSON.stringify(expected),
                () => `${what}: the list to show ${expected.length} rows from ${expected[0]} to ${expected.at(-1)} (it shows ${ids().length}, first difference at ${ids().findIndex((id, index) => id !== expected[index])})`,
                60_000
            )
            await idle()
            expect(view.status, what).not.toBe('error')
        }
        return { collection, view, ids, idle, shows }
    }

    /** No sub asked for more than 1000 rows (the server's limit), and none read the whole collection (a sub with no order). */
    function expectBoundedReads() {
        const subs = wordSubs()
        expect(
            subs.filter((frame) => !frame.orderBy),
            'a sub with no order reads every row'
        ).toEqual([])
        expect(subs.filter((frame) => (frame.limit ?? 0) > 1000)).toEqual([])
    }

    it('orderBy(value).limit(1001) shows the first 1,001 rows, and no sub asks for more than 1000 rows', async () => {
        const rows = words(1100)
        await writer(rows)
        const { view, shows } = list(1001)
        await view.preload()
        await shows(sorted(rows.values(), { direction: 'asc', nulls: 'first' }).slice(0, 1001), 'limit 1001')
        expectBoundedReads()
    })

    it('an infinite list grows by pages of 50 to 1,200 rows, then stays right through live inserts, moves and deletes inside and before its window', async () => {
        const order: Order = { direction: 'asc', nulls: 'first' }
        const rows = words(1300)
        const bob = await writer(rows)
        const { view, shows } = list(50, order)
        await view.preload()
        let limit = 50
        await shows(sorted(rows.values(), order).slice(0, limit), 'the first page')
        while (limit < 1200) {
            limit += 50
            await view.utils.setWindow({ offset: 0, limit })
            await shows(sorted(rows.values(), order).slice(0, limit), `a window of ${limit}`)
        }
        const grown = { subs: wordSubs().length, live: liveSubs() }
        const random = seeded(194)
        for (let step = 0; step < 40; step += 1) {
            const ids = sorted(rows.values(), order)
            const pick = ids[Math.floor(random() * Math.min(ids.length, limit))] ?? ''
            const kind = random()
            let what: string
            if (kind < 0.4) {
                await bob.remove(pick)
                what = `step ${step}: a delete inside the window`
            } else if (kind < 0.6) {
                // A move past the window's end, or to its start.
                const value = random() < 0.5 ? `z${step}` : `a${step}`
                await bob.update(pick, value)
                what = `step ${step}: a move to ${value}`
            } else {
                const index = 2000 + step
                const before = Math.floor(random() * limit)
                await bob.insert({ id: wordId(index), user: null, value: `${valueOf(before)}x` })
                what = `step ${step}: an insert inside the window`
            }
            await shows(sorted(rows.values(), order).slice(0, limit), what)
        }
        expectBoundedReads()
        // The windows doubled up to the 1,200 rows: 50, 50, 100, 200, 400, 800. The live changes were answered from the
        // live windows: a repair reads no prefix again, and at most a few windows of read-ahead came.
        expect(grown).toEqual({ subs: 6, live: 6 })
        expect(wordSubs().length - grown.subs).toBeLessThanOrEqual(2)
        expect(liveSubs()).toBeLessThanOrEqual(8)
    })

    it('a delete inside a list of 1,100 rows is repaired from the live windows with no sub; two lists of one order share the windows', async () => {
        const order: Order = { direction: 'asc', nulls: 'first' }
        const rows = words(1200)
        const bob = await writer(rows)
        const first = list(1100, order)
        await first.view.preload()
        await first.shows(sorted(rows.values(), order).slice(0, 1100), 'the first list')
        const second = createLiveQueryCollection((q) =>
            q
                .from({ word: first.collection })
                .orderBy(({ word }) => word.value, order)
                .limit(1100)
        )
        await mounted(second).preload()
        await waitFor(() => second.toArray.length === 1100, 'the second list to show 1,100 rows')
        await first.idle()
        // Two windows (1000 and 100 rows), shared by both lists.
        expect(wordSubs().length).toBe(2)
        const deleteAndCheck = async (index: number) => {
            await bob.remove(wordId(index))
            await first.shows(sorted(rows.values(), order).slice(0, 1100), `after the delete of ${index}`)
            await waitFor(() => JSON.stringify(second.toArray.map((row) => row.id)) === JSON.stringify(first.ids()), 'the second list to show the same rows')
            await first.idle()
        }
        // The chain holds exactly 1,100 rows, so the first delete adds one window of read-ahead after its end, for both
        // lists; no prefix is read again.
        await deleteAndCheck(500)
        expect(wordSubs().length).toBe(3)
        // The next deletes are served from the live windows.
        await deleteAndCheck(10)
        await deleteAndCheck(1050)
        expect(wordSubs().length).toBe(3)
        expectBoundedReads()
    })

    it('an infinite list of 110 pages of 10 rows holds fewer than 100 server subscriptions', async () => {
        const order: Order = { direction: 'asc', nulls: 'first' }
        const rows = words(1150)
        await writer(rows)
        const { view, shows } = list(10, order)
        await view.preload()
        for (let limit = 10; limit <= 1100; limit += 10) {
            if (limit > 10) {
                await view.utils.setWindow({ offset: 0, limit })
            }
            await shows(sorted(rows.values(), order).slice(0, limit), `a window of ${limit}`)
        }
        expectBoundedReads()
        // The live subscriptions of the one list: far below the connection's 100.
        expect(liveSubs()).toBeLessThan(20)
    })

    it('a descending list with nulls last grows past 1,000 rows into its nulls and stays right through a delete and a move', async () => {
        const order: Order = { direction: 'desc', nulls: 'last' }
        const rows = words(1100, 200)
        const bob = await writer(rows)
        const { view, shows } = list(300, order)
        await view.preload()
        for (let limit = 300; limit <= 1200; limit += 300) {
            if (limit > 300) {
                await view.utils.setWindow({ offset: 0, limit })
            }
            await shows(sorted(rows.values(), order).slice(0, limit), `a window of ${limit}`)
        }
        await bob.remove(wordId(1000))
        await shows(sorted(rows.values(), order).slice(0, 1200), 'after a delete')
        await bob.update(wordId(1250), 'a')
        await shows(sorted(rows.values(), order).slice(0, 1200), 'after a move past the end')
        expectBoundedReads()
    })

    it('a list with nulls last pages past 1,000 rows into its nulls, and every row shows once', async () => {
        const order: Order = { direction: 'asc', nulls: 'last' }
        const rows = words(1000, 150)
        await writer(rows)
        const { view, shows } = list(400, order)
        await view.preload()
        for (let limit = 400; limit <= 1150; limit += 250) {
            if (limit > 400) {
                await view.utils.setWindow({ offset: 0, limit })
            }
            await shows(sorted(rows.values(), order).slice(0, limit), `a window of ${limit}`)
        }
        expectBoundedReads()
    })
})
