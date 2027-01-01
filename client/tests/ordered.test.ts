// Ordered and limited live queries against the real server (spec section 6, "The adapter", and the
// ordered bullets of "Client" in section 15). A second connection makes the changes; each test waits
// on the live query's result and on the adapter's loads, never on a time. The test counts the `sub`
// and `unsub` frames that the client sends through `webSocketFactory`.

import { createCollection, createLiveQueryCollection, eq, localOnlyCollectionOptions } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, ferrobaseCollection, FerrobaseError, type Row } from '../src/index.ts'
import type { Condition } from '../src/wire.ts'
import kinds from './fixtures/kinds/schema.ts'
import rules from './fixtures/rules/schema.ts'
import { connectAs, mounted, testId, untilChanged, waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

interface SentFrame {
    t: string
    id?: string
    where?: Condition | null
    limit?: number
    until?: unknown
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

/** 20 notes named `n00` to `n19` with the titles `t` down to `a`, owned by bob, all public. */
function twentyNotes(): Row[] {
    return Array.from({ length: 20 }, (_, index) => ({
        id: testId(`n${String(index).padStart(2, '0')}`),
        title: String.fromCharCode('t'.charCodeAt(0) - index),
        private: false,
        owner: testId('bob'),
    }))
}

describe('ordered and limited live queries on the real server', () => {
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

    // A connection of the user named `name`: its user id is `testId(name)`.
    function open(name: string, record = false): Connection {
        const connection = connectAs(server, testId(name), { webSocketFactory: record ? recording(frames) : undefined })
        connections.push(connection)
        return connection
    }

    const subFrames = () => frames.filter((frame) => frame.t === 'sub')
    const liveSubs = () => subFrames().length - frames.filter((frame) => frame.t === 'unsub').length

    /** Bob's connection, with the rows written: it makes every change of a test. */
    async function writer(rows: Row[], user = 'bob', collection = 'notes/notes'): Promise<Connection> {
        const connection = open(user)
        await connection.write(rows.map((row) => ({ op: 'insert' as const, collection, row })))
        return connection
    }

    /** Alice's notes, with the window of `limit` notes by title, and a wait for idle loads. */
    function firstNotes(limit: number) {
        const notes = createCollection(ferrobaseCollection({ connection: open('alice', true), package: 'notes', collection: schema.notes }))
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: notes })
                .orderBy(({ note }) => note.title)
                .limit(limit)
        )
        // The view is mounted when it loads (a subscriber starts its sync), and stays mounted until the end of the test.
        const preload = () => mounted(view).preload()
        const titles = () => view.toArray.map((row) => row.title).join(' ')
        // No load in flight, and a turn of the event loop starts no new load or frame: core starts the
        // tie load of a page when the page's load settles.
        async function idle(): Promise<void> {
            for (;;) {
                const before = frames.length
                await waitFor(() => !notes.isLoadingSubset, 'the loads to settle')
                await new Promise((resolve) => setTimeout(resolve, 0))
                if (!notes.isLoadingSubset && frames.length === before) {
                    return
                }
            }
        }
        async function shows(expected: string): Promise<void> {
            await waitFor(() => titles() === expected, `the window to show "${expected}" (it shows "${titles()}")`)
            await idle()
        }
        return { notes, view, preload, titles, shows, idle }
    }

    it('a window of 5 shows the right rows while another connection inserts before and after its end, moves a row across it and deletes inside it', async () => {
        const bob = await writer(twentyNotes())
        const { notes, preload, shows } = firstNotes(5)
        await preload()
        await shows('a b c d e')

        await bob.write([{ op: 'insert', collection: 'notes/notes', row: { id: testId('x1'), title: 'bb', private: false, owner: testId('bob') } }])
        await shows('a b bb c d')
        await bob.write([{ op: 'insert', collection: 'notes/notes', row: { id: testId('x2'), title: 'zz', private: false, owner: testId('bob') } }])
        // `a` (n19) moves past the end, then back before it.
        await bob.write([{ op: 'update', collection: 'notes/notes', id: testId('n19'), set: { title: 'zz2' } }])
        await shows('b bb c d e')
        await bob.write([{ op: 'update', collection: 'notes/notes', id: testId('n19'), set: { title: 'a0' } }])
        await shows('a0 b bb c d')
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n17') }])
        await shows('a0 b bb d e')
        // The insert after the end reached no window of alice.
        expect(notes.has(testId('x2'))).toBe(false)
    })

    it('a delete of 2 rows in a window of 5: core repairs the window by itself, with one sub for each repair; a move to 10 rows sends one cursor sub', async () => {
        const bob = await writer(twentyNotes())
        const { view, preload, shows } = firstNotes(5)
        await preload()
        await shows('a b c d e')
        const steady = { subs: subFrames().length, live: liveSubs() }

        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n17') }])
        await shows('a b d e f')
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n16') }])
        await shows('a b e f g')
        const afterTwoDeletes = { subs: subFrames().length, live: liveSubs(), limits: subFrames().map((frame) => frame.limit) }

        const before = subFrames().length
        await view.utils.setWindow({ offset: 0, limit: 10 })
        await shows('a b e f g h i j k l')
        const moved = subFrames().slice(before)
        const afterMove = { subs: subFrames().length, live: liveSubs() }

        // The repairs are served from the live windows (lane g194). The first delete leaves 4 rows, so the repair adds
        // one window after `e`, which reads ahead by the 4 rows the chain holds (f g h i); the second delete leaves 7.
        expect(steady).toEqual({ subs: 1, live: 1 })
        expect(afterTwoDeletes).toEqual({ subs: 2, live: 2, limits: [5, 4] })
        // The move to 10 rows is a cursor page after `g` of 5 rows; the chain holds h and i after it, so one window after
        // `i` comes, of 7 rows (the rows the chain holds).
        expect(moved).toHaveLength(1)
        expect(moved[0]?.where).toEqual({ title: { _gt: 'i' } })
        expect(moved[0]?.limit).toBe(7)
        expect(afterMove).toEqual({ subs: 3, live: 3 })
    })

    it('10 deletes in a window of 5, one at a time: the window stays right, and the chain adds a window only when it runs short', async () => {
        const bob = await writer(twentyNotes())
        const { view, preload, shows, idle } = firstNotes(5)
        await preload()
        await shows('a b c d e')
        for (let deleted = 0; deleted < 10; deleted += 1) {
            const third = view.toArray[2]
            if (!third) throw new Error('the window has fewer than 3 rows')
            await bob.write([{ op: 'delete', collection: 'notes/notes', id: third.id }])
            await waitFor(() => view.toArray.length === 5 && !view.toArray.some((row) => row.id === third.id), `the window without ${third.title}`)
            await idle()
        }
        await shows('a b m n o')
        // The repairs are served from the live windows: a window of read-ahead comes only when the chain runs short, so
        // 10 deletes take 3 more windows (4, 8 and the open rest of the 20 rows), all live.
        const measured = { subs: subFrames().length, live: liveSubs() }
        expect(measured).toEqual({ subs: 4, live: 4 })
    })

    it('a shared window: two live queries hold one window; after deletes inside it each repairs, and a later query gets the full limit', async () => {
        const bob = await writer(twentyNotes())
        const { notes, preload, shows, idle } = firstNotes(5)
        const window5 = () =>
            mounted(
                createLiveQueryCollection((q) =>
                    q
                        .from({ note: notes })
                        .orderBy(({ note }) => note.title)
                        .limit(5)
                )
            )
        const titlesOf = (live: ReturnType<typeof window5>) => live.toArray.map((row) => row.title).join(' ')
        await preload()
        await shows('a b c d e')
        const second = window5()
        await second.preload()
        await waitFor(() => titlesOf(second) === 'a b c d e', `the second query to show "a b c d e" (it shows "${titlesOf(second)}")`)
        await idle()
        // The second query joins the live window: no new sub.
        expect(subFrames()).toHaveLength(1)

        for (const [name, expected] of [['n17', 'a b d e f'], ['n16', 'a b e f g']] as const) {
            await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId(name) }])
            await shows(expected)
            await waitFor(() => titlesOf(second) === expected, `the second query to show "${expected}" (it shows "${titlesOf(second)}")`)
            await idle()
        }
        // Each query repairs its own window after each delete (fact E), and the live chain serves both: the first
        // repair adds one window of read-ahead after `e` (4 rows), and every other repair needs no sub.
        expect({ subs: subFrames().length, live: liveSubs(), limits: subFrames().map((frame) => frame.limit) }).toEqual({ subs: 2, live: 2, limits: [5, 4] })

        const third = window5()
        await third.preload()
        await waitFor(() => titlesOf(third) === 'a b e f g', `the third query to show "a b e f g" (it shows "${titlesOf(third)}")`)
        await idle()
        // The third query joins the chain, which holds 7 rows: no sub.
        expect(subFrames()).toHaveLength(2)
    })

    it('ties at the end: the window holds every row of the end value', async () => {
        const rows: Row[] = ['a', 'b', 'c', 'd', 'e', 'e', 'e', 'f'].map((title, index) => ({ id: testId(`t${index}`), title, private: false, owner: testId('bob') }))
        const bob = await writer(rows)
        const { notes, preload, shows } = firstNotes(5)
        await preload()
        await shows('a b c d e')
        // The view can show "e" with one of the three rows; the tie load brings the others.
        await waitFor(() => ['t4', 't5', 't6'].every((name) => notes.has(testId(name))), 'the store to hold t4, t5 and t6')
        expect(notes.has(testId('t7'))).toBe(false)
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('t0') }])
        await shows('b c d e e')
    })

    it('a tie load after the window\'s end in the server\'s text order loads its rows, though JavaScript\'s order puts its value before the end', async () => {
        // The server orders by UTF-8 bytes, so its window of 5 ends at U+FF5E and holds no U+1F600 row.
        // JavaScript puts U+1F600 first, so the view shows the row that the id query loaded as the fifth
        // row, and core loads the tie of U+1F600. That load must reach the server for the second row.
        const rows: Row[] = ['a', 'b', 'c', 'd', '\uFF5E', '\u{1F600}', '\u{1F600}'].map((title, index) => ({ id: testId(`u${index}`), title, private: false, owner: testId('bob') }))
        await writer(rows)
        const { notes, preload, shows } = firstNotes(5)
        const one = createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => eq(note.id, testId('u5'))))
        await one.preload()
        await waitFor(() => notes.has(testId('u5')), 'the id query to load u5')
        await preload()
        await shows('a b c d \u{1F600}')
        // The view can show the fifth row with u5 alone; the tie load brings u6.
        await waitFor(() => notes.has(testId('u6')), 'the tie load to bring u6')
    })

    it('a hidden field sorts as null: erin, who cannot read the salary of frank\'s rows, sees them first', async () => {
        const staff = [
            { id: testId('s1'), title: 'one', owner: testId('erin'), salary: 10 },
            { id: testId('s2'), title: 'two', owner: testId('frank'), salary: 5 },
            { id: testId('s3'), title: 'three', owner: testId('frank'), salary: 1 },
            { id: testId('s4'), title: 'four', owner: testId('erin'), salary: 20 },
            { id: testId('s5'), title: 'five', owner: testId('frank'), salary: null },
        ]
        await writer(staff, 'dave', 'rules/staff')
        const bySalary = (user: string) => {
            const rows = createCollection(ferrobaseCollection({ connection: open(user), package: 'rules', collection: rules.staff }))
            return createLiveQueryCollection((q) =>
                q
                    .from({ row: rows })
                    .orderBy(({ row }) => row.salary)
                    .limit(4)
            )
        }
        const erins = bySalary('erin')
        const daves = bySalary('dave')
        await erins.preload()
        await daves.preload()
        const idsOf = (live: typeof erins) => live.toArray.map((row) => row.id)
        // Frank's three rows are null for erin, so they come first (in any order); then erin's own lowest salary.
        const franks = [testId('s2'), testId('s3'), testId('s5')].sort().join(' ')
        await waitFor(
            () => idsOf(erins).length === 4 && [...idsOf(erins).slice(0, 3)].sort().join(' ') === franks && idsOf(erins)[3] === testId('s1'),
            `erin's window to hold frank's rows, then s1 (it holds ${idsOf(erins).join(' ')})`
        )
        // Dave, an admin, reads every salary: null first, then by value.
        const daveOrder = [testId('s5'), testId('s3'), testId('s2'), testId('s1')].join(' ')
        await waitFor(() => idsOf(daves).join(' ') === daveOrder, `dave's window to hold s5 s3 s2 s1 (it holds ${idsOf(daves).join(' ')})`)
    })

    it('paging over a sort field with nulls gives each row one time, in each direction and with nulls first and last', async () => {
        // Spec 7.4, proof 7: 3 rows with a null value and 6 with a value, with ties.
        const values = [null, null, null, 'a', 'a', 'b', 'c', 'c', 'd']
        const rows = values.map((value, index) => ({ id: testId(`w${index}`), user: null, value }))
        await writer(rows, 'bob', 'kinds/words')
        const local = createCollection(localOnlyCollectionOptions({ getKey: (row: (typeof rows)[number]) => row.id, initialData: rows }))
        const orders = [
            { direction: 'asc', nulls: 'first' },
            { direction: 'asc', nulls: 'last' },
            { direction: 'desc', nulls: 'first' },
            { direction: 'desc', nulls: 'last' },
        ] as const
        for (const order of orders) {
            const subsBefore = subFrames().length
            // A new connection and collection for each order: each order pages from an empty store.
            const words = createCollection(ferrobaseCollection({ connection: open('alice', true), package: 'kinds', collection: kinds.words }))
            const view = createLiveQueryCollection((q) =>
                q
                    .from({ word: words })
                    .orderBy(({ word }) => word.value, order)
                    .limit(2)
            )
            const expected = createLiveQueryCollection((q) => q.from({ word: local }).orderBy(({ word }) => word.value, order))
            await view.preload()
            await expected.preload()
            const idsOf = () => view.toArray.map((row) => row.id)
            expect(expected.toArray).toHaveLength(rows.length)
            for (let limit = 2; ; limit += 2) {
                if (limit > 2) {
                    await view.utils.setWindow({ offset: 0, limit })
                }
                const shown = Math.min(limit, rows.length)
                await untilChanged([view], () => view.toArray.length === shown)
                expect(idsOf(), `${order.direction} nulls ${order.nulls}, limit ${limit}: a prefix of the order`).toEqual(expected.toArray.slice(0, shown).map((row) => row.id))
                if (shown === rows.length) {
                    break
                }
            }
            // The pages came from the server: the first window and at least one more.
            expect(subFrames().length - subsBefore, `${order.direction} nulls ${order.nulls}: subs`).toBeGreaterThan(1)
            expect(expected.toArray).toHaveLength(rows.length)
            expect(idsOf(), `${order.direction} nulls ${order.nulls}`).toEqual(expected.toArray.map((row) => row.id))
        }
    })

    it('a locale order fails with unsupported_order and sends no sub', async () => {
        await writer(twentyNotes())
        const notes = createCollection(ferrobaseCollection({ connection: open('alice', true), package: 'notes', collection: schema.notes }))
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: notes })
                .orderBy(({ note }) => note.title, { direction: 'asc', stringSort: 'locale' })
                .limit(5)
        )
        await expect(view.preload()).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_order' && error.message.includes('"title"'))
        expect(subFrames()).toEqual([])
    })
})
