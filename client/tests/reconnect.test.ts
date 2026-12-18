// Reconnect by sequence number against the real server (spec section 8, and the reconnect bullets of
// "Client" in section 15). Alice's connection goes through a TCP proxy (e2e/proxy.ts): `cut()` closes
// her socket from the server side, and `hold()` keeps her away while Bob changes rows. Every frame that
// she sends and receives is recorded through `webSocketFactory`. Each wait is on an event (a frame, a
// row, a status), never on a time.

import { createCollection, createLiveQueryCollection, eq } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import rules from './fixtures/rules/schema.ts'
import { type Proxy, startProxy } from '../../e2e/proxy.ts'
import { type Connection, connect, ferrobaseCollection, FerrobaseError, type Row, type WriteOp } from '../src/index.ts'
import { connectAs, mounted, note, testId, untilChanged, untilEvent, untilLoaded } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'
import { Gate } from './sockets.ts'

interface Frame {
    t: string
    id?: string
    sub?: string
    where?: unknown
    until?: unknown
    since?: number
    limit?: number
    /** The limits of a `ready`. */
    limits?: { maxSnapshotRows?: number }
}

// The row limit of the test server (`--row-limit`): the most rows of a snapshot and the most entries of a delta. Small, so
// that a test passes it with a few rows. Each test here holds at most a few dozen rows below it.
const ROW_LIMIT = 50

/** What `untilNoneCollectable` reads of a live query collection. */
interface Collectable {
    readonly subscriberCount: number
    readonly status: string
    on(event: 'status:change', listener: () => void): () => void
}

/** The frames of one socket: what the client sent and what it received, in order, and whether the socket closed. */
interface SocketLog {
    sent: Frame[]
    received: Frame[]
    closed: boolean
    /** Called after each received frame and after the close (`untilSocket`). */
    listeners: Set<() => void>
}

/** Resolves when `check` is true: at once, or after the received frame or the close of `log` that makes it true. */
function untilSocket(log: SocketLog, check: () => boolean): Promise<void> {
    if (check()) {
        return Promise.resolve()
    }
    return new Promise((resolve) => {
        const listener = () => {
            if (check()) {
                log.listeners.delete(listener)
                resolve()
            }
        }
        log.listeners.add(listener)
    })
}

/** 20 public notes named `n00` to `n19` with the titles `t` down to `a`, owned by bob. */
function twentyNotes(): Row[] {
    return Array.from({ length: 20 }, (_, index) => note(`n${String(index).padStart(2, '0')}`, 'bob', { title: String.fromCharCode('t'.charCodeAt(0) - index) }))
}

/** One frame in a few words, for a failure message: the direction, the type, the ids, an error's code and message, and the
 * number of rows (never the rows). */
function summary(direction: '>' | '<', frame: Frame): string {
    const full = frame as Frame & { code?: string; message?: string; seq?: number; agg?: string; rows?: unknown[]; ops?: unknown[]; deletes?: unknown[] }
    const parts = [direction, full.t]
    for (const [name, value] of [['id', full.id], ['sub', full.sub], ['agg', full.agg], ['seq', full.seq], ['since', full.since], ['code', full.code], ['message', full.message]] as const) {
        if (value !== undefined) parts.push(`${name}=${String(value)}`)
    }
    for (const [name, list] of [['rows', full.rows], ['ops', full.ops], ['deletes', full.deletes]] as const) {
        if (Array.isArray(list)) parts.push(`${name}=${list.length}`)
    }
    return parts.join(' ')
}

/** True when a `where` holds, at any depth, an equality on the field `title` (`{ title: { _eq: ... } }`): the
 * form of a tie load of the title window. */
function testsTitleEquality(where: unknown): boolean {
    if (Array.isArray(where)) {
        return where.some(testsTitleEquality)
    }
    if (where === null || typeof where !== 'object') {
        return false
    }
    const title = (where as Record<string, unknown>).title
    if (title !== null && typeof title === 'object' && '_eq' in title) {
        return true
    }
    return Object.values(where).some(testsTitleEquality)
}

const insertOps = (rows: Row[]): WriteOp[] => rows.map((row) => ({ op: 'insert', collection: 'notes/notes', row }))

describe('reconnect by sequence number on the real server', () => {
    let server: TestServer
    let proxy: Proxy
    const connections: Connection[] = []
    let sockets: SocketLog[] = []
    let reports: FerrobaseError[] = []

    beforeEach(async () => {
        sockets = []
        reports = []
        server = await startServer({ rowLimit: ROW_LIMIT })
        proxy = await startProxy(Number(new URL(server.url).port))
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await proxy.close()
        // Stopped before the check below: a failed check must not leave the server running.
        await server.stop()
        // Only the test that expects a refusal leaves a report; it empties the list.
        expect(reports, JSON.stringify(reports.map((error) => ({ code: error.code, message: error.message })))).toEqual([])
    })

    /** A socket factory that records each frame of each socket in `sockets`. */
    function recording(make: (url: string) => WebSocket = (url) => new WebSocket(url)): (url: string) => WebSocket {
        return (url) => {
            const socket = make(url)
            const log: SocketLog = { sent: [], received: [], closed: false, listeners: new Set() }
            sockets.push(log)
            const notify = () => {
                for (const listener of [...log.listeners]) {
                    listener()
                }
            }
            const send = socket.send.bind(socket)
            socket.send = (data) => {
                if (typeof data === 'string') {
                    log.sent.push(JSON.parse(data) as Frame)
                }
                send(data)
            }
            socket.addEventListener('message', (event) => {
                if (typeof event.data === 'string') {
                    log.received.push(JSON.parse(event.data) as Frame)
                    notify()
                }
            })
            socket.addEventListener('close', () => {
                log.closed = true
                notify()
            })
            return socket
        }
    }

    /** Alice, through the proxy, with every frame recorded, and every error that has no caller in `reports`. */
    function aliceThroughProxy(make?: (url: string) => WebSocket): Connection {
        const connection = connectAs(server, testId('alice'), { url: `ws://127.0.0.1:${proxy.port}/ws`, webSocketFactory: recording(make), onProtocolError: (error) => reports.push(error) })
        connections.push(connection)
        return connection
    }

    // A direct connection of the user named `name`: its user id is `testId(name)`.
    function direct(name: string): Connection {
        const connection = connectAs(server, testId(name))
        connections.push(connection)
        return connection
    }

    /** The log of the socket at `index`. */
    function socketAt(index: number): SocketLog {
        const log = sockets[index]
        if (!log) throw new Error(`no socket ${index}`)
        return log
    }

    /** Alice's views: every note, the public notes, and the first five by title. */
    function views(connection: Connection) {
        const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
        const all = mounted(createLiveQueryCollection((q) => q.from({ note: notes }).orderBy(({ note }) => note.id)))
        const publicNotes = mounted(
            createLiveQueryCollection((q) =>
                q
                    .from({ note: notes })
                    .where(({ note }) => eq(note.private, false))
                    .orderBy(({ note }) => note.id)
            )
        )
        const firstFive = mounted(
            createLiveQueryCollection((q) =>
                q
                    .from({ note: notes })
                    .orderBy(({ note }) => note.title)
                    .limit(5)
            )
        )
        const shown = () => ({
            all: all.toArray.map((row) => `${row.id}:${row.title}:${row.private}`),
            publicNotes: publicNotes.toArray.map((row) => `${row.id}:${row.title}`),
            firstFive: firstFive.toArray.map((row) => row.title),
        })
        const preload = () => Promise.all([all.preload(), publicNotes.preload(), firstFive.preload()])
        return { notes, all, publicNotes, firstFive, shown, preload }
    }

    /** The views of a new connection of the same user: what a fresh client shows now. */
    async function freshShown(): Promise<ReturnType<ReturnType<typeof views>['shown']>> {
        const fresh = views(direct('alice'))
        await fresh.preload()
        await untilLoaded(fresh.notes)
        return fresh.shown()
    }

    /** The resumed `sub` frames of a socket (those with `since`) and the type of the answer to each. */
    function resumedAnswers(log: SocketLog): { sub: Frame; answer: string | undefined }[] {
        return log.sent
            .filter((frame) => frame.t === 'sub' && frame.since !== undefined)
            .map((sub) => ({ sub, answer: log.received.find((frame) => (frame.t === 'delta' || frame.t === 'snapshot' || frame.t === 'error') && (frame.sub ?? frame.id) === sub.id)?.t }))
    }

    /** Every frame of every socket, each as a short summary, for a failure message. */
    function frames(): string {
        return JSON.stringify(sockets.map((socket) => [...socket.sent.map((frame) => summary('>', frame)), ...socket.received.map((frame) => summary('<', frame))]))
    }

    /** The `resumed` of the next `ready` of the connection. */
    function nextReady(connection: Connection): Promise<boolean> {
        const listen = connection.onReady
        if (!listen) throw new Error('the connection has no onReady')
        return new Promise((resolve) => {
            const stop = listen((resumed) => {
                stop()
                resolve(resumed)
            })
        })
    }

    /** Resolves when TanStack DB can collect none of `views`: each has a subscriber, or it was cleaned up already. */
    function untilNoneCollectable(views: readonly Collectable[]): Promise<void> {
        const done = () => views.every((view) => view.subscriberCount > 0 || view.status === 'cleaned-up')
        if (done()) return Promise.resolve()
        return new Promise((resolve) => {
            const stops = views.map((view) =>
                view.on('status:change', () => {
                    if (done()) {
                        for (const stop of stops) stop()
                        resolve()
                    }
                })
            )
        })
    }

    /** Every moment of the store, as the set of its ids after each change. */
    function watchIds(collection: { toArray: { id: string }[]; subscribeChanges(callback: () => void): { unsubscribe(): void } }) {
        const moments: Set<string>[] = []
        const subscription = collection.subscribeChanges(() => moments.push(new Set(collection.toArray.map((row) => row.id))))
        return { moments, stop: () => subscription.unsubscribe() }
    }

    it('a cut with changes in the gap: every resumed subscription gets a delta, the views equal a fresh client, and no held row is ever absent', async () => {
        const bob = direct('bob')
        await bob.write(insertOps(twentyNotes()))
        await direct('alice').write(insertOps([note('p1', 'alice', { title: 'mine', private: true })]))
        const alice = aliceThroughProxy()
        const mine = views(alice)
        await mine.preload()
        await untilChanged([mine.firstFive, mine.all], () => mine.shown().firstFive.join(' ') === 'a b c d e' && mine.shown().all.length === 21)
        await untilLoaded(mine.notes)
        const first = socketAt(0)
        const liveSubs = first.sent.filter((frame) => frame.t === 'sub').length
        const before = new Set(mine.notes.toArray.map((row) => row.id))
        const watch = watchIds(mine.notes)

        proxy.hold()
        proxy.cut()
        await untilSocket(first, () => first.closed)
        // In the gap: an insert before the window's end, an insert after it, an update of a title, a
        // public note that becomes private, and a delete inside the window and one outside it.
        await bob.write(insertOps([note('x1', 'bob', { title: 'bb' }), note('x2', 'bob', { title: 'zz' })]))
        await bob.write([{ op: 'update', collection: 'notes/notes', id: testId('n10'), set: { title: 'j2' } }])
        await bob.write([{ op: 'update', collection: 'notes/notes', id: testId('n05'), set: { private: true } }])
        await bob.write([
            { op: 'delete', collection: 'notes/notes', id: testId('n17') },
            { op: 'delete', collection: 'notes/notes', id: testId('n02') },
        ])
        const reconnected = nextReady(alice)
        proxy.release()

        expect(await reconnected).toBe(true)
        expect(sockets).toHaveLength(2)
        const second = socketAt(1)
        await untilSocket(second, () => resumedAnswers(second).every(({ answer }) => answer !== undefined))
        await untilChanged([mine.firstFive], () => mine.shown().firstFive.join(' ') === 'a b bb d e')
        await untilLoaded(mine.notes)
        watch.stop()

        // Each subscription that was live is resumed with since, and gets a delta, never a snapshot.
        const resumed = resumedAnswers(second)
        expect(resumed).toHaveLength(liveSubs)
        expect(resumed.map(({ answer }) => answer)).toEqual(resumed.map(() => 'delta'))
        // The window is sent again with its end and its number, not its limit; its tie load sends no sub.
        const window = resumed.find(({ sub }) => sub.until !== undefined)?.sub
        expect(window).toMatchObject({ until: { value: 'e' } })
        expect(window).not.toHaveProperty('limit')
        expect(second.sent.filter((frame) => frame.t === 'sub' && testsTitleEquality(frame.where))).toEqual([])

        expect(mine.shown()).toEqual(await freshShown())
        const after = new Set(mine.notes.toArray.map((row) => row.id))
        const kept = [...before].filter((id) => after.has(id))
        const flashes = watch.moments.filter((moment) => kept.some((id) => !moment.has(id)))
        expect(flashes).toEqual([])
        // The deleted notes and bob's note that became private left the store; the new notes are in it.
        expect(['n17', 'n02', 'n05'].map(testId).filter((id) => after.has(id))).toEqual([])
        expect(['x1', 'x2', 'p1'].map(testId).filter((id) => after.has(id))).toEqual(['x1', 'x2', 'p1'].map(testId))
    })

    it('a server restart on the same data directory gives deltas, and the views equal a fresh client', async () => {
        const bob = direct('bob')
        await bob.write(insertOps(twentyNotes()))
        const alice = aliceThroughProxy()
        const mine = views(alice)
        await mine.preload()
        await untilChanged([mine.all], () => mine.shown().all.length === 20)
        await untilLoaded(mine.notes)
        const first = socketAt(0)
        const liveSubs = first.sent.filter((frame) => frame.t === 'sub').length

        proxy.hold()
        const bobReady = nextReady(bob)
        await server.restart()
        await untilSocket(first, () => first.closed)
        await bobReady
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n18') }])
        await bob.write(insertOps([note('x1', 'bob', { title: 'aa' })]))
        // A slow restart can make a gap longer than `gcTime`: TanStack DB collects a view with no subscriber then, and a
        // view that goes in the gap is not resumed. Each view here is mounted, so none can be collected in the gap.
        const shownViews = [mine.all, mine.publicNotes, mine.firstFive]
        expect(shownViews.map((view) => view.subscriberCount > 0)).toEqual([true, true, true])
        // The forced form of a long gap: the gap lasts until no view can still be collected. With the views mounted, this
        // returns at once. Without `mounted`, it holds the gap until TanStack DB collects each view, and the check of the
        // resumed subs below fails (0 of 3), as before commit c6f3dad.
        await untilNoneCollectable(shownViews)
        const resumedReady = nextReady(alice)
        proxy.release()

        expect(await resumedReady).toBe(true)
        const last = sockets.at(-1)
        if (!last) throw new Error('no socket')
        // The connection sends every `sub` of the ready before it calls the ready's listeners.
        expect(resumedAnswers(last).length, frames()).toBe(liveSubs)
        // The answers are frames that the socket receives: wait on them.
        await untilSocket(last, () => resumedAnswers(last).every(({ answer }) => answer !== undefined))
        expect(resumedAnswers(last).map(({ answer }) => answer)).toEqual(resumedAnswers(last).map(() => 'delta'))
        await untilChanged([mine.firstFive], () => mine.shown().firstFive.join(' ') === 'a aa c d e')
        await untilLoaded(mine.notes)
        expect(mine.shown()).toEqual(await freshShown())
    })

    it('a write whose answer is lost when the server side closes the socket resolves once after the reconnect, and the row exists once', async () => {
        const gate = new Gate()
        gate.dropped.add('writeResult')
        gate.dropped.add('commit')
        const alice = aliceThroughProxy(gate.factory)
        const mine = views(alice)
        await mine.preload()
        let outcome: 'pending' | 'resolved' | FerrobaseError = 'pending'
        let settled = 0
        const result = alice.write(insertOps([note('w1', 'alice', { title: 'written' })])).then(
            () => {
                settled += 1
                outcome = 'resolved'
            },
            (error: FerrobaseError) => (outcome = error)
        )
        // The server committed: bob sees the row. Alice got no answer.
        const bob = views(direct('bob'))
        await bob.preload()
        await untilChanged([bob.all], () => bob.shown().all.some((row) => row.startsWith(`${testId('w1')}:`)))
        expect(outcome).toBe('pending')
        // Bob can see the row before the server sends Alice her answer: the answer must have come (and been dropped)
        // before the gate opens, else it reaches her on this socket and no write is sent again.
        await gate.untilDelivered(() => gate.droppedTypes.includes('writeResult'))

        gate.dropped.clear()
        proxy.cut()
        await result
        expect(outcome).toBe('resolved')
        expect(settled).toBe(1)
        const last = sockets.at(-1)
        // The resent write got the stored answer, and the resumed subscriptions got deltas.
        expect(last?.sent.filter((frame) => frame.t === 'write'), frames()).toHaveLength(1)
        expect(resumedAnswers(last ?? { sent: [], received: [], closed: false, listeners: new Set() }).every(({ answer }) => answer === 'delta'), frames()).toBe(true)
        await untilLoaded(mine.notes)
        expect(mine.shown().all.filter((row) => row.startsWith(`${testId('w1')}:`))).toEqual([`${testId('w1')}:written:false`])
        expect((await freshShown()).all.filter((row) => row.startsWith(`${testId('w1')}:`))).toEqual([`${testId('w1')}:written:false`])
    })

    it('a since sent for a dependent collection gets a snapshot, and the rows are replaced: a row deleted in the gap goes, a new one comes', async () => {
        const dave = direct('dave')
        const op = (collection: string, row: Row): WriteOp => ({ op: 'insert', collection: `rules/${collection}`, row })
        await dave.write([op('projects', { id: testId('p1'), name: 'One' }), op('projects', { id: testId('p2'), name: 'Two' })])
        await dave.write([op('members', { id: testId('m1'), project: testId('p1'), user: testId('alice') })])
        await dave.write([op('tasks', { id: testId('t1'), project: testId('p1'), title: 'First' }), op('tasks', { id: testId('t2'), project: testId('p1'), title: 'Second' })])
        const alice = aliceThroughProxy()
        const tasks = createCollection(ferrobaseCollection({ connection: alice, package: 'rules', collection: rules.tasks }))
        const all = mounted(createLiveQueryCollection((q) => q.from({ task: tasks }).orderBy(({ task }) => task.id)))
        await all.preload()
        const ids = () => all.toArray.map((row) => row.id).join(' ')
        await untilChanged([all], () => ids() === [testId('t1'), testId('t2')].join(' '))
        const first = socketAt(0)

        proxy.hold()
        proxy.cut()
        await untilSocket(first, () => first.closed)
        await dave.write([{ op: 'delete', collection: 'rules/tasks', id: testId('t1') }])
        await dave.write([op('tasks', { id: testId('t3'), project: testId('p1'), title: 'Third' }), op('tasks', { id: testId('t4'), project: testId('p2'), title: 'Not hers' })])
        const reconnected = nextReady(alice)
        proxy.release()

        await reconnected
        expect(sockets).toHaveLength(2)
        const second = socketAt(1)
        // The connection sends every `sub` of the ready before it calls the ready's listeners.
        expect(resumedAnswers(second)).toHaveLength(1)
        await untilSocket(second, () => resumedAnswers(second).every(({ answer }) => answer !== undefined))
        // The sub carried a number, and the server answered with a snapshot: the collection is dependent.
        expect(resumedAnswers(second).map(({ sub, answer }) => [typeof sub.since, answer])).toEqual([['number', 'snapshot']])
        await untilChanged([all], () => ids() === [testId('t2'), testId('t3')].join(' '))
        await untilLoaded(tasks)
        expect(all.toArray.map((row) => `${row.id}:${row.title}`)).toEqual([`${testId('t2')}:Second`, `${testId('t3')}:Third`])
    })

    it('a resumed subscription that the server refuses shows in health.failureReason; the status stays ready and the rows stay', async () => {
        const bob = direct('bob')
        await bob.write(insertOps(twentyNotes()))
        const alice = aliceThroughProxy()
        const notes = createCollection(ferrobaseCollection({ connection: alice, package: 'notes', collection: schema.notes }))
        const all = mounted(createLiveQueryCollection((q) => q.from({ note: notes })))
        await all.preload()
        await untilChanged([all], () => all.toArray.length === 20)
        const first = socketAt(0)
        // The server's row limit, from its `ready`: the delta and the snapshot limit have this one value.
        const limit = first.received.find((frame) => frame.t === 'ready')?.limits?.maxSnapshotRows
        expect(limit, 'the ready of the test server tells its row limit').toBe(ROW_LIMIT)
        const rows = limit ?? ROW_LIMIT

        proxy.hold()
        proxy.cut()
        await untilSocket(first, () => first.closed)
        // More changed rows than the delta limit: the delta falls back to a snapshot, which is above the
        // snapshot limit, so the server refuses the resumed sub with too_many_rows.
        await bob.write(insertOps(Array.from({ length: rows + 1 }, (_, index) => note(`b${String(index).padStart(5, '0')}`, 'bob'))))
        proxy.release()

        await untilEvent((listener) => notes.on('health:change', listener), () => notes.health.failureReason !== null)
        const cause = notes.health.failureReason?.cause
        // Each assertion prints what the test saw, so that a failure explains itself: built once, and each frame only as
        // a short summary (never its rows).
        const seen = JSON.stringify({
            cause: cause instanceof FerrobaseError ? { code: cause.code, message: cause.message } : String(cause),
            status: notes.status,
            rows: all.toArray.length,
            reports: reports.map((error) => ({ code: error.code, message: error.message })),
            sockets: sockets.map((socket) => [...socket.sent.map((frame) => summary('>', frame)), ...socket.received.map((frame) => summary('<', frame))]),
        })
        expect(cause instanceof FerrobaseError && cause.code === 'too_many_rows', seen).toBe(true)
        expect(notes.status, seen).toBe('ready')
        expect(all.toArray, seen).toHaveLength(20)
        const last = sockets.at(-1)
        expect(last && resumedAnswers(last).map(({ answer }) => answer), seen).toEqual(['error'])
        // An error that ends rows that the app shows is also reported to the connection.
        expect(reports.splice(0).map((error) => error.code), seen).toEqual(['too_many_rows'])
    })
})
