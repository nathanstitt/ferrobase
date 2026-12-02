// Ordered and limited live queries against the real server (spec section 6, "The adapter", and the
// ordered bullets of "Client" in section 15). A second connection makes the changes; each test waits
// on the live query's result and on the adapter's loads, never on a time. The test counts the `sub`
// and `unsub` frames that the client sends through `webSocketFactory`.

import { createCollection, createLiveQueryCollection } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, type Expr, ferrobaseCollection, FerrobaseError, type Row } from '../src/index.ts'
import rules from './fixtures/rules/schema.ts'
import { waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

interface SentFrame {
    t: string
    id?: string
    where?: Expr | null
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

/** 20 notes `n00` to `n19` with the titles `t` down to `a`, owned by bob, all public. */
function twentyNotes(): Row[] {
    return Array.from({ length: 20 }, (_, index) => ({
        id: `n${String(index).padStart(2, '0')}`,
        title: String.fromCharCode('t'.charCodeAt(0) - index),
        private: false,
        owner: 'bob',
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

    function open(userId: string, record = false): Connection {
        const connection = connect({ url: server.wsUrl, userId, webSocketFactory: record ? recording(frames) : undefined })
        connections.push(connection)
        return connection
    }

    const subFrames = () => frames.filter((frame) => frame.t === 'sub')
    const liveSubs = () => subFrames().length - frames.filter((frame) => frame.t === 'unsub').length

    /** Bob's connection, with the rows written: it makes every change of a test. */
    async function writer(rows: Row[], userId = 'bob', collection = 'notes/notes'): Promise<Connection> {
        const connection = open(userId)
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
        return { notes, view, titles, shows, idle }
    }

    it('a window of 5 shows the right rows while another connection inserts before and after its end, moves a row across it and deletes inside it', async () => {
        const bob = await writer(twentyNotes())
        const { notes, view, shows } = firstNotes(5)
        await view.preload()
        await shows('a b c d e')

        await bob.write([{ op: 'insert', collection: 'notes/notes', row: { id: 'x1', title: 'bb', private: false, owner: 'bob' } }])
        await shows('a b bb c d')
        await bob.write([{ op: 'insert', collection: 'notes/notes', row: { id: 'x2', title: 'zz', private: false, owner: 'bob' } }])
        // `a` (n19) moves past the end, then back before it.
        await bob.write([{ op: 'update', collection: 'notes/notes', id: 'n19', set: { title: 'zz2' } }])
        await shows('b bb c d e')
        await bob.write([{ op: 'update', collection: 'notes/notes', id: 'n19', set: { title: 'a0' } }])
        await shows('a0 b bb c d')
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: 'n17' }])
        await shows('a0 b bb d e')
        // The insert after the end reached no window of alice.
        expect(notes.has('x2')).toBe(false)
    })

    it('a delete of 2 rows in a window of 5: core repairs the window by itself, with one sub for each repair; a move to 10 rows sends one cursor sub', async () => {
        const bob = await writer(twentyNotes())
        const { view, shows } = firstNotes(5)
        await view.preload()
        await shows('a b c d e')
        const steady = { subs: subFrames().length, live: liveSubs() }

        await bob.write([{ op: 'delete', collection: 'notes/notes', id: 'n17' }])
        await shows('a b d e f')
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: 'n16' }])
        await shows('a b e f g')
        const afterTwoDeletes = { subs: subFrames().length, live: liveSubs(), limits: subFrames().map((frame) => frame.limit) }

        const before = subFrames().length
        await view.utils.setWindow({ offset: 0, limit: 10 })
        await shows('a b e f g h i j k l')
        const moved = subFrames().slice(before)
        const afterMove = { subs: subFrames().length, live: liveSubs() }

        expect(steady).toEqual({ subs: 1, live: 1 })
        expect(afterTwoDeletes).toEqual({ subs: 3, live: 1, limits: [5, 5, 5] })
        expect(moved).toHaveLength(1)
        expect(moved[0]?.where).toEqual({ gt: [{ field: 'title' }, { value: 'g' }] })
        expect(moved[0]?.limit).toBe(5)
        expect(afterMove).toEqual({ subs: 4, live: 2 })
    })

    it('10 deletes in a window of 5, one at a time: the window stays right, and one server subscription stays live', async () => {
        const bob = await writer(twentyNotes())
        const { view, shows, idle } = firstNotes(5)
        await view.preload()
        await shows('a b c d e')
        for (let deleted = 0; deleted < 10; deleted += 1) {
            const third = view.toArray[2]
            if (!third) throw new Error('the window has fewer than 3 rows')
            await bob.write([{ op: 'delete', collection: 'notes/notes', id: third.id }])
            await waitFor(() => view.toArray.length === 5 && !view.toArray.some((row) => row.id === third.id), `the window without ${third.title}`)
            await idle()
        }
        await shows('a b m n o')
        const measured = { subs: subFrames().length, live: liveSubs() }
        expect(measured).toEqual({ subs: 11, live: 1 })
    })

    it('a shared window: two live queries hold one window; after deletes inside it each repairs, and a later query gets the full limit', async () => {
        const bob = await writer(twentyNotes())
        const { notes, view, shows, idle } = firstNotes(5)
        const window5 = () =>
            createLiveQueryCollection((q) =>
                q
                    .from({ note: notes })
                    .orderBy(({ note }) => note.title)
                    .limit(5)
            )
        const titlesOf = (live: ReturnType<typeof window5>) => live.toArray.map((row) => row.title).join(' ')
        await view.preload()
        await shows('a b c d e')
        const second = window5()
        await second.preload()
        await idle()
        // The second query joins the live window: no new sub.
        expect(subFrames()).toHaveLength(1)
        expect(titlesOf(second)).toBe('a b c d e')

        for (const [id, expected] of [['n17', 'a b d e f'], ['n16', 'a b e f g']] as const) {
            await bob.write([{ op: 'delete', collection: 'notes/notes', id }])
            await shows(expected)
            await waitFor(() => titlesOf(second) === expected, `the second query to show "${expected}" (it shows "${titlesOf(second)}")`)
            await idle()
        }
        // Each query repairs its own window after each delete (fact E): 2 repairs each, all with limit 5.
        // The shared window ends when both have released it; each query keeps its last repair.
        expect({ subs: subFrames().length, live: liveSubs(), limits: subFrames().map((frame) => frame.limit) }).toEqual({ subs: 5, live: 2, limits: [5, 5, 5, 5, 5] })

        const third = window5()
        await third.preload()
        await waitFor(() => titlesOf(third) === 'a b e f g', `the third query to show "a b e f g" (it shows "${titlesOf(third)}")`)
        await idle()
        expect(subFrames()).toHaveLength(6)
        expect(subFrames().at(-1)?.limit).toBe(5)
    })

    it('ties at the end: the window holds every row of the end value', async () => {
        const rows: Row[] = ['a', 'b', 'c', 'd', 'e', 'e', 'e', 'f'].map((title, index) => ({ id: `t${index}`, title, private: false, owner: 'bob' }))
        const bob = await writer(rows)
        const { notes, view, shows } = firstNotes(5)
        await view.preload()
        await shows('a b c d e')
        expect(['t4', 't5', 't6'].every((id) => notes.has(id))).toBe(true)
        expect(notes.has('t7')).toBe(false)
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: 't0' }])
        await shows('b c d e e')
    })

    it('a hidden field sorts as null: erin, who cannot read the salary of frank\'s rows, sees them first', async () => {
        const staff = [
            { id: 's1', title: 'one', owner: 'erin', salary: 10 },
            { id: 's2', title: 'two', owner: 'frank', salary: 5 },
            { id: 's3', title: 'three', owner: 'frank', salary: 1 },
            { id: 's4', title: 'four', owner: 'erin', salary: 20 },
            { id: 's5', title: 'five', owner: 'frank', salary: null },
        ]
        await writer(staff, 'dave', 'rules/staff')
        const bySalary = (userId: string) => {
            const rows = createCollection(ferrobaseCollection({ connection: open(userId), package: 'rules', collection: rules.staff }))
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
        await waitFor(() => erins.toArray.length === 4 && daves.toArray.length === 4, 'both windows')
        // Frank's three rows are null for erin, so they come first; then erin's own lowest salary.
        expect(new Set(erins.toArray.slice(0, 3).map((row) => row.id))).toEqual(new Set(['s2', 's3', 's5']))
        expect(erins.toArray[3]?.id).toBe('s1')
        // Dave, an admin, reads every salary: null first, then by value.
        expect(daves.toArray.map((row) => row.id)).toEqual(['s5', 's3', 's2', 's1'])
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
