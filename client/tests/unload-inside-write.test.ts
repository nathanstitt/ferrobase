// A load or an unload that TanStack DB calls inside a store write of this client: an app's change callback (TanStack
// DB runs it during the write) ends a subscription or starts one, and the collection gets `unloadSubset` (or
// `loadSubset`) at once, inside the write. The first part runs on a fake socket, so that each frame and its order is
// exact; the second part runs against the real server.

import { createLiveQueryCollection, eq } from '@tanstack/db'
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, type FerrobaseError, type Row } from '../src/index.ts'
import { Recovery } from '../src/recovery.ts'
import { registryOf } from '../src/registry.ts'
import { type CollectionWrite, SubsetRows } from '../src/subset-rows.ts'
import { type FakeSocket, fakeSockets, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { FrameGate } from './frame-gate.ts'
import { nameOf, testId, untilChanged } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

const NOTES = 'expand/notes'
const AUTHORS = 'expand/authors'
const COMMENTS = 'expand/comments'

interface SubFrame {
    t: 'sub'
    id: string
    collection: string
    where: unknown
    since?: number
    keys?: { field: string; values: string[] }
    expand?: string[]
}

const author = (name: string, version = 1): Row => ({ id: testId(name), name: name.toUpperCase(), user: null, _version: version })
const comment = (name: string, noteName: string, authorName: string | null, version = 1): Row => ({
    id: testId(name),
    note: testId(noteName),
    author: authorName === null ? null : testId(authorName),
    body: `body ${name}`,
    _version: version,
})
const note = (name: string, authorName: string | null = null, version = 1): Row => ({
    id: testId(name),
    title: `Note ${name}`,
    author: authorName === null ? null : testId(authorName),
    parent: null,
    _version: version,
})

/** The names of the ids that a collection's store holds, sorted. */
function names(collection: { keys(): Iterable<string | number> }): string[] {
    return [...collection.keys()].map((key) => nameOf(String(key))).sort()
}

type Change = { type: string; key: string }

interface Watched {
    subscribeChanges(callback: (changes: { type: string; key: string | number }[]) => void, options?: { includeInitialState?: boolean }): { unsubscribe(): void }
}

/**
 * A change subscription that runs `inside` once, in its change callback, at the first change for which `when` is
 * true; `inside` gets the subscription. With the initial state (the default) it loads the collection on demand.
 * `ran` resolves when `inside` has run, with what `inside` gave back.
 */
function onChange<T>(collection: Watched, when: (changes: Change[]) => boolean, inside: (subscription: { unsubscribe(): void }) => T, includeInitialState = true) {
    let done = false
    let resolve: (value: T) => void = () => {}
    const ran = new Promise<T>((settle) => {
        resolve = settle
    })
    const holder: { subscription: { unsubscribe(): void } | null } = { subscription: null }
    holder.subscription = collection.subscribeChanges(
        (changes) => {
            if (done || !when(changes.map((change) => ({ type: change.type, key: nameOf(String(change.key)) })))) {
                return
            }
            done = true
            if (holder.subscription === null) {
                throw new Error('the callback ran inside subscribeChanges')
            }
            resolve(inside(holder.subscription))
        },
        { includeInitialState }
    )
    return { subscription: holder.subscription, ran }
}

const has = (type: string, key: string) => (changes: Change[]) => changes.some((change) => change.type === type && change.key === key)

// How many `SubsetRows.change` calls (the store write of a holder change) are open now.
let changeDepth = 0
const change = SubsetRows.prototype.change

// Every microtask of this turn and the next macrotask have run.
const turn = () => new Promise<void>((resolve) => setImmediate(resolve))

describe('a load or an unload inside a store write, on a fake socket', () => {
    const connections: Connection[] = []

    // The errors that reach the host as uncaught (TanStack DB reports a throw of `unloadSubset` so).
    const uncaught: unknown[] = []
    const onUncaught = (error: unknown) => uncaught.push(error)

    beforeAll(() => {
        SubsetRows.prototype.change = function <R>(this: SubsetRows, compute: () => CollectionWrite[], store: (writes: CollectionWrite[]) => R): R {
            changeDepth += 1
            try {
                return change.call(this, compute, store) as R
            } finally {
                changeDepth -= 1
            }
        }
    })

    afterAll(() => {
        SubsetRows.prototype.change = change
    })

    beforeEach(() => {
        uncaught.length = 0
        process.on('uncaughtException', onUncaught)
    })

    afterEach(() => {
        process.off('uncaughtException', onUncaught)
        vi.restoreAllMocks()
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    // `wrap` gives the collections a wrapper of the connection.
    function setup(wrap: (connection: Connection) => Connection = (connection) => connection) {
        const fakes = fakeSockets()
        const reported: FerrobaseError[] = []
        const real = connect({ url: 'ws://fake/ws', userId: testId('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => reported.push(error), random: () => 0.5 })
        connections.push(real)
        const connection = wrap(real)
        const socket = (): FakeSocket => {
            const found = fakes.sockets.at(-1)
            if (!found) throw new Error('no socket')
            return found
        }
        socket().fireOpen()
        socket().receive(ready())
        const authors = createFerrobaseCollection({ connection, package: 'expand', collection: schema.authors })
        const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
        const comments = createFerrobaseCollection({ connection, package: 'expand', collection: schema.comments })
        const filing = registryOf(connection).filing
        /** The holders of the rows of a collection's holder table. */
        const holders = (address: string) => registryOf(connection).target(address)?.rows()?.holders() ?? []
        const subs = () => socket().frames().filter((frame) => frame.t === 'sub') as unknown as SubFrame[]
        const unsubs = () => socket().frames().filter((frame) => frame.t === 'unsub').map((frame) => frame.id)
        /** The next `sub` frame that `match` takes, from index `from` of the frames sent. */
        const nextSub = async (match: (frame: SubFrame) => boolean, from = 0) =>
            (await socket().sentFrame((frame) => frame.t === 'sub' && match(frame as unknown as SubFrame), from)) as unknown as SubFrame
        /** The frames that the client sent on the last socket, from index `from`, in short (no `hello`, no `ping`). */
        const wire = (from = 0) =>
            socket()
                .sent.slice(from)
                .map((text) => JSON.parse(text) as Record<string, unknown>)
                .filter((frame) => frame.t !== 'hello' && frame.t !== 'ping')
                .map((frame) => {
                    const values = (list: unknown) => (Array.isArray(list) ? list.map((value) => nameOf(String(value))).join(',') : '')
                    if (frame.t === 'sub') return `sub ${String(frame.id)} ${String(frame.collection)}${frame.keys === undefined ? '' : ` keys ${values((frame.keys as { values: unknown }).values)}`}`
                    if (frame.t === 'keys') return `keys ${String(frame.sub)}${frame.add === undefined ? '' : ` +${values(frame.add)}`}${frame.remove === undefined ? '' : ` -${values(frame.remove)}`}`
                    return `${String(frame.t)} ${String(frame.id ?? frame.sub ?? '')}`
                })
        /** Where a callback runs: in the store write of a holder change, in a pass of the filing. */
        const where = () => ({ inChange: changeDepth > 0, inPass: filing.active })
        /** The internal records of the filing (no problem, nothing left), and its state. */
        const records = () => ({ problems: filing.consistencyProblems(), leftovers: filing.leftovers(), state: filing.state })
        /** The socket drops; the client opens the next one at once (its back-off timer runs on a fake clock). */
        const reconnect = (seq: number) => {
            vi.useFakeTimers({ toFake: ['setTimeout'] })
            try {
                socket().fireClose()
                vi.runOnlyPendingTimers()
            } finally {
                vi.useRealTimers()
            }
            socket().fireOpen()
            socket().receive(ready(seq, 'a'.repeat(32), true))
        }
        return { connection, socket, authors, notes, comments, filing, holders, subs, unsubs, nextSub, where, reported, records, reconnect, wire }
    }

    const EMPTY = { problems: [], leftovers: { sets: 0, total: 0, loads: 0, valueOf: 0, rowsOf: 0, waiters: 0, skipped: 0, refused: 0, filedAt: 0, ledger: 0, waiting: 0 }, state: 'idle' }

    /** What every test checks at its end: no error reached the app or the host. */
    function noErrors(s: ReturnType<typeof setup>) {
        expect({ reported: s.reported.map((error) => error.code), uncaught }).toEqual({ reported: [], uncaught: [] })
    }

    it('a subscription that ends inside its own change callback during the write of its snapshot: no handler_failed, no recovery, its rows leave, its unsub goes out', async () => {
        const s = setup()
        const from = s.socket().sent.length
        const watch = onChange(s.notes, has('insert', 'n1'), (subscription) => {
            const at = s.where()
            subscription.unsubscribe()
            return at
        })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1')], seq: 3 })
        expect(await watch.ran).toEqual({ inChange: true, inPass: true })
        await turn()
        noErrors(s)
        expect(s.wire()).toEqual([`sub ${sub.id} ${NOTES}`, `unsub ${sub.id}`])
        expect(names(s.notes)).toEqual([])
        expect(s.subs().length).toBe(1)
        expect(s.records()).toEqual(EMPTY)
    })

    it('a release after the write that throws goes through the guard of the pass: handler_failed once, a recovery, not an uncaught error; the recovery lets go of the rows', async () => {
        const s = setup()
        const from = s.socket().sent.length
        const watch = onChange(s.notes, has('insert', 'n1'), (subscription) => {
            // The store refuses the release of the ended subscription once.
            vi.spyOn(SubsetRows.prototype, 'release').mockImplementationOnce(() => {
                throw new Error('the store refuses once')
            })
            subscription.unsubscribe()
        })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1')], seq: 3 })
        await watch.ran
        await s.filing.idle()
        await turn()
        expect({ reported: s.reported.map((error) => error.code), uncaught }).toEqual({ reported: ['handler_failed'], uncaught: [] })
        expect(s.wire()).toEqual([`sub ${sub.id} ${NOTES}`, `unsub ${sub.id}`])
        expect(names(s.notes)).toEqual([])
        expect(s.records()).toEqual(EMPTY)
    })

    it('the release is done in the same tick: when the frame handler returns, before any microtask, the rows and the holder are gone', async () => {
        const s = setup()
        const from = s.socket().sent.length
        const watch = onChange(s.notes, has('insert', 'n1'), (subscription) => subscription.unsubscribe())
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1')], seq: 3 })
        const now = { notes: names(s.notes), holders: s.holders(NOTES) }
        await watch.ran
        expect(now).toEqual({ notes: [], holders: [] })
        noErrors(s)
    })

    /**
     * A query of the notes with their authors (`fetchRelations('author')`), established with n1 by a1; and an observer of
     * the authors (it loads nothing) that ends the query in the change callback of the write of a2.
     */
    async function endsAtTheAuthorWrite(s: ReturnType<typeof setup>) {
        const from = s.socket().sent.length
        const query = s.notes.fetchRelations('author').subscribeChanges(() => {}, { includeInitialState: true })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1', 'a1')], seq: 3, expanded: [{ path: 'author', collection: AUTHORS, rows: [author('a1')] }] })
        const keyed = await s.nextSub((frame) => frame.collection === AUTHORS && frame.keys !== undefined, from)
        s.socket().receive({ t: 'delta', sub: keyed.id, since: 3, seq: 3, rows: [], deletes: [] })
        s.socket().receive({ t: 'commit', seq: 3 })
        await turn()
        const watch = onChange(
            s.authors,
            has('insert', 'a2'),
            () => {
                const at = s.where()
                query.unsubscribe()
                return at
            },
            false
        )
        return { sub, keyed, watch }
    }

    it("a query that ends inside the write of an expanded row of its own frame (a change): its own rows are not filed again under it after its end; nothing leaks", async () => {
        const s = setup()
        const { sub, keyed, watch } = await endsAtTheAuthorWrite(s)
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: note('n2', 'a2'), expanded: [{ path: 'author', collection: AUTHORS, rows: [author('a2')] }] })
        s.socket().receive({ t: 'commit', seq: 4 })
        expect(await watch.ran).toEqual({ inChange: true, inPass: true })
        await turn()
        noErrors(s)
        expect(s.wire()).toEqual([`sub ${sub.id} ${NOTES}`, `sub ${keyed.id} ${AUTHORS} keys a1`, `unsub ${sub.id}`, `unsub ${keyed.id}`])
        expect({ notes: names(s.notes), authors: names(s.authors), holders: [...s.holders(NOTES), ...s.holders(AUTHORS)] }).toEqual({ notes: [], authors: [], holders: [] })
        expect(s.records()).toEqual(EMPTY)
    })

    it("a query that ends inside the write of an expanded row of its own frame (a delta after a reconnect): its own rows are not filed again under it after its end; nothing leaks", async () => {
        const s = setup()
        const { sub, watch } = await endsAtTheAuthorWrite(s)
        s.reconnect(3)
        const again = await s.nextSub((frame) => frame.collection === NOTES)
        expect(again).toMatchObject({ since: 3, expand: ['author'] })
        s.socket().receive({ t: 'delta', sub: again.id, since: 3, seq: 4, rows: [note('n2', 'a2')], deletes: [], expanded: [{ path: 'author', collection: AUTHORS, rows: [author('a2')] }] })
        s.socket().receive({ t: 'commit', seq: 4 })
        expect(await watch.ran).toEqual({ inChange: true, inPass: true })
        await turn()
        noErrors(s)
        const keyedAgain = s.subs().find((frame) => frame.collection === AUTHORS)?.id
        expect(s.wire()).toEqual([`sub ${again.id} ${NOTES}`, `sub ${keyedAgain} ${AUTHORS} keys a1`, `unsub ${again.id}`, `unsub ${keyedAgain}`])
        expect({ notes: names(s.notes), authors: names(s.authors), holders: [...s.holders(NOTES), ...s.holders(AUTHORS)] }).toEqual({ notes: [], authors: [], holders: [] })
        expect(s.records()).toEqual(EMPTY)
    })

    it('the last holder of a key set ends inside the write of an expanded row of a keyed answer of that set: the rows of the answer leave with it; nothing leaks', async () => {
        const s = setup()
        // Notes with their comments and the comments' authors: the key set (comments, note, [author]).
        const from = s.socket().sent.length
        const query = s.notes.fetchRelations('comments_via_note.author').subscribeChanges(() => {}, { includeInitialState: true })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1')], seq: 3 })
        const keyed = await s.nextSub((frame) => frame.collection === COMMENTS && frame.keys !== undefined, from)
        s.socket().receive({ t: 'snapshot', sub: keyed.id, rows: [], seq: 3 })
        await turn()
        // n2 comes; its value goes to the key set in a `keys` frame, whose `keyed` answer has c2 by a2.
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: note('n2') })
        s.socket().receive({ t: 'commit', seq: 4 })
        const keys = await s.socket().sentFrame((frame) => frame.t === 'keys' && frame.sub === keyed.id)
        const watch = onChange(
            s.authors,
            has('insert', 'a2'),
            () => {
                const at = s.where()
                query.unsubscribe()
                return at
            },
            false
        )
        s.socket().receive({ t: 'keyed', sub: keyed.id, n: keys.n, seq: 5, values: [testId('n2')], rows: [comment('c2', 'n2', 'a2')], full: true, expanded: [{ path: 'author', collection: AUTHORS, rows: [author('a2')] }] })
        s.socket().receive({ t: 'commit', seq: 5 })
        expect(await watch.ran).toEqual({ inChange: true, inPass: true })
        await turn()
        noErrors(s)
        expect(s.wire()).toEqual([`sub ${sub.id} ${NOTES}`, `sub ${keyed.id} ${COMMENTS} keys n1`, `keys ${keyed.id} +n2`, `unsub ${sub.id}`, `unsub ${keyed.id}`])
        expect({ notes: names(s.notes), comments: names(s.comments), authors: names(s.authors) }).toEqual({ notes: [], comments: [], authors: [] })
        expect([...s.holders(NOTES), ...s.holders(COMMENTS), ...s.holders(AUTHORS)]).toEqual([])
        expect(s.records()).toEqual(EMPTY)
    })

    it("a release that throws after a frame's pass is not blamed on that frame's subset: a subset that recovers is not ended by the loop guard", async () => {
        const s = setup()
        const answered = new Set<string>()
        // Answers every notes sub that has no answer yet: the one with no where gets `rows`, the other none.
        const answerAll = (rows: Row[], seq: number) => {
            for (const frame of s.subs().filter((sub) => sub.collection === NOTES && !answered.has(sub.id))) {
                answered.add(frame.id)
                s.socket().receive({ t: 'snapshot', sub: frame.id, rows: frame.where === null ? rows : [], seq })
            }
        }
        const from = s.socket().sent.length
        const every = s.notes.subscribeChanges(() => {}, { includeInitialState: true })
        await s.nextSub((frame) => frame.collection === NOTES && frame.where === null, from)
        const other = s.notes.subscribeChanges(() => {}, { includeInitialState: true, where: (row) => eq(row.title, 'Note n9') })
        await s.nextSub((frame) => frame.collection === NOTES && frame.where !== null, from)
        answerAll([note('n1')], 3)
        await turn()
        // A row with no _version: the pass throws, and a recovery asks both subsets again.
        const live = s.subs().find((frame) => frame.where === null)
        const { _version: _left, ...broken } = note('n2')
        s.socket().receive({ t: 'change', sub: live?.id, seq: 4, event: 'insert', row: broken })
        s.socket().receive({ t: 'commit', seq: 4 })
        await turn()
        expect(s.reported.map((error) => error.code)).toEqual(['handler_failed'])
        // In the write of the recovery's snapshot of every note, a callback ends the other subset, whose release throws.
        const watch = onChange(
            s.notes,
            has('update', 'n1'),
            () => {
                vi.spyOn(SubsetRows.prototype, 'release').mockImplementationOnce(() => {
                    throw new Error('the store refuses once')
                })
                other.unsubscribe()
            },
            false
        )
        answerAll([note('n1', null, 2), note('n2')], 5)
        await watch.ran
        await turn()
        answerAll([note('n1', null, 2), note('n2')], 6)
        await s.filing.idle()
        await turn()
        expect({ reported: s.reported.map((error) => error.code), uncaught }).toEqual({ reported: ['handler_failed', 'handler_failed'], uncaught: [] })
        // The subset of every note is live: a new row shows.
        const current = s.subs().filter((frame) => frame.where === null).at(-1)
        s.socket().receive({ t: 'change', sub: current?.id, seq: 7, event: 'insert', row: note('n3') })
        s.socket().receive({ t: 'commit', seq: 7 })
        await turn()
        expect(names(s.notes)).toEqual(['n1', 'n2', 'n3'])
        watch.subscription.unsubscribe()
        every.unsubscribe()
        await turn()
        expect(names(s.notes)).toEqual([])
        expect(s.records()).toEqual(EMPTY)
    })

    it("a release whose throw leaves its own guard, in the write of a ghost sweep that a frame's settle asks for, is not blamed on the frame's owner", async () => {
        // The end function of the plain subscription of the authors titled "zzz" throws once.
        let throwAtEnd = false
        const s = setup((real) => ({
            ...real,
            subscribe(collection, query, handlers) {
                const end = real.subscribe(collection, query, handlers)
                if (collection !== AUTHORS || query.where === null) {
                    return end
                }
                return () => {
                    if (throwAtEnd) {
                        throwAtEnd = false
                        throw new Error('the end of the subscription throws once')
                    }
                    end()
                }
            },
        }))
        const owners: unknown[] = []
        const start = Recovery.prototype.start
        vi.spyOn(Recovery.prototype, 'start').mockImplementation(function (this: Recovery, error, owner) {
            owners.push(owner)
            start.call(this, error, owner)
        })
        // The notes with their authors: the key set of the authors holds a1 and a2.
        const from = s.socket().sent.length
        const query = s.notes.fetchRelations('author').subscribeChanges(() => {}, { includeInitialState: true })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1', 'a1'), note('n2', 'a2')], seq: 3, expanded: [{ path: 'author', collection: AUTHORS, rows: [author('a1'), author('a2')] }] })
        const keyed = await s.nextSub((frame) => frame.collection === AUTHORS && frame.keys !== undefined, from)
        s.socket().receive({ t: 'delta', sub: keyed.id, since: 3, seq: 3, rows: [], deletes: [] })
        s.socket().receive({ t: 'commit', seq: 3 })
        // A plain subscription of the authors titled "zzz", with no row, and an observer that ends it at the delete of a2.
        const zzz = s.authors.subscribeChanges(() => {}, { includeInitialState: true, where: (row) => eq(row.name, 'zzz') })
        const plain = await s.nextSub((frame) => frame.collection === AUTHORS && frame.keys === undefined, from)
        s.socket().receive({ t: 'snapshot', sub: plain.id, rows: [], seq: 3 })
        await turn()
        const watch = onChange(
            s.authors,
            has('delete', 'a2'),
            () => {
                throwAtEnd = true
                zzz.unsubscribe()
            },
            false
        )
        // A new sync run of the authors keeps a1 and a2: they wait for the key set's answer.
        const again = s.socket().sent.length
        const reloaded = s.authors.reload()
        const plainAgain = await s.nextSub((frame) => frame.collection === AUTHORS && frame.keys === undefined, again)
        s.socket().receive({ t: 'snapshot', sub: plainAgain.id, rows: [], seq: 4 })
        await reloaded
        const keys = await s.socket().sentFrame((frame) => frame.t === 'keys' && frame.sub === keyed.id, again)
        // The loads of the new run have settled: the next sweep is the one of the answer's settle.
        await turn()
        expect(s.filing.state).toBe('idle')
        // The answer has a1 only: in the settle of its pass the sweep deletes a2, and in that write the observer ends "zzz".
        s.socket().receive({ t: 'keyed', sub: keyed.id, n: keys.n, seq: 5, values: [testId('a1'), testId('a2')], rows: [author('a1')], full: true })
        s.socket().receive({ t: 'commit', seq: 5 })
        await watch.ran
        await turn()
        expect({ owners, uncaught }).toEqual({ owners: [undefined], uncaught: [] })
        expect(names(s.authors)).toEqual(['a1'])
        query.unsubscribe()
        watch.subscription.unsubscribe()
    })

    it('a subscription that ends inside its own change callback during the write of a live change: no handler_failed, no recovery, its rows leave, its unsub goes out', async () => {
        const s = setup()
        const from = s.socket().sent.length
        const watch = onChange(s.notes, has('insert', 'n2'), (subscription) => {
            const at = s.where()
            subscription.unsubscribe()
            return at
        })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1')], seq: 3 })
        await turn()
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: note('n2') })
        s.socket().receive({ t: 'commit', seq: 4 })
        expect(await watch.ran).toEqual({ inChange: true, inPass: true })
        await turn()
        noErrors(s)
        expect(s.unsubs()).toEqual([sub.id])
        expect(names(s.notes)).toEqual([])
        expect(s.records()).toEqual(EMPTY)
    })

    it('a subscription that ends inside its own change callback during the write of a key answer: no handler_failed, no recovery, the key set keeps its row', async () => {
        const s = setup()
        // A subscription of every author, answered with no row.
        const from = s.socket().sent.length
        const watch = onChange(s.authors, has('insert', 'a1'), (subscription) => {
            const at = s.where()
            subscription.unsubscribe()
            return at
        })
        const plain = await s.nextSub((frame) => frame.collection === AUTHORS && frame.keys === undefined, from)
        s.socket().receive({ t: 'snapshot', sub: plain.id, rows: [], seq: 3 })
        await turn()
        // A query of the notes with their authors: the key set of the authors asks for a1, and its answer writes a1.
        const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
        const held = query.subscribeChanges(() => {})
        const root = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: root.id, rows: [note('n1', 'a1')], seq: 4 })
        const keyed = await s.nextSub((frame) => frame.collection === AUTHORS && frame.keys !== undefined, from)
        s.socket().receive({ t: 'snapshot', sub: keyed.id, rows: [author('a1')], seq: 4 })
        expect(await watch.ran).toEqual({ inChange: true, inPass: true })
        await turn()
        noErrors(s)
        expect(s.wire()).toEqual([`sub ${plain.id} ${AUTHORS}`, `sub ${root.id} ${NOTES}`, `sub ${keyed.id} ${AUTHORS} keys a1`, `unsub ${plain.id}`])
        expect(names(s.authors)).toEqual(['a1'])
        expect(s.records().problems).toEqual([])
        expect(s.records().state).toBe('idle')
        held.unsubscribe()
        await query.cleanup()
        await turn()
        expect([names(s.authors), names(s.notes)]).toEqual([[], []])
        expect(s.records()).toEqual(EMPTY)
    })

    it("a subscription that ends inside a change callback during the write of a ghost sweep's delete: no handler_failed, no recovery, the ghost and the rows that only it held leave", async () => {
        const s = setup()
        // An observer that loads nothing (a subscription that loads gets its changes when its load settles, after the
        // write), a query of n1 only, which holds a subscriber, and a subscription of every note that the observer
        // ends at the delete of n2.
        let every: { unsubscribe(): void } | null = null
        const watch = onChange(
            s.notes,
            has('delete', 'n2'),
            () => {
                const at = s.where()
                every?.unsubscribe()
                return at
            },
            false
        )
        const from = s.socket().sent.length
        const query = createLiveQueryCollection((q) => q.from({ note: s.notes }).where(({ note }) => eq(note.title, 'Note n1')))
        const held = query.subscribeChanges(() => {})
        const first = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: first.id, rows: [note('n1')], seq: 3 })
        await query.toArrayWhenReady()
        every = s.notes.subscribeChanges(() => {}, { includeInitialState: true })
        const everyFirst = await s.nextSub((frame) => frame.collection === NOTES && frame.id !== first.id, from)
        s.socket().receive({ t: 'snapshot', sub: everyFirst.id, rows: [note('n1'), note('n2')], seq: 3 })
        await turn()
        // A new sync run keeps n1 and n2. The new snapshot of every note has n1 and n3: n2 is a ghost, which the sweep
        // deletes; inside that write the subscription of every note ends, and n3, which only it holds, leaves.
        const again = s.socket().sent.length
        const reloaded = s.notes.reload()
        const resent = [await s.nextSub((frame) => frame.collection === NOTES, again)]
        resent.push(await s.nextSub((frame) => frame.collection === NOTES && frame.id !== resent[0]?.id, again))
        // The two subs of the new run: the one with a where is the query of n1.
        const n1Sub = resent.find((frame) => frame.where !== null)
        const everySub = resent.find((frame) => frame.where === null)
        s.socket().receive({ t: 'snapshot', sub: n1Sub?.id, rows: [note('n1')], seq: 5 })
        s.socket().receive({ t: 'snapshot', sub: everySub?.id, rows: [note('n1'), note('n3')], seq: 5 })
        await reloaded
        expect(await watch.ran).toEqual({ inChange: false, inPass: true })
        await turn()
        noErrors(s)
        expect(s.wire()).toEqual([`sub ${first.id} ${NOTES}`, `sub ${everyFirst.id} ${NOTES}`, `unsub ${first.id}`, `unsub ${everyFirst.id}`, `sub ${resent[0]?.id} ${NOTES}`, `sub ${resent[1]?.id} ${NOTES}`, `unsub ${everySub?.id}`])
        expect(names(s.notes)).toEqual(['n1'])
        expect(s.records().state).toBe('idle')
        held.unsubscribe()
        await query.cleanup()
        watch.subscription.unsubscribe()
        await turn()
        expect(names(s.notes)).toEqual([])
        expect(s.records()).toEqual(EMPTY)
    })

    it('a query that an app mounts inside a change callback during a store write loads: its sub goes out and its rows show (a fact: a load reaches no store write)', async () => {
        const s = setup()
        const from = s.socket().sent.length
        const watch = onChange(s.notes, has('insert', 'n1'), () => {
            const query = createLiveQueryCollection((q) => q.from({ author: s.authors }))
            return { at: s.where(), query, held: query.subscribeChanges(() => {}) }
        })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1')], seq: 3 })
        const mounted = await watch.ran
        expect(mounted.at).toEqual({ inChange: true, inPass: true })
        const authorsSub = await s.nextSub((frame) => frame.collection === AUTHORS, from)
        s.socket().receive({ t: 'snapshot', sub: authorsSub.id, rows: [author('a1')], seq: 3 })
        await mounted.query.toArrayWhenReady()
        noErrors(s)
        expect(names(s.authors)).toEqual(['a1'])
        expect(s.records().state).toBe('idle')
        mounted.held.unsubscribe()
        await mounted.query.cleanup()
        watch.subscription.unsubscribe()
        await turn()
        expect([names(s.authors), names(s.notes)]).toEqual([[], []])
        expect(s.records()).toEqual(EMPTY)
    })

    it('a join that an app mounts inside a change callback during a store write loads its key values: the joined row shows (a fact: a key load runs in the open pass)', async () => {
        const s = setup()
        const from = s.socket().sent.length
        const watch = onChange(s.notes, has('insert', 'n1'), () => {
            const query = createLiveQueryCollection((q) =>
                q
                    .from({ note: s.notes.fetchRelations('author') })
                    .join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                    .select(({ note, author }) => ({ id: note.id, name: author?.name }))
            )
            return { at: s.where(), query, held: query.subscribeChanges(() => {}) }
        })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1', 'a1')], seq: 3 })
        const mounted = await watch.ran
        expect(mounted.at).toEqual({ inChange: true, inPass: true })
        const viewSub = await s.nextSub((frame) => frame.collection === NOTES && frame.expand !== undefined, from)
        s.socket().receive({ t: 'snapshot', sub: viewSub.id, rows: [note('n1', 'a1')], seq: 4, expanded: [{ path: 'author', collection: AUTHORS, rows: [author('a1')] }] })
        const keyed = await s.nextSub((frame) => frame.collection === AUTHORS && frame.keys !== undefined, from)
        s.socket().receive({ t: 'delta', sub: keyed.id, since: 4, seq: 4, rows: [], deletes: [] })
        s.socket().receive({ t: 'commit', seq: 4 })
        // The key of a joined row is the pair of keys.
        await untilChanged([mounted.query], () => mounted.query.toArray.some((row) => row.name === 'A1'))
        noErrors(s)
        expect(mounted.query.toArray.map((row) => [nameOf(String(row.id)), row.name])).toEqual([['n1', 'A1']])
        expect(s.records().problems).toEqual([])
        mounted.held.unsubscribe()
        await mounted.query.cleanup()
        watch.subscription.unsubscribe()
        await turn()
        expect([names(s.authors), names(s.notes)]).toEqual([[], []])
        expect(s.records()).toEqual(EMPTY)
    })

    it('an unmount, then a mount of the same query, inside one change callback during a store write: the subset stays, with no unsub and no new sub', async () => {
        const s = setup()
        const from = s.socket().sent.length
        const only = { includeInitialState: true, where: (row: { title: unknown }) => eq(row.title, 'Note n1') }
        let current = s.notes.subscribeChanges(() => {}, only)
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1')], seq: 3 })
        await turn()
        const watch = onChange(
            s.notes,
            has('insert', 'n2'),
            () => {
                const at = s.where()
                current.unsubscribe()
                current = s.notes.subscribeChanges(() => {}, only)
                return at
            },
            false
        )
        // n2 does not match the query's where, so the server would not send it; the store writes it all the same.
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: note('n2') })
        s.socket().receive({ t: 'commit', seq: 4 })
        expect(await watch.ran).toEqual({ inChange: true, inPass: true })
        await turn()
        noErrors(s)
        expect({ subs: s.subs().length, unsubs: s.unsubs(), notes: names(s.notes) }).toEqual({ subs: 1, unsubs: [], notes: ['n1', 'n2'] })
        expect(s.records().state).toBe('idle')
        current.unsubscribe()
        watch.subscription.unsubscribe()
        await turn()
        expect({ unsubs: s.unsubs(), notes: names(s.notes) }).toEqual({ unsubs: [sub.id], notes: [] })
        expect(s.records()).toEqual(EMPTY)
    })

    it('a mount, then an unmount of the same new query, inside one change callback during a store write: its sub and its unsub go out, in that order', async () => {
        const s = setup()
        const from = s.socket().sent.length
        const watch = onChange(s.notes, has('insert', 'n1'), () => {
            const at = s.where()
            const other = s.notes.subscribeChanges(() => {}, { includeInitialState: true, where: (row) => eq(row.title, 'Note n9') })
            other.unsubscribe()
            return at
        })
        const sub = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n1')], seq: 3 })
        expect(await watch.ran).toEqual({ inChange: true, inPass: true })
        await turn()
        noErrors(s)
        const other = s.subs().find((frame) => frame.id !== sub.id)
        expect(other?.collection).toBe(NOTES)
        expect(s.wire()).toEqual([`sub ${sub.id} ${NOTES}`, `sub ${other?.id} ${NOTES}`, `unsub ${other?.id}`])
        expect(s.socket().frames().findIndex((frame) => frame.t === 'unsub')).toBeGreaterThan(s.socket().frames().findIndex((frame) => frame.id === other?.id))
        expect(names(s.notes)).toEqual(['n1'])
        watch.subscription.unsubscribe()
        await turn()
        expect(names(s.notes)).toEqual([])
        expect(s.records()).toEqual(EMPTY)
    })

    it("an unmount inside a change callback during the finishing write of a recovery (prune): the recovery ends idle, with only the error that started it", async () => {
        const s = setup()
        // An observer that loads nothing, and sees the rows of the query and their deletes.
        let other: { unsubscribe(): void } | null = null
        const watch = onChange(
            s.notes,
            has('delete', 'n1'),
            () => {
                const at = s.where()
                other?.unsubscribe()
                return at
            },
            false
        )
        const from = s.socket().sent.length
        const query = createLiveQueryCollection((q) => q.from({ note: s.notes }).where(({ note }) => eq(note.parent, null)))
        const held = query.subscribeChanges(() => {})
        const first = await s.nextSub((frame) => frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: first.id, rows: [note('n1'), note('n2')], seq: 3 })
        await query.toArrayWhenReady()
        // A second subscription, with no row: the callback ends it.
        other = s.notes.subscribeChanges(() => {}, { includeInitialState: true, where: (row) => eq(row.title, 'Note n9') })
        const otherSub = await s.nextSub((frame) => frame.collection === NOTES && frame.id !== first.id, from)
        s.socket().receive({ t: 'snapshot', sub: otherSub.id, rows: [], seq: 3 })
        await turn()
        // The end of the query throws once: a recovery starts, and the rows of the ended query stay under a dead holder.
        vi.spyOn(SubsetRows.prototype, 'release').mockImplementationOnce(() => {
            throw new Error('the store refuses once')
        })
        held.unsubscribe()
        await query.cleanup()
        await turn()
        expect(s.reported.map((error) => error.code)).toEqual(['handler_failed'])
        // The recovery asks the second subscription again; its answer lets the recovery end: prune deletes n1 and n2.
        const asked = await s.nextSub((frame) => frame.collection === NOTES && frame.id !== first.id && frame.id !== otherSub.id, from)
        s.socket().receive({ t: 'snapshot', sub: asked.id, rows: [], seq: 4 })
        await s.filing.idle()
        expect(await watch.ran).toEqual({ inChange: true, inPass: false })
        await turn()
        expect({ reported: s.reported.map((error) => error.code), uncaught }).toEqual({ reported: ['handler_failed'], uncaught: [] })
        expect(s.records().state).toBe('idle')
        expect(s.wire()).toEqual([`sub ${first.id} ${NOTES}`, `sub ${otherSub.id} ${NOTES}`, `unsub ${first.id}`, `unsub ${otherSub.id}`, `sub ${asked.id} ${NOTES}`, `unsub ${asked.id}`])
        expect(names(s.notes)).toEqual([])
        watch.subscription.unsubscribe()
        await turn()
        expect(s.records()).toEqual(EMPTY)
    })
})

describe('a load or an unload inside a store write, against the real server', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeEach(async () => {
        server = await startServer()
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    function open(user: string) {
        const gate = new FrameGate()
        const reported: FerrobaseError[] = []
        const connection = connect({ url: server.wsUrl, userId: testId(user), webSocketFactory: gate.factory, onProtocolError: (error) => reported.push(error) })
        connections.push(connection)
        const authors = createFerrobaseCollection({ connection, package: 'expand', collection: schema.authors })
        const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
        /** The wire id of the `index`th sub that the client sent: at once, or when it goes. */
        const subId = async (index: number) => {
            const subs = () => gate.sent.filter((held) => held.frame.t === 'sub')
            await gate.nextSent(() => subs().length > index)
            return String(subs()[index]?.frame.id)
        }
        /** Releases every held frame up to and including the first that `match` takes: at once, or when it comes. */
        const releaseThrough = async (match: (frame: Record<string, unknown>) => boolean) => {
            await gate.next(match)
            gate.releaseUntil(match)
        }
        return { connection, gate, reported, authors, notes, subId, releaseThrough, filing: registryOf(connection).filing }
    }

    it('a subscription that ends inside its own change callback during the write of its snapshot, and one during the write of a live change: no handler_failed, no recovery, the unsubs go out, the stores end empty', async () => {
        const writer = connect({ url: server.wsUrl, userId: testId('bob') })
        connections.push(writer)
        await writer.write([{ op: 'insert', collection: NOTES, row: { id: testId('n1'), title: 'one' } }])
        const alice = open('alice')
        await alice.releaseThrough((frame) => frame.t === 'ready')
        // The snapshot's write.
        const first = onChange(alice.notes, has('insert', 'n1'), (subscription) => subscription.unsubscribe())
        const firstId = await alice.subId(0)
        await alice.releaseThrough((frame) => frame.t === 'snapshot' && frame.sub === firstId)
        await first.ran
        await alice.gate.nextSent((frame) => frame.t === 'unsub' && frame.id === firstId)
        // The live change's write: a subscription of the notes titled "two" and one of every note see n2 as it comes.
        const second = alice.notes.subscribeChanges(() => {}, { includeInitialState: true, where: (row) => eq(row.title, 'two') })
        const ended = onChange(alice.notes, has('insert', 'n2'), (subscription) => subscription.unsubscribe())
        const [secondId, endedId] = [await alice.subId(1), await alice.subId(2)]
        await alice.releaseThrough((frame) => frame.t === 'snapshot' && frame.sub === secondId)
        await alice.releaseThrough((frame) => frame.t === 'snapshot' && frame.sub === endedId)
        await writer.write([{ op: 'insert', collection: NOTES, row: { id: testId('n2'), title: 'two' } }])
        await alice.releaseThrough((frame) => frame.t === 'commit')
        await ended.ran
        await alice.gate.nextSent((frame) => frame.t === 'unsub' && frame.id === endedId)
        expect(names(alice.notes)).toEqual(['n2'])
        second.unsubscribe()
        await alice.gate.nextSent((frame) => frame.t === 'unsub' && frame.id === secondId)
        expect(alice.reported.map((error) => error.code)).toEqual([])
        expect(alice.filing.state).toBe('idle')
        expect(names(alice.notes)).toEqual([])
        expect(alice.filing.consistencyProblems()).toEqual([])
    })
})
