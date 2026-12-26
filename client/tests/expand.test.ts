// Expand on the client (2b spec section 7; covered loads on a fake socket are in tests/expand-cover.test.ts): the registry of collections, the views of
// `fetchRelations`, and the filing of expanded rows into their own collections under holders. The first part
// runs on a fake socket, so that every frame and its order is exact; the second part runs against the real
// server, which computes real expansions.

import { createLiveQueryCollection, createTransaction, eq, IR, toArray } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, expectTypeOf, it, vi } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, type ExpandPath, type FerrobaseCollection, FerrobaseError, type FerrobaseRow, RATE_RETRY_MS, type Row } from '../src/index.ts'
// Internal parts of the client (not exported from the package): the tests read the registry and the key sets.
import { writtenSizeOf } from '../src/collection.ts'
import { expandNodes } from '../src/expand.ts'
import { Filing } from '../src/filing.ts'
import { KeyLedger } from '../src/key-ledger.ts'
import { SubsetRows } from '../src/subset-rows.ts'
import { registryOf } from '../src/registry.ts'
import type { Condition } from '../src/wire.ts'
import { ferrobaseSchema } from '../src/schema.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { connectAs, mounted, nameOf, stderrLines, testId, untilChanged, waitFor } from './helpers.ts'
import { FrameGate } from './frame-gate.ts'
import { Gate } from './sockets.ts'
import { startServer, type TestServer } from './server.ts'

const NOTES = 'expand/notes'
const AUTHORS = 'expand/authors'
const COMMENTS = 'expand/comments'

interface SubFrame {
    t: 'sub'
    id: string
    collection: string
    where: Condition | null
    orderBy?: unknown
    limit?: number
    until?: unknown
    since?: number
    expand?: string[]
    keys?: { field: string; values: string[] }
}

const author = (id: string, name = nameOf(id).toUpperCase(), version = 1): Row => ({ id, name, user: null, _version: version })
const note = (id: string, authorId: string | null, extra: Partial<Row> = {}): Row => ({ id, title: `Note ${nameOf(id)}`, author: authorId, parent: null, _version: 1, ...extra })
const comment = (id: string, noteId: string, authorId: string | null, version = 1): Row => ({ id, note: noteId, author: authorId, body: `body ${nameOf(id)}`, _version: version })

/** The rows that a collection's store holds, by id, without TanStack DB's virtual keys. */
function stored(collection: { state: Map<string, object> }): Record<string, Row> {
    const rows: Record<string, Row> = {}
    for (const [key, value] of [...collection.state].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))) {
        rows[key] = Object.fromEntries(Object.entries(value).filter(([field]) => !field.startsWith('$'))) as Row
    }
    return rows
}

function byId(...rows: Row[]): Record<string, Row> {
    return Object.fromEntries([...rows].sort((a, b) => (String(a.id) < String(b.id) ? -1 : 1)).map((row) => [String(row.id), row]))
}

/** Logs every change of a collection's store as `<name> <type> <key>`, with the key as the name of its test id. A change subscription starts its sync. */
function logChanges(log: string[], name: string, collection: { subscribeChanges(callback: (changes: { type: string; key: string | number }[]) => void): unknown }) {
    collection.subscribeChanges((changes) => {
        for (const change of changes) {
            log.push(`${name} ${change.type} ${nameOf(String(change.key))}`)
        }
    })
}

interface SnapshotFrame {
    t: 'snapshot'
    sub: string
    rows: Row[]
    seq: number
    expanded: { path: string; collection: string; rows: Row[]; capped?: string[] }[]
}

describe('expand on a fake socket', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    function setup(options: { alwaysFetchRelations?: ExpandPath<typeof schema.notes>[] } = {}) {
        const fakes = fakeSockets()
        const reported: FerrobaseError[] = []
        // The waits of `reports`: each resolves when `reported` has its count.
        const reportWaiters = new Set<{ count: number; resolve: () => void }>()
        const onProtocolError = (error: FerrobaseError) => {
            reported.push(error)
            for (const waiter of [...reportWaiters]) {
                if (reported.length >= waiter.count) {
                    reportWaiters.delete(waiter)
                    waiter.resolve()
                }
            }
        }
        /** Resolves when the connection has reported `count` errors: at once, or at the report. */
        const reports = (count: number) =>
            reported.length >= count ? Promise.resolve() : new Promise<void>((resolve) => reportWaiters.add({ count, resolve }))
        // `random` gives the back-off no jitter: a reconnect comes after exactly RECONNECT_DELAYS_MS[0].
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, onProtocolError, random: () => 0.5 })
        connections.push(connection)
        const socket = (index = 0): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        socket().fireOpen()
        socket().receive(ready())
        const authors = createFerrobaseCollection({ connection, package: 'expand', collection: schema.authors })
        const comments = createFerrobaseCollection({ connection, package: 'expand', collection: schema.comments })
        const notes =
            options.alwaysFetchRelations === undefined
                ? createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
                : createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes, alwaysFetchRelations: options.alwaysFetchRelations })
        const subs = (index = fakes.sockets.length - 1) => socket(index).frames().filter((frame) => frame.t === 'sub') as unknown as SubFrame[]
        const unsubs = (index = fakes.sockets.length - 1) => socket(index).frames().filter((frame) => frame.t === 'unsub').map((frame) => frame.id)
        // Every change that reaches each store, in order, as `<collection> <type> <key>`. A test that reads it calls
        // `watch()` first (a change subscription starts the sync of the collection).
        const log: string[] = []
        const watch = () => {
            logChanges(log, 'authors', authors)
            logChanges(log, 'comments', comments)
            logChanges(log, 'notes', notes)
        }
        return { connection, socket, sockets: fakes.sockets, authors, comments, notes, subs, unsubs, reported, reports, log, watch }
    }

    type Setup = ReturnType<typeof setup>

    /** A live query of every row of `source` (a collection or a view); its load is the last `sub`. */
    async function liveAll(s: Setup, source: FerrobaseCollection<typeof schema.notes>, answer: (sub: SubFrame) => object) {
        const before = s.subs().length
        const query = createLiveQueryCollection((q) => q.from({ note: source }))
        const loaded = query.preload()
        await waitFor(() => s.subs().length > before, 'the sub of the live query')
        const sub = s.subs().at(-1)
        if (!sub) throw new Error('no sub')
        s.socket(s.sockets.length - 1).receive(answer(sub))
        await loaded
        return { query, sub }
    }

    const FULL = ['author', 'comments_via_note', 'comments_via_note.author'] as const

    /** The snapshot of FULL for notes n1 (author a1, comments c1 by a2 and c2 by a1) and n2 (author a2, no comment). */
    function fullSnapshot(sub: SubFrame, seq = 3): SnapshotFrame {
        return {
            t: 'snapshot',
            sub: sub.id,
            rows: [note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))],
            seq,
            expanded: [
                { path: 'author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a2'))] },
                { path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n1'), testId('a2')), comment(testId('c2'), testId('n1'), testId('a1'))], capped: [] },
                { path: 'comments_via_note.author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a2'))] },
            ],
        }
    }

    describe('expandNodes', () => {
        it('gives the nodes in the server order: breadth-first, by first appearance, every prefix once', () => {
            const s = setup()
            const root = { ...schema.notes.compiled, address: NOTES }
            const schemaOf = (address: string) => registryOf(s.connection).target(address)?.definition
            const nodes = expandNodes(['comments_via_note.author', 'author', 'comments_via_note', 'author'], root, schemaOf)
            expect(nodes.map((node) => ({ path: node.path, collection: node.collection, parent: node.parent?.path ?? null, link: node.link }))).toEqual([
                { path: 'comments_via_note', collection: COMMENTS, parent: null, link: { kind: 'back', field: 'note' } },
                { path: 'author', collection: AUTHORS, parent: null, link: { kind: 'forward', field: 'author' } },
                { path: 'comments_via_note.author', collection: AUTHORS, parent: 'comments_via_note', link: { kind: 'forward', field: 'author' } },
            ])
        })

        it('follows a self link both ways and a link to the core users', () => {
            const s = setup()
            createFerrobaseCollection({ connection: s.connection, collection: ferrobaseSchema.users })
            const schemaOf = (address: string) => registryOf(s.connection).target(address)?.definition
            const nodes = expandNodes(['parent.notes_via_parent', 'author.user'], { ...schema.notes.compiled, address: NOTES }, schemaOf)
            expect(nodes.map((node) => [node.path, node.collection, node.link.kind, node.link.field])).toEqual([
                ['parent', NOTES, 'forward', 'parent'],
                ['author', AUTHORS, 'forward', 'author'],
                ['parent.notes_via_parent', NOTES, 'back', 'parent'],
                ['author.user', 'users', 'forward', 'user'],
            ])
        })

        it('refuses a path through a collection that is not registered with unregistered_collection, naming the address and the path', () => {
            const s = setup()
            const schemaOf = (address: string) => registryOf(s.connection).target(address)?.definition
            const refusal = (() => {
                try {
                    expandNodes(['author.user'], { ...schema.notes.compiled, address: NOTES }, schemaOf)
                } catch (error) {
                    return error
                }
                return null
            })()
            expect(refusal).toBeInstanceOf(FerrobaseError)
            expect(refusal).toMatchObject({ code: 'unregistered_collection' })
            expect((refusal as Error).message).toContain('"users"')
            expect((refusal as Error).message).toContain('"author.user"')
        })

        it('refuses a segment that names no relation with invalid_expand', () => {
            const s = setup()
            const schemaOf = (address: string) => registryOf(s.connection).target(address)?.definition
            for (const path of ['title', 'nothing', 'comments_via_author', 'author.notes_via_title', '']) {
                expect(() => expandNodes([path], { ...schema.notes.compiled, address: NOTES }, schemaOf), path).toThrow(
                    expect.objectContaining({ code: 'invalid_expand' })
                )
            }
        })
    })

    describe('the registry', () => {
        it('another connection registers the same address on its own registry', () => {
            const s = setup()
            const other = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakeSockets().factory })
            connections.push(other)
            const theirs = createFerrobaseCollection({ connection: other, package: 'expand', collection: schema.authors })
            expect(theirs).not.toBe(s.authors)
            expect(registryOf(s.connection).target(AUTHORS)?.address).toBe(AUTHORS)
            expect(registryOf(other).target(AUTHORS)).not.toBe(registryOf(s.connection).target(AUTHORS))
            expect(registryOf(s.connection).target('expand/nothing')).toBeUndefined()
        })

        it('a second collection of one address (a module hot reload) replaces the first: its key sets ask the server again, the rows go to the new one, the old one gets nothing more', async () => {
            const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
            try {
                const s = setup()
                await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
                await tick()
                expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
                const first = keySubs(s, AUTHORS)[0]
                const fresh = createFerrobaseCollection({ connection: s.connection, package: 'expand', collection: schema.authors })
                expect(warn).toHaveBeenCalledTimes(1)
                expect(String(warn.mock.calls[0]?.[0])).toContain(`"${AUTHORS}"`)
                await tick()
                // The key set of the address asks again for every value that it needs: each value in the remove and the
                // add of one frame, so that the server answers it in full.
                expect(s.unsubs()).toEqual([])
                const again = first
                expect(keysFrames(s, first?.id)).toEqual([{ t: 'keys', sub: first?.id, n: 2, add: [testId('a1'), testId('a2')], remove: [testId('a1'), testId('a2')] }])
                s.socket().receive({ t: 'keyed', sub: first?.id, n: 2, seq: 9, values: [testId('a1'), testId('a2')], rows: [author(testId('a1')), author(testId('a2'))], full: true })
                await waitFor(() => fresh.size === 2, 'the rows in the new collection')
                expect(stored(fresh)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
                s.socket().receive({ t: 'change', sub: again?.id, seq: 10, event: 'update', row: author(testId('a1'), 'Ann', 2) })
                s.socket().receive({ t: 'commit', seq: 10 })
                expect(fresh.get(testId('a1'))?.name).toBe('Ann')
                expect(s.authors.get(testId('a1'))?.name).toBe(nameOf(testId('a1')).toUpperCase())
                // A cleanup of the old collection does not disturb the key sets of the new one.
                await s.authors.cleanup()
                await tick()
                expect(keySubs(s, AUTHORS)).toHaveLength(1)
                expect(keysFrames(s, first?.id)).toHaveLength(1)
                expect(s.unsubs()).toEqual([])
                // A third registration replaces again, with no second warning for the address.
                createFerrobaseCollection({ connection: s.connection, package: 'expand', collection: schema.authors })
                expect(warn).toHaveBeenCalledTimes(1)
            } finally {
                warn.mockRestore()
            }
        })

        it('a load whose expand names a collection that is not registered rejects with unregistered_collection and sends no sub', async () => {
            const fakes = fakeSockets()
            const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
            connections.push(connection)
            fakes.sockets[0]?.fireOpen()
            fakes.sockets[0]?.receive(ready())
            const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
            const query = createLiveQueryCollection((q) => q.from({ note: notes.fetchRelations('author') }))
            await expect(query.preload()).rejects.toMatchObject({ code: 'unregistered_collection' })
            expect(fakes.sockets[0]?.frames().filter((frame) => frame.t === 'sub')).toEqual([])
        })
    })

    describe('views of fetchRelations', () => {
        it('is one cached view for each set of paths, with its own id; a view of the always-fetched paths is the collection', () => {
            const s = setup({ alwaysFetchRelations: ['author'] })
            const view = s.notes.fetchRelations('comments_via_note', 'author')
            expect(s.notes.fetchRelations('author', 'comments_via_note', 'comments_via_note')).toBe(view)
            expect(view.fetchRelations('comments_via_note')).toBe(view)
            expect(view.id).toBe(`${s.notes.id}?expand=author,comments_via_note`)
            expect(Object.getPrototypeOf(view)).toBe(s.notes)
            expect(s.notes.fetchRelations('author')).toBe(s.notes)
            expect(s.notes.fetchRelations()).toBe(s.notes)
        })

        it('a load through a view sends its paths, also the first load of an unordered query, which runs inside subscribeChanges; a load of the collection itself sends none', async () => {
            const s = setup()
            const base = await liveAll(s, s.notes, (sub) => ({ t: 'snapshot', sub: sub.id, rows: [], seq: 1 }))
            expect(base.sub).not.toHaveProperty('expand')
            const viewed = await liveAll(s, s.notes.fetchRelations('comments_via_note.author', 'author'), (sub) => ({ ...fullSnapshot(sub), rows: [] }))
            expect(viewed.sub.expand).toEqual(['author', 'comments_via_note.author'])
            expect(viewed.sub.where).toBeNull()
        })

        it('two views with other paths in two live queries at the same time make two subs; equal demands share one', async () => {
            const s = setup()
            const a = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }).where(({ note }) => eq(note.title, 'x')))
            const b = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('comments_via_note') }).where(({ note }) => eq(note.title, 'x')))
            const c = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }).where(({ note }) => eq(note.title, 'x')))
            const d = createLiveQueryCollection((q) => q.from({ note: s.notes }).where(({ note }) => eq(note.title, 'x')))
            for (const query of [a, b, c, d]) {
                void query.preload()
            }
            await waitFor(() => s.subs().length === 3, 'three subs')
            expect(s.subs().map((sub) => sub.expand ?? null)).toEqual([['author'], ['comments_via_note'], null])
        })

        it('every sub of a collection with alwaysFetchRelations carries them; a view adds its paths, sorted', async () => {
            const s = setup({ alwaysFetchRelations: ['comments_via_note', 'author'] })
            const base = await liveAll(s, s.notes, (sub) => ({ ...fullSnapshot(sub), rows: [], expanded: fullSnapshot(sub).expanded.slice(0, 2) }))
            expect(base.sub.expand).toEqual(['author', 'comments_via_note'])
            const viewed = await liveAll(s, s.notes.fetchRelations('comments_via_note.author'), (sub) => ({ ...fullSnapshot(sub), rows: [] }))
            expect(viewed.sub.expand).toEqual(['author', 'comments_via_note', 'comments_via_note.author'])
        })

        it('the loads of an ordered window through a view keep its paths: a tie load is served by the window with the same paths', async () => {
            const s = setup()
            const query = createLiveQueryCollection((q) =>
                q
                    .from({ note: s.notes.fetchRelations('author') })
                    .orderBy(({ note }) => note.title)
                    .limit(2)
            )
            const loaded = query.preload()
            await waitFor(() => s.subs().length === 1, 'the window sub')
            const window = s.subs()[0]
            expect(window).toMatchObject({ orderBy: [{ field: 'title', direction: 'asc', nulls: 'first' }], limit: 2, expand: ['author'] })
            s.socket().receive({
                t: 'snapshot',
                sub: window?.id,
                rows: [note(testId('n1'), testId('a1'), { title: 'a' }), note(testId('n2'), testId('a1'), { title: 'b' })],
                seq: 1,
                until: { value: 'b' },
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }],
            })
            await loaded
            await waitFor(() => !s.notes.isLoadingSubset, 'the loads to settle')
            expect(query.toArray.map((row) => row.id)).toEqual([testId('n1'), testId('n2')])
            // Core's tie load of the page's end value went to the adapter with the view's paths: the window covers it.
            expect(s.subs().filter((frame) => frame.keys === undefined)).toHaveLength(1)
        })

        it("a load of the collection's own subscription that runs while a view subscribes does not take the view's paths", async () => {
            const s = setup()
            const plain = s.notes.subscribeChanges(() => {}, { includeInitialState: false })
            let asked = false
            const options = {
                // Core reads its options inside subscribeChanges: the load of the plain subscription runs there.
                get includeInitialState() {
                    if (!asked) {
                        asked = true
                        plain.requestSnapshot({ where: new IR.Func('eq', [new IR.PropRef(['title']), new IR.Value('x')]) })
                    }
                    return false
                },
            }
            s.notes.fetchRelations('author').subscribeChanges(() => {}, options)
            expect(asked).toBe(true)
            await waitFor(() => s.subs().length === 1, 'the sub of the plain load')
            expect(s.subs()[0]).not.toHaveProperty('expand')
        })

        it('two views of other paths hash apart: each has its own enumerable id', () => {
            const s = setup()
            const a = s.notes.fetchRelations('author')
            const b = s.notes.fetchRelations('comments_via_note')
            expect(Object.entries(a)).toEqual([['id', `${s.notes.id}?expand=author`]])
            expect(Object.entries(b)).toEqual([['id', `${s.notes.id}?expand=comments_via_note`]])
        })

        it('the view types: only the expand paths of the collection, and the rows of the collection', () => {
            const s = setup()
            const view = s.notes.fetchRelations('author', 'comments_via_note.author')
            expectTypeOf(view).toEqualTypeOf<FerrobaseCollection<typeof schema.notes>>()
            expectTypeOf(view.get(testId('n1'))).toEqualTypeOf(s.notes.get(testId('n1')))
            expectTypeOf<FerrobaseRow<typeof schema.notes>>().toHaveProperty('author').toEqualTypeOf<string | null>()
            // @ts-expect-error: not a path of notes
            s.notes.fetchRelations('nothing')
            // @ts-expect-error: a path of comments, not of notes
            s.notes.fetchRelations('note')
            // @ts-expect-error: alwaysFetchRelations takes the paths of the collection only
            createFerrobaseCollection({ connection: s.connection, package: 'other', collection: schema.notes, alwaysFetchRelations: ['note'] })
        })
    })

    /** The key subscriptions that the socket carries: the `sub` frames with `keys`. */
    function keySubs(s: Setup, collection: string): SubFrame[] {
        return s.subs().filter((frame) => frame.keys !== undefined && frame.collection === collection)
    }

    /** The `keys` frames that the socket carries for a wire id. */
    function keysFrames(s: Setup, id: string | undefined): Record<string, unknown>[] {
        return s
            .socket(s.sockets.length - 1)
            .frames()
            .map((frame): Record<string, unknown> => ({ ...frame }))
            .filter((frame) => frame.t === 'keys' && frame.sub === id)
    }

    /** The next `keys` frame for a wire id, from the index `from` of the frames of the last socket: at once or when it goes. */
    async function nextKeys(s: Setup, id: string | undefined, from = 0): Promise<Record<string, unknown>> {
        return s.socket(s.sockets.length - 1).sentFrame((frame) => frame.t === 'keys' && frame.sub === id, from)
    }

    /** The next `sub` frame that `match` takes, of the last socket, from the index `from`: at once or when it goes. */
    async function nextSub(s: Setup, match: (frame: SubFrame) => boolean, from = 0): Promise<SubFrame> {
        const frame = await s.socket(s.sockets.length - 1).sentFrame((candidate) => candidate.t === 'sub' && match(candidate as unknown as SubFrame), from)
        return frame as unknown as SubFrame
    }

    /**
     * Resolves when `check` is true: at once, or at the first change of one of `collections` after which it is. It
     * waits on the change events of the collections, with no timer. A change subscription gets the delete of a row
     * only when it got the row before, so it starts with the rows that the store holds.
     */
    function until(collections: readonly { subscribeChanges(callback: () => void, options: { includeInitialState: boolean }): { unsubscribe(): void } }[], check: () => boolean): Promise<void> {
        if (check()) {
            return Promise.resolve()
        }
        return new Promise((resolve) => {
            const subscriptions: { unsubscribe(): void }[] = []
            for (const collection of collections) {
                subscriptions.push(
                    // With the initial state, so that the subscription has seen each row and gets its delete.
                    collection.subscribeChanges(
                        () => {
                            if (check()) {
                                for (const subscription of subscriptions) {
                                    subscription.unsubscribe()
                                }
                                resolve()
                            }
                        },
                        { includeInitialState: true }
                    )
                )
            }
        })
    }

    /** Preloads `query`, answers its `sub` (of the last socket) with `answer`, and waits for the load. */
    async function liveOf<Q extends { preload(): Promise<void> }>(s: Setup, query: Q, answer: (sub: SubFrame) => object) {
        const socket = s.socket(s.sockets.length - 1)
        const from = socket.sent.length
        const loaded = query.preload()
        const sub = await nextSub(s, (frame) => frame.keys === undefined, from)
        socket.receive(answer(sub))
        await loaded
        return { query, sub }
    }

    /** Lets the key frames of this tick go out: the key subscriptions send at the end of a tick. */
    async function tick() {
        await Promise.resolve()
        await Promise.resolve()
    }

    describe('filing into key sets', () => {
        it('files a snapshot into the target collections, every node before the root, deepest first; the key sets get the values with the snapshot number as since', async () => {
            const s = setup()
            s.watch()
            const { sub } = await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
            expect(sub.expand).toEqual([...FULL])
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))))
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n1'), testId('a2')), comment(testId('c2'), testId('n1'), testId('a1'))))
            // The comments' authors first (the deepest node), then the comments, then the notes' authors, then the notes.
            expect(s.log).toEqual(['authors insert a1', 'authors insert a2', 'comments insert c1', 'comments insert c2', 'notes insert n1', 'notes insert n2'])
            await tick()
            // One key set for the authors (the root's `author` and the comments' `author` share it), one for the comments.
            expect(keySubs(s, AUTHORS)).toEqual([{ t: 'sub', id: expect.any(String), collection: AUTHORS, keys: { field: 'id', values: [testId('a1'), testId('a2')] }, since: 3 }])
            expect(keySubs(s, COMMENTS)).toEqual([
                { t: 'sub', id: expect.any(String), collection: COMMENTS, keys: { field: 'note', values: [testId('n1'), testId('n2')] }, expand: ['author'], since: 3 },
            ])
        })

        it('a value of a back node whose parent is capped gets no since: the server sends all its rows', async () => {
            const s = setup()
            await liveAll(s, s.notes.fetchRelations('comments_via_note'), (sub) => ({
                ...fullSnapshot(sub),
                expanded: [{ ...(fullSnapshot(sub).expanded[1] as SnapshotFrame['expanded'][number]), capped: [testId('n1')] }],
            }))
            await tick()
            const subs = keySubs(s, COMMENTS)
            expect(subs.map((frame) => [frame.keys?.values, frame.since])).toEqual([[[testId('n1')], undefined]])
            expect(keysFrames(s, subs[0]?.id)).toEqual([{ t: 'keys', sub: subs[0]?.id, n: 2, add: [testId('n2')], since: 3 }])
        })

        it('a node that the server left out of expanded is not prefetched: its values go with no since, and the key subscription gives the related rows', async () => {
            const s = setup()
            await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: [] }))
            await tick()
            expect(stored(s.authors)).toEqual({})
            const subs = keySubs(s, AUTHORS)
            expect(subs.map((frame) => [[...(frame.keys?.values ?? [])].sort(), frame.since])).toEqual([[[testId('a1'), testId('a2')].sort(), undefined]])
            s.socket().receive({ t: 'snapshot', sub: subs[0]?.id, seq: 4, rows: [author(testId('a1')), author(testId('a2'))] })
            await tick()
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
            expect(s.reported).toEqual([])
        })

        it('a prefetched row that no need claims does not go in; an unknown delete is nothing', async () => {
            const s = setup()
            s.watch()
            const { sub } = await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({
                ...fullSnapshot(frame),
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a2')), author(testId('a9'))] }],
            }))
            expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'delete', id: testId('n7') })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tick()
            expect(s.log).toEqual([])
            expect(s.reported).toEqual([])
        })

        it('a link change adds the new value with the change number as since and removes the old one in one frame; the old row leaves at once', async () => {
            const s = setup()
            s.watch()
            const { sub } = await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
            await tick()
            const authorsSub = keySubs(s, AUTHORS)[0]
            s.socket().receive({ t: 'delta', sub: authorsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            s.log.length = 0
            s.socket().receive({
                t: 'change',
                sub: sub.id,
                seq: 5,
                event: 'update',
                row: note(testId('n2'), testId('a3'), { _version: 2 }),
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a3'))] }],
            })
            s.socket().receive({ t: 'commit', seq: 5 })
            expect(s.log).toEqual(['authors insert a3', 'notes update n2', 'authors delete a2'])
            await tick()
            expect(keysFrames(s, authorsSub?.id)).toEqual([{ t: 'keys', sub: authorsSub?.id, n: 2, add: [testId('a3')], remove: [testId('a2')], since: 5 }])
        })

        it('TanStack DB asks for the key of a join inside the write of the parent, and finds the value counted and its row in the store; a joined row never shows without its relation', async () => {
            const s = setup()
            const filing = registryOf(s.connection).filing
            const asked: string[] = []
            const load = filing.load.bind(filing)
            filing.load = (spec, values, signal) => {
                const set = filing.keySet(spec)
                for (const value of values) {
                    asked.push(`${nameOf(value)}: count ${set.ledger.count(value)}, stored ${s.authors.has(value)}, in a pass ${filing.active}`)
                }
                return load(spec, values, signal)
            }
            const query = createLiveQueryCollection((q) =>
                q
                    .from({ note: s.notes.fetchRelations('author') })
                    .join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                    .select(({ note, author }) => ({ id: note.id, name: author?.name }))
            )
            const shown: string[] = []
            query.subscribeChanges((changes) => {
                for (const change of changes) {
                    shown.push(`${change.type} ${nameOf(change.value.id)} ${change.value.name ?? 'no author'}`)
                }
            })
            await waitFor(() => s.subs().length === 1, 'the sub of the notes')
            const sub = s.subs()[0] as SubFrame
            s.socket().receive({ ...fullSnapshot(sub), expanded: fullSnapshot(sub).expanded.slice(0, 1) })
            await waitFor(() => query.size === 2, 'the joined rows')
            s.socket().receive({
                t: 'change',
                sub: sub.id,
                seq: 4,
                event: 'insert',
                row: note(testId('n3'), testId('a3')),
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a3'))] }],
            })
            s.socket().receive({ t: 'commit', seq: 4 })
            await waitFor(() => query.size === 3, 'n3')
            expect(asked).toEqual(['a1: count 1, stored true, in a pass true', 'a2: count 1, stored true, in a pass true', 'a3: count 1, stored true, in a pass true'])
            expect(shown).toEqual(['insert n1 A1', 'insert n2 A2', 'insert n3 A3'])
            // No plain sub for the authors: the join's loads went to the key set.
            expect(s.subs().filter((frame) => frame.collection === AUTHORS && frame.keys === undefined)).toEqual([])
            await query.cleanup()
        })

        it('a key set follows the server: a change of a live value updates the row, a row that moves to a value that is not live leaves', async () => {
            const s = setup()
            await liveAll(s, s.notes.fetchRelations('comments_via_note'), (frame) => ({ ...fullSnapshot(frame), expanded: [fullSnapshot(frame).expanded[1] as SnapshotFrame['expanded'][number]] }))
            await tick()
            const commentsSub = keySubs(s, COMMENTS)[0]
            s.socket().receive({ t: 'delta', sub: commentsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            s.socket().receive({ t: 'change', sub: commentsSub?.id, seq: 4, event: 'update', row: comment(testId('c1'), testId('n2'), testId('a2'), 2) })
            s.socket().receive({ t: 'commit', seq: 4 })
            expect(s.comments.get(testId('c1'))?.note).toBe(testId('n2'))
            s.socket().receive({ t: 'change', sub: commentsSub?.id, seq: 5, event: 'update', row: comment(testId('c1'), testId('n9'), testId('a2'), 3) })
            s.socket().receive({ t: 'commit', seq: 5 })
            expect(s.comments.has(testId('c1'))).toBe(false)
            expect(s.comments.has(testId('c2'))).toBe(true)
        })

        it('a keyed delta applies its deletes only to the rows of its own values', async () => {
            const s = setup()
            await liveAll(s, s.notes.fetchRelations('comments_via_note'), (frame) => ({ ...fullSnapshot(frame), expanded: [fullSnapshot(frame).expanded[1] as SnapshotFrame['expanded'][number]] }))
            await tick()
            const commentsSub = keySubs(s, COMMENTS)[0]
            s.socket().receive({ t: 'delta', sub: commentsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            // A new note n4 with a comment c4: its value goes in a keys frame; the keyed names c1 (of n1) as a delete.
            const notesSub = s.subs()[0] as SubFrame
            s.socket().receive({ t: 'change', sub: notesSub.id, seq: 6, event: 'insert', row: note(testId('n4'), null) })
            s.socket().receive({ t: 'commit', seq: 6 })
            await tick()
            const frame = keysFrames(s, commentsSub?.id).at(-1)
            expect(frame).toEqual({ t: 'keys', sub: commentsSub?.id, n: 2, add: [testId('n4')] })
            s.socket().receive({ t: 'keyed', sub: commentsSub?.id, n: 2, seq: 7, values: [testId('n4')], rows: [comment(testId('c4'), testId('n4'), null)], deletes: [testId('c1')], full: false })
            expect(Object.keys(stored(s.comments))).toEqual([testId('c1'), testId('c2'), testId('c4')].sort())
        })

        it('a self link files into the root collection itself: a row that the root and a key set hold leaves with its last holder', async () => {
            const s = setup()
            const { query, sub } = await liveAll(s, s.notes.fetchRelations('parent'), (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                rows: [note(testId('n1'), null, { parent: testId('n2') }), note(testId('n2'), null)],
                seq: 3,
                expanded: [{ path: 'parent', collection: NOTES, rows: [note(testId('n2'), null)] }],
            }))
            await tick()
            expect(keySubs(s, NOTES).map((frame) => frame.keys)).toEqual([{ field: 'id', values: [testId('n2')] }])
            // n2 leaves the root's rows; n1 still needs it, so it stays.
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'delete', id: testId('n2') })
            s.socket().receive({ t: 'commit', seq: 4 })
            expect(Object.keys(stored(s.notes))).toEqual([testId('n1'), testId('n2')].sort())
            // n1 leaves: nothing needs n2 any more.
            s.socket().receive({ t: 'change', sub: sub.id, seq: 5, event: 'delete', id: testId('n1') })
            s.socket().receive({ t: 'commit', seq: 5 })
            expect(stored(s.notes)).toEqual({})
            await query.cleanup()
        })

        it('a cleanup of the root collection lets go of the needs of its rows: the related rows leave and the key subscription ends', async () => {
            const s = setup()
            await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
            await tick()
            const authorsSub = keySubs(s, AUTHORS)[0]
            await s.notes.cleanup()
            await tick()
            expect(s.authors.size).toBe(0)
            expect(s.unsubs()).toContain(authorsSub?.id)
        })

        it('a refusal of the first sub with expand rejects the load with the server code; nothing is filed and no key subscription starts', async () => {
            const s = setup()
            const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
            const loaded = query.preload()
            await waitFor(() => s.subs().length === 1, 'the sub')
            s.socket().receive({ t: 'error', code: 'forbidden', message: 'no', id: s.subs()[0]?.id })
            await expect(loaded).rejects.toMatchObject({ code: 'forbidden' })
            await tick()
            expect(keySubs(s, AUTHORS)).toEqual([])
            expect(s.notes.size + s.authors.size).toBe(0)
        })

        it('an error that ends a subscription after its snapshot goes to the root health in a microtask; the related rows stay until the demand ends', async () => {
            const s = setup()
            const { query, sub } = await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
            s.socket().receive({ t: 'error', code: 'too_many_rows', message: 'too many', id: sub.id })
            expect(s.notes.health.failureReason).toBeNull()
            await Promise.resolve()
            expect(s.notes.health.failureReason?.cause).toMatchObject({ code: 'too_many_rows' })
            expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
            await query.cleanup()
            await tick()
            expect(s.notes.health.failureReason).toBeNull()
            expect(s.authors.size).toBe(0)
        })

        it('the end of the demand lets go of every value at once: the key subscriptions end, and the related rows leave after the root rows', async () => {
            const s = setup()
            s.watch()
            const { query, sub } = await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
            await tick()
            s.log.length = 0
            await query.cleanup()
            await tick()
            expect([...s.unsubs()].sort()).toEqual([sub.id, keySubs(s, COMMENTS)[0]?.id, keySubs(s, AUTHORS)[0]?.id].sort())
            expect(s.log.slice(0, 2)).toEqual(['notes delete n1', 'notes delete n2'])
            expect(s.log.slice(2).sort()).toEqual(['authors delete a1', 'authors delete a2', 'comments delete c1', 'comments delete c2'])
            expect(s.notes.size + s.authors.size + s.comments.size).toBe(0)
        })
    })


    /** A live query of the rows of `source` whose title is `title`; its load is the last `sub`. */
    async function liveTitled(s: Setup, source: FerrobaseCollection<typeof schema.notes>, title: string, answer: (sub: SubFrame) => object) {
        return liveOf(
            s,
            createLiveQueryCollection((q) => q.from({ note: source }).where(({ note }) => eq(note.title, title))),
            answer
        )
    }

    /** A live query of every row of `source`, as `liveAll`, with an event wait for its `sub`. */
    async function liveEvery(s: Setup, source: FerrobaseCollection<typeof schema.notes>, answer: (sub: SubFrame) => object) {
        return liveOf(
            s,
            createLiveQueryCollection((q) => q.from({ note: source })),
            answer
        )
    }

    /**
     * Records, at every change of the notes' or the authors' store, each note whose author is not in the authors'
     * store: a parent row without its related row.
     */
    function watchOrphans(s: Setup): string[] {
        const orphans: string[] = []
        const check = () => {
            for (const [id, row] of s.notes.state) {
                const linked = row.author
                if (typeof linked === 'string' && !s.authors.has(linked)) {
                    orphans.push(`${nameOf(String(id))} without ${nameOf(linked)}`)
                }
            }
        }
        s.notes.subscribeChanges(check)
        s.authors.subscribeChanges(check)
        return orphans
    }

    /** A note row with no `_version`: the holder table throws on it (a server defect). */
    function noVersion(row: Row): Row {
        return Object.fromEntries(Object.entries(row).filter(([field]) => field !== '_version'))
    }

    /** n1 (author a1) and n2 (author a2) through `author`, and the authors' key subscription answered with since 3. */
    async function authorsLive(s: Setup) {
        const { query, sub } = await liveEvery(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
        const authorsSub = await nextSub(s, (frame) => frame.collection === AUTHORS)
        s.socket().receive({ t: 'delta', sub: authorsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
        s.socket().receive({ t: 'commit', seq: 3 })
        return { query, sub, authorsSub }
    }

    describe('the version rule before the filing', () => {
        it('the filings follow the row that wins: an older root row of another subset does not move the need to its old author', async () => {
            const s = setup()
            const view = s.notes.fetchRelations('author')
            const a = await liveAll(s, view, (sub) => ({
                t: 'snapshot',
                sub: sub.id,
                seq: 3,
                rows: [note(testId('n1'), testId('a2'), { _version: 2 })],
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a2'))] }],
            }))
            // Subset B gets the older row of n1 (version 1, author a1).
            const b = await liveTitled(s, view, 'Note n1', (sub) => ({
                t: 'snapshot',
                sub: sub.id,
                seq: 3,
                rows: [note(testId('n1'), testId('a1'))],
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }],
            }))
            await a.query.cleanup()
            await tick()
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a2'), { _version: 2 })))
            expect(stored(s.authors)).toEqual(byId(author(testId('a2'))))
            await b.query.cleanup()
        })

        it('a key set files the row that wins: an older child row does not move its holder to an old parent value', async () => {
            const s = setup()
            const { sub } = await liveAll(s, s.notes.fetchRelations('comments_via_note'), (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                seq: 3,
                rows: [note(testId('n1'), null), note(testId('n2'), null)],
                expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n2'), null, 2)], capped: [] }],
            }))
            await tick()
            const commentsSub = keySubs(s, COMMENTS)[0]
            s.socket().receive({ t: 'delta', sub: commentsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            s.socket().receive({ t: 'change', sub: commentsSub?.id, seq: 4, event: 'update', row: comment(testId('c1'), testId('n1'), null, 1) })
            s.socket().receive({ t: 'commit', seq: 4 })
            expect(s.comments.get(testId('c1'))?.note).toBe(testId('n2'))
            // n2 leaves the notes: c1 (of n2) leaves with it.
            s.socket().receive({ t: 'change', sub: sub.id, seq: 5, event: 'delete', id: testId('n2') })
            s.socket().receive({ t: 'commit', seq: 5 })
            await tick()
            expect(stored(s.comments)).toEqual({})
        })
    })

    describe('live frames of a key subscription and pending values', () => {
        // One commit moves c1 from n1 (live) to a new note n2: the notes' change carries n2 with c1 as a prefetch, and
        // the comments' key subscription gets a live delete of c1, because c1 left the live value n1.
        async function moved(s: Setup) {
            const { sub } = await liveAll(s, s.notes.fetchRelations('comments_via_note'), (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                seq: 3,
                rows: [note(testId('n1'), null)],
                expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n1'), null)], capped: [] }],
            }))
            await tick()
            const commentsSub = keySubs(s, COMMENTS)[0]
            s.socket().receive({ t: 'delta', sub: commentsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            return { sub, commentsSub }
        }

        it('a live delete leaves a row under a pending value: the answer of that value decides it', async () => {
            const s = setup()
            const { sub, commentsSub } = await moved(s)
            s.socket().receive({
                t: 'change',
                sub: sub.id,
                seq: 4,
                event: 'insert',
                row: note(testId('n2'), null),
                expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n2'), null, 2)], capped: [] }],
            })
            s.socket().receive({ t: 'change', sub: commentsSub?.id, seq: 4, event: 'delete', id: testId('c1') })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tick()
            expect(keysFrames(s, commentsSub?.id).at(-1)).toEqual({ t: 'keys', sub: commentsSub?.id, n: 2, add: [testId('n2')], since: 4 })
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n2'), null, 2)))
            s.socket().receive({ t: 'keyed', sub: commentsSub?.id, n: 2, seq: 5, values: [testId('n2')], rows: [], deletes: [], full: false })
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n2'), null, 2)))
        })

        it('a live upsert puts the row under its value when the set counts it, also a pending value; the row never leaves the store', async () => {
            const s = setup()
            s.watch()
            const { sub, commentsSub } = await moved(s)
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: note(testId('n2'), null), expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] }] })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tick()
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: commentsSub?.id, seq: 5, event: 'update', row: comment(testId('c1'), testId('n2'), null, 2) })
            s.socket().receive({ t: 'commit', seq: 5 })
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n2'), null, 2)))
            s.socket().receive({ t: 'keyed', sub: commentsSub?.id, n: 2, seq: 6, values: [testId('n2')], rows: [comment(testId('c1'), testId('n2'), null, 2)], deletes: [], full: false })
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n2'), null, 2)))
            // n1 lets go of its value: c1 is under n2 now, and stays.
            s.socket().receive({ t: 'change', sub: sub.id, seq: 7, event: 'delete', id: testId('n1') })
            s.socket().receive({ t: 'commit', seq: 7 })
            await tick()
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n2'), null, 2)))
            expect(s.log.filter((entry) => entry.startsWith('comments delete'))).toEqual([])
        })
    })

    describe('a pass that throws starts a new sync run', () => {
        it('a row with no _version in step 3: handler_failed is reported once; no row leaves and no note is without its author while everything is asked again; the stores end as a fresh client\'s', async () => {
            const s = setup()
            const { sub, authorsSub } = await authorsLive(s)
            const orphans = watchOrphans(s)
            const subsBefore = s.subs().length
            s.socket().receive({
                t: 'change',
                sub: sub.id,
                seq: 4,
                event: 'insert',
                row: noVersion(note(testId('n3'), testId('a3'))),
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a3'))] }],
            })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tick()
            expect(s.reported.map((error) => error.code)).toEqual(['handler_failed'])
            // The notes subscribe again from nothing (no since); the old sub ends.
            expect(s.unsubs()).toEqual([sub.id])
            const again = s.subs().slice(subsBefore).filter((frame) => frame.collection === NOTES)
            expect(again).toEqual([{ t: 'sub', id: expect.any(String), collection: NOTES, where: null, expand: ['author'] }])
            // The authors' key set sends every counted value again, also a3 of the pass that threw.
            expect(keysFrames(s, authorsSub?.id)).toEqual([{ t: 'keys', sub: authorsSub?.id, n: 2, add: [testId('a1'), testId('a2'), testId('a3')], remove: [testId('a1'), testId('a2')] }])
            // No row left a store.
            expect(Object.keys(stored(s.notes))).toEqual([testId('n1'), testId('n2')])
            expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2'), testId('a3')])
            const fresh = again[0] as SubFrame
            s.socket().receive({
                t: 'snapshot',
                sub: fresh.id,
                seq: 5,
                rows: [note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2')), note(testId('n3'), testId('a3'))],
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a2')), author(testId('a3'))] }],
            })
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: 2, seq: 5, values: [testId('a1'), testId('a2'), testId('a3')], rows: [author(testId('a1')), author(testId('a2')), author(testId('a3'))], full: true })
            s.socket().receive({ t: 'commit', seq: 5 })
            await registryOf(s.connection).filing.idle()
            await tick()
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2')), note(testId('n3'), testId('a3'))))
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2')), author(testId('a3'))))
            const set = registryOf(s.connection).filing.keySet({ address: AUTHORS, field: 'id', paths: [] })
            expect([testId('a1'), testId('a2'), testId('a3')].map((value) => [set.ledger.count(value), set.ledger.isLive(value)])).toEqual([
                [1, true],
                [1, true],
                [1, true],
            ])
            expect(keysFrames(s, authorsSub?.id).length).toBe(1)
            expect(orphans).toEqual([])
            expect(s.reported.map((error) => error.code)).toEqual(['handler_failed'])
        })

        it('a key set made inside the pass that threw is no orphan: the first snapshot that throws, then the snapshot of the recovery, give the right rows and live values, and the load resolves', async () => {
            const s = setup()
            const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('comments_via_note') }))
            const loaded = query.preload()
            const first = await nextSub(s, () => true)
            s.socket().receive({
                t: 'snapshot',
                sub: first.id,
                seq: 3,
                rows: [note(testId('n1'), null), noVersion(note(testId('n2'), null))],
                expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n1'), null)], capped: [] }],
            })
            await tick()
            const second = s.subs().filter((frame) => frame.collection === NOTES).at(-1) as SubFrame
            expect(second.id).not.toBe(first.id)
            s.socket().receive({
                t: 'snapshot',
                sub: second.id,
                seq: 4,
                rows: [note(testId('n1'), null), note(testId('n2'), null)],
                expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n1'), null)], capped: [] }],
            })
            await loaded
            await tick()
            const commentsSub = keySubs(s, COMMENTS).at(-1)
            expect(commentsSub?.keys?.values).toEqual([testId('n1'), testId('n2')])
            s.socket().receive({ t: 'delta', sub: commentsSub?.id, since: 4, seq: 4, rows: [], deletes: [] })
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n1'), null)))
            const set = registryOf(s.connection).filing.keySet({ address: COMMENTS, field: 'note', paths: [] })
            expect([testId('n1'), testId('n2')].map((value) => [set.ledger.count(value), set.ledger.isLive(value)])).toEqual([
                [1, true],
                [1, true],
            ])
            // n1 leaves: c1 leaves with it, with no other holder of the same name left behind.
            s.socket().receive({ t: 'change', sub: second.id, seq: 5, event: 'delete', id: testId('n1') })
            s.socket().receive({ t: 'commit', seq: 5 })
            await tick()
            expect(stored(s.comments)).toEqual({})
            await query.cleanup()
        })

        it('an answer whose pass throws stays answered on the wire: the key set asks again with a higher n, and the load resolves; a second throw during the recovery fails the load', async () => {
            const s = setup()
            s.authors.startSyncImmediate()
            const filing = registryOf(s.connection).filing
            const load = filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a1')])
            if (load.ready === true) throw new Error('the load is not ready at once')
            await tick()
            const authorsSub = keySubs(s, AUTHORS)[0]
            s.socket().receive({ t: 'snapshot', sub: authorsSub?.id, seq: 2, rows: [noVersion(author(testId('a1')))] })
            await tick()
            expect(keysFrames(s, authorsSub?.id)).toEqual([{ t: 'keys', sub: authorsSub?.id, n: 2, add: [testId('a1')], remove: [testId('a1')] }])
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: 2, seq: 3, values: [testId('a1')], rows: [author(testId('a1'))], full: true })
            await load.ready
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
            load.release()

            const other = filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a2')])
            if (other.ready === true) throw new Error('the load is not ready at once')
            const outcome = other.ready.then(
                () => 'resolved',
                (error: FerrobaseError) => error.code
            )
            // The set ended with its last need; a2 makes a new key subscription.
            const second = await nextSub(s, (frame) => frame.collection === AUTHORS && frame.keys?.values.includes(testId('a2')) === true)
            expect(keySubs(s, AUTHORS).length).toBe(2)
            expect(second?.keys).toEqual({ field: 'id', values: [testId('a2')] })
            s.socket().receive({ t: 'snapshot', sub: second?.id, seq: 4, rows: [noVersion(author(testId('a2')))] })
            await nextKeys(s, second?.id)
            expect(keysFrames(s, second?.id)).toEqual([{ t: 'keys', sub: second?.id, n: 2, add: [testId('a2')], remove: [testId('a2')] }])
            // The answer of the recovery throws again: the loop guard ends the key set, and its load fails.
            s.socket().receive({ t: 'keyed', sub: second?.id, n: 2, seq: 5, values: [testId('a2')], rows: [noVersion(author(testId('a2')))], full: true })
            expect(await outcome).toBe('handler_failed')
            other.release()
        })

        it('the end of a subset inside a pass that throws: after the answers of the recovery the dead owner has no counts and no rows; a new load works', async () => {
            const s = setup()
            const { query, authorsSub } = await authorsLive(s)
            const release = vi.spyOn(SubsetRows.prototype, 'release').mockImplementationOnce(() => {
                throw new Error('the store refuses once')
            })
            await query.cleanup().catch(() => undefined)
            release.mockRestore()
            await nextKeys(s, authorsSub?.id)
            expect(keysFrames(s, authorsSub?.id)).toEqual([{ t: 'keys', sub: authorsSub?.id, n: 2, add: [testId('a1'), testId('a2')], remove: [testId('a1'), testId('a2')] }])
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: 2, seq: 5, values: [testId('a1'), testId('a2')], rows: [author(testId('a1')), author(testId('a2'))], full: true })
            // The end of the recovery lets go of the dead owner's rows and of the authors that they needed: the authors'
            // key set ends in the same pass.
            await s.socket().sentFrame((frame) => frame.t === 'unsub' && frame.id === authorsSub?.id)
            expect([s.authors.size, s.notes.size]).toEqual([0, 0])
            const again = await liveEvery(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame, 6), expanded: fullSnapshot(frame, 6).expanded.slice(0, 1) }))
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
            await again.query.cleanup()
        })
    })

    describe('the recovery keeps every need and every held row (fix round 2)', () => {
        it('a load made inside a pass that throws is sent by the recovery: its new key set subscribes, and the join shows the author', async () => {
            const s = setup()
            const query = createLiveQueryCollection((q) =>
                q
                    .from({ note: s.notes.fetchRelations('comments_via_note') })
                    .join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                    .select(({ note, author }) => ({ id: note.id, name: author?.name }))
            )
            const loaded = query.preload()
            const first = await nextSub(s, () => true)
            s.socket().receive({ t: 'snapshot', sub: first.id, seq: 3, rows: [note(testId('n1'), null)], expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] }] })
            await loaded
            await tick()
            const commentsSub = keySubs(s, COMMENTS)[0]
            s.socket().receive({ t: 'delta', sub: commentsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            expect(keySubs(s, AUTHORS)).toEqual([])
            // n1 gets the author a2: TanStack DB loads a2 inside the write of n1 (a new key set); then step 5 throws.
            const release = vi.spyOn(KeyLedger.prototype, 'release').mockImplementationOnce(() => {
                throw new Error('a release throws once')
            })
            s.socket().receive({ t: 'change', sub: first.id, seq: 4, event: 'update', row: note(testId('n1'), testId('a2'), { _version: 2 }), expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] }] })
            s.socket().receive({ t: 'commit', seq: 4 })
            release.mockRestore()
            await tick()
            expect(s.reported.map((error) => error.code)).toEqual(['handler_failed'])
            const authorsSub = keySubs(s, AUTHORS)
            expect(authorsSub.map((frame) => frame.keys)).toEqual([{ field: 'id', values: [testId('a2')] }])
            s.socket().receive({ t: 'snapshot', sub: authorsSub[0]?.id, seq: 4, rows: [author(testId('a2'))] })
            const notesAgain = s.subs().filter((frame) => frame.collection === NOTES).at(-1) as SubFrame
            s.socket().receive({ t: 'snapshot', sub: notesAgain.id, seq: 4, rows: [note(testId('n1'), testId('a2'), { _version: 2 })], expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] }] })
            const asked = await nextKeys(s, commentsSub?.id)
            s.socket().receive({ t: 'keyed', sub: commentsSub?.id, n: asked?.n, seq: 5, values: [testId('n1')], rows: [], full: true })
            await until([query], () => query.toArray.find((row) => row.id === testId('n1'))?.name === 'A2')
            await query.cleanup()
        })

        it('a subset that ends during its recovery does not hold back the end of the recovery: the rows of the pass that threw leave', async () => {
            const s = setup()
            const view = s.notes.fetchRelations('author')
            const { sub, authorsSub } = await authorsLive(s)
            const other = await liveTitled(s, view, 'Note n1', (frame) => ({ t: 'snapshot', sub: frame.id, seq: 3, rows: [note(testId('n1'), testId('a1'))], expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }] }))
            // n3 with a3 throws in step 3, after step 2 wrote a3.
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: noVersion(note(testId('n3'), testId('a3'))), expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a3'))] }] })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tick()
            expect(s.authors.has(testId('a3'))).toBe(true)
            // The second subset ends before the answer of its recovery.
            await other.query.cleanup()
            await tick()
            // n3 is gone on the server: the answers do not have it.
            const notesAgain = s.subs().filter((frame) => frame.collection === NOTES && frame.where === null).at(-1) as SubFrame
            s.socket().receive({ t: 'snapshot', sub: notesAgain.id, seq: 5, rows: [note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))], expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a2'))] }] })
            const asked = await nextKeys(s, authorsSub?.id)
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: asked?.n, seq: 5, values: asked?.add, rows: [author(testId('a1')), author(testId('a2'))], full: true })
            await until([s.authors], () => !s.authors.has(testId('a3')))
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))))
        })

        it('the rows of a failed subset keep their related rows through a recovery', async () => {
            const s = setup()
            const view = s.notes.fetchRelations('author')
            const failed = await liveEvery(s, view, (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
            const authorsSub = await nextSub(s, (frame) => frame.collection === AUTHORS)
            s.socket().receive({ t: 'delta', sub: authorsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            s.socket().receive({ t: 'error', code: 'too_many_rows', message: 'too many', id: failed.sub.id })
            const other = await liveTitled(s, view, 'Note n1', (frame) => ({ t: 'snapshot', sub: frame.id, seq: 3, rows: [note(testId('n1'), testId('a1'))], expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }] }))
            s.socket().receive({ t: 'change', sub: other.sub.id, seq: 4, event: 'update', row: noVersion(note(testId('n1'), testId('a1'))) })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tick()
            const otherAgain = s.subs().filter((frame) => frame.collection === NOTES).at(-1) as SubFrame
            s.socket().receive({ t: 'snapshot', sub: otherAgain.id, seq: 5, rows: [note(testId('n1'), testId('a1'))], expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }] })
            const asked = await nextKeys(s, authorsSub?.id)
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: asked?.n, seq: 5, values: asked?.add, rows: [author(testId('a1')), author(testId('a2'))], full: true })
            await registryOf(s.connection).filing.idle()
            await tick()
            // n2 is a row of the failed subset only: it and its author a2 stay until the demand ends.
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))))
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
            await other.query.cleanup()
            await failed.query.cleanup()
        })

        it('a live delete skipped for a pending value is applied when the answer of the value is a delta', async () => {
            const s = setup()
            const { sub, commentsSub } = await (async () => {
                const made = await liveEvery(s, s.notes.fetchRelations('comments_via_note'), (frame) => ({
                    t: 'snapshot',
                    sub: frame.id,
                    seq: 3,
                    rows: [note(testId('n1'), null)],
                    expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] }],
                }))
                const keyed = await nextSub(s, (frame) => frame.collection === COMMENTS)
                s.socket().receive({ t: 'delta', sub: keyed?.id, since: 3, seq: 3, rows: [], deletes: [] })
                return { sub: made.sub, commentsSub: keyed }
            })()
            // n2 comes in at 6 with no comment: n2 goes in a keys frame with since 6.
            s.socket().receive({ t: 'change', sub: sub.id, seq: 6, event: 'insert', row: note(testId('n2'), null), expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] }] })
            s.socket().receive({ t: 'commit', seq: 6 })
            await tick()
            const add = keysFrames(s, commentsSub?.id).at(-1)
            expect(add).toEqual({ t: 'keys', sub: commentsSub?.id, n: 2, add: [testId('n2')], since: 6 })
            // A live upsert of the server's old set (commit 5) files c1 under the pending n2; a live delete at 6 is
            // skipped for the pending value; the delta from 6 does not carry it.
            s.socket().receive({ t: 'change', sub: commentsSub?.id, seq: 5, event: 'update', row: comment(testId('c1'), testId('n2'), null, 2) })
            s.socket().receive({ t: 'change', sub: commentsSub?.id, seq: 6, event: 'delete', id: testId('c1') })
            expect(s.comments.has(testId('c1'))).toBe(true)
            s.socket().receive({ t: 'keyed', sub: commentsSub?.id, n: 2, seq: 7, values: [testId('n2')], rows: [], deletes: [], full: false })
            expect(stored(s.comments)).toEqual({})
        })

        it('a pass with no owner that throws, on a connection with no reportError, reports through globalThis.reportError', () => {
            const s = setup()
            const reported: unknown[] = []
            vi.stubGlobal('reportError', (error: unknown) => reported.push(error))
            try {
                const filing = new Filing({ ...s.connection, reportError: undefined }, () => undefined)
                filing.pass(() => {
                    throw new Error('a defect')
                })
            } finally {
                vi.unstubAllGlobals()
            }
            expect(reported).toEqual([expect.objectContaining({ code: 'handler_failed' })])
        })

        it('a pass with no owner that throws, with no reportError on the connection or on globalThis (React Native), reports through console.error', () => {
            const s = setup()
            const reported: unknown[] = []
            vi.stubGlobal('reportError', undefined)
            const spy = vi.spyOn(console, 'error').mockImplementation((error: unknown) => {
                reported.push(error)
            })
            try {
                const filing = new Filing({ ...s.connection, reportError: undefined }, () => undefined)
                filing.pass(() => {
                    throw new Error('a defect')
                })
            } finally {
                spy.mockRestore()
                vi.unstubAllGlobals()
            }
            expect(reported).toEqual([expect.objectContaining({ code: 'handler_failed' })])
        })

        it.each([['onReady'], ['onClose'], ['onReady and onClose']])('a connection with no %s (a wrapper that left them out) is reported once: the key sets lose retry and recovery (final review M6)', (left) => {
            const s = setup()
            const reported: FerrobaseError[] = []
            const wrapper: Connection = { ...s.connection, reportError: (error) => reported.push(error) }
            if (left.includes('onReady')) wrapper.onReady = undefined
            if (left.includes('onClose')) wrapper.onClose = undefined
            const filing = new Filing(wrapper, () => undefined)
            filing.pass(() => {})
            expect(reported).toEqual([expect.objectContaining({ code: 'incomplete_connection', message: expect.stringContaining(left.includes('onReady') ? 'onReady' : 'onClose') })])
        })

        it('a connection with onReady and onClose is not reported', () => {
            const s = setup()
            const reported: FerrobaseError[] = []
            new Filing({ ...s.connection, reportError: (error) => reported.push(error) }, () => undefined)
            expect(reported).toEqual([])
        })

        it('close() ends a plain load that waits for its first snapshot with no rows and no error (final review I4: it does not wait for ever); a subscription that has its snapshot keeps its rows', async () => {
            const s = setup()
            const written = stderrLines()
            const answered = createLiveQueryCollection((q) => q.from({ note: s.notes }))
            await liveOf(s, answered, (frame) => ({ t: 'snapshot', sub: frame.id, seq: 3, rows: [note(testId('n1'), testId('a1'))] }))
            const waiting = createLiveQueryCollection((q) => q.from({ author: s.authors }))
            const loaded = waiting.preload().then(
                () => 'resolved',
                (error: FerrobaseError) => error.code
            )
            await nextSub(s, (frame) => frame.collection === AUTHORS)
            s.connection.close()
            expect(await loaded).toBe('resolved')
            expect({ status: waiting.status, size: waiting.size }).toEqual({ status: 'ready', size: 0 })
            expect(s.notes.has(testId('n1'))).toBe(true)
            expect(s.reported).toEqual([])
            expect(written()).toEqual([])
        })

        it('a close with mounted live queries that wait (a plain load, and the key set of a join) writes nothing to stderr', async () => {
            const s = setup()
            const written = stderrLines()
            const plain = mounted(createLiveQueryCollection((q) => q.from({ comment: s.comments })))
            await nextSub(s, (frame) => frame.collection === COMMENTS)
            const joined = mounted(
                createLiveQueryCollection((q) => q.from({ note: s.notes }).join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left'))
            )
            const sub = await nextSub(s, (frame) => frame.collection === NOTES)
            s.socket().receive({ t: 'snapshot', sub: sub.id, seq: 3, rows: [note(testId('n1'), testId('a1'))] })
            await nextSub(s, (frame) => frame.collection === AUTHORS && frame.keys !== undefined)
            const settled = Promise.allSettled([plain.preload(), joined.preload()])
            s.connection.close()
            expect((await settled).map((each) => each.status)).toEqual(['fulfilled', 'fulfilled'])
            expect([plain.status, joined.status]).toEqual(['ready', 'ready'])
            expect(s.reported).toEqual([])
            expect(written()).toEqual([])
        })

        it('close() inside a store commit (a change callback of TanStack DB) runs no filing pass and makes no store write there: the waiting load ends in a later microtask (fix pass 2, F6)', async () => {
            const s = setup()
            const answered = createLiveQueryCollection((q) => q.from({ note: s.notes }))
            const { sub } = await liveOf(s, answered, (frame) => ({ t: 'snapshot', sub: frame.id, seq: 3, rows: [note(testId('n1'), testId('a1'))] }))
            const waiting = createLiveQueryCollection((q) => q.from({ author: s.authors }))
            let outcome = 'pending'
            const loaded = waiting.preload().then(
                () => {
                    outcome = 'resolved'
                },
                (error: FerrobaseError) => {
                    outcome = error.code
                }
            )
            await nextSub(s, (frame) => frame.collection === AUTHORS)
            // Every store write of the three collections, and where it ran.
            let inClose = false
            const nested: string[] = []
            for (const [name, collection] of [['notes', s.notes], ['authors', s.authors], ['comments', s.comments]] as const) {
                const state = (collection as unknown as { _state: { acceptSyncTransaction(transaction: unknown): void } })._state
                const accept = state.acceptSyncTransaction.bind(state)
                state.acceptSyncTransaction = (transaction) => {
                    if (inClose) nested.push(name)
                    accept(transaction)
                }
            }
            // Every pass of the filing (a pass runs the sweeps, which write to the store) that runs inside close().
            const filing = registryOf(s.connection).filing
            const pass = filing.pass.bind(filing)
            filing.pass = ((body, owner) => {
                if (inClose) nested.push('pass')
                return pass(body, owner)
            }) as typeof filing.pass
            let atClose = ''
            const watch = s.notes.subscribeChanges(() => {
                inClose = true
                try {
                    s.connection.close()
                } finally {
                    inClose = false
                }
                atClose = outcome
            })
            s.socket().receive({ t: 'change', sub: sub?.id, seq: 4, event: 'insert', row: note(testId('n2'), testId('a1')) })
            s.socket().receive({ t: 'commit', seq: 4 })
            await loaded
            watch.unsubscribe()
            expect({ nested, atClose, outcome }).toEqual({ nested: [], atClose: 'pending', outcome: 'resolved' })
        })

        it('close() ends the key sets: a load that waits ends with no rows and no error', async () => {
            const s = setup()
            s.authors.startSyncImmediate()
            const load = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a1')])
            await tick()
            s.connection.close()
            await expect(load.ready).resolves.toBeUndefined()
            expect(s.authors.size).toBe(0)
            load.release()
        })

        // `closed` is for a load that waited at the close; a call after the close gets `offline`, as every other call
        // of a closed connection does (the review of Tasks 17 and 18).
        it('a key-set load after close() fails at once with offline, not closed', async () => {
            const s = setup()
            s.authors.startSyncImmediate()
            const first = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a1')])
            await tick()
            s.connection.close()
            await first.ready
            // The first load still holds the set: the later load reads the set's code.
            const later = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a2')])
            await expect(later.ready).rejects.toMatchObject({ code: 'offline' })
            later.release()
            first.release()
        })
    })

    describe('the end of a recovery (fix round 3)', () => {
        /**
         * The notes (with their authors) and a plain live query of the comments; then n3 with a3 throws in step 3,
         * after step 2 wrote a3. The recovery asks the notes, the comments and the authors again.
         */
        async function throwWithComments(s: Setup) {
            const { sub, authorsSub } = await authorsLive(s)
            const comments = await liveOf(s, createLiveQueryCollection((q) => q.from({ comment: s.comments })), (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                seq: 3,
                rows: [comment(testId('c1'), testId('n1'), null)],
            }))
            const from = s.socket().sent.length
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: noVersion(note(testId('n3'), testId('a3'))), expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a3'))] }] })
            s.socket().receive({ t: 'commit', seq: 4 })
            await s.reports(1)
            const notesAgain = await nextSub(s, (frame) => frame.collection === NOTES, from)
            const asked = await nextKeys(s, authorsSub?.id, from)
            expect(s.authors.has(testId('a3'))).toBe(true)
            return { comments, notesAgain, authorsSub, asked }
        }

        // The answers of the notes and of the authors: n3 is gone on the server, a3 is not.
        function answerNotesAndAuthors(s: Setup, notesAgain: SubFrame, authorsSub: SubFrame | undefined, asked: Record<string, unknown>) {
            s.socket().receive({ t: 'snapshot', sub: notesAgain.id, seq: 5, rows: [note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))], expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a2'))] }] })
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: asked.n, seq: 5, values: asked.add, rows: [author(testId('a1')), author(testId('a2')), author(testId('a3'))], full: true })
            s.socket().receive({ t: 'commit', seq: 5 })
        }

        it('a cleanup of a collection during a recovery settles its subsets: the recovery ends, and the sweeps are free again', async () => {
            const s = setup()
            const { comments, notesAgain, authorsSub, asked } = await throwWithComments(s)
            await s.comments.cleanup()
            await comments.query.cleanup()
            answerNotesAndAuthors(s, notesAgain, authorsSub, asked)
            // The last answer settles the recovery; its end runs in a microtask, and the sweeps are free again.
            await tick()
            expect(registryOf(s.connection).filing.recovering).toBe(false)
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
        })

        it('a reload() of a collection during a recovery settles its old subsets: the recovery ends, and the sweeps are free again', async () => {
            const s = setup()
            const { notesAgain, authorsSub, asked } = await throwWithComments(s)
            const from = s.socket().sent.length
            const reloaded = s.comments.reload()
            // The new sync run of the comments asks again; its answer is not part of the recovery.
            const commentsAgain = await nextSub(s, (frame) => frame.collection === COMMENTS, from)
            s.socket().receive({ t: 'snapshot', sub: commentsAgain.id, seq: 5, rows: [comment(testId('c1'), testId('n1'), null)] })
            await reloaded
            answerNotesAndAuthors(s, notesAgain, authorsSub, asked)
            // The last answer settles the recovery; its end runs in a microtask, and the sweeps are free again.
            await tick()
            expect(registryOf(s.connection).filing.recovering).toBe(false)
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
        })

        it('a close() of the connection during a recovery settles every subscription: the recovery ends', async () => {
            const s = setup()
            await throwWithComments(s)
            s.connection.close()
            // The close settles every owner; the end of the recovery runs in a microtask and lets go of a3, which only
            // n3 of the pass that threw needed.
            await tick()
            expect(registryOf(s.connection).filing.recovering).toBe(false)
            expect(s.authors.has(testId('a3'))).toBe(false)
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))))
        })

        it('a store write that throws at every call in the end of a recovery is reported once: no new recovery, the state stays as the answers made it, and the filing is degraded', async () => {
            const s = setup()
            const { query, authorsSub } = await authorsLive(s)
            // The holder table of the notes refuses every release of a subset: the end of the query throws, and so does
            // the end of the recovery, which lets go of the rows of that ended subset.
            const original = SubsetRows.prototype.release
            const release = vi.spyOn(SubsetRows.prototype, 'release').mockImplementation(function (this: SubsetRows, owner: string) {
                if (!owner.startsWith('k:')) {
                    throw new Error('the store refuses every release of a subset')
                }
                return original.call(this, owner)
            })
            try {
                const from = s.socket().sent.length
                await query.cleanup().catch(() => undefined)
                await s.reports(1)
                const asked = await nextKeys(s, authorsSub?.id, from)
                const before = s.socket().sent.length
                s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: asked.n, seq: 5, values: asked.add, rows: [author(testId('a1')), author(testId('a2'))], full: true })
                await s.reports(2)
                await tick()
                expect(s.reported.map((error) => error.code)).toEqual(['handler_failed', 'handler_failed'])
                // No new recovery: no subscription asks again.
                expect(s.socket().frames().slice(before).filter((frame) => frame.t === 'sub' || frame.t === 'keys')).toEqual([])
                await registryOf(s.connection).filing.idle()
                expect(registryOf(s.connection).filing.state).toBe('degraded')
                // The rows stay as the answers left them.
                expect(Object.keys(stored(s.notes))).toEqual([testId('n1'), testId('n2')])
                expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
            } finally {
                release.mockRestore()
            }
        })

        it('a degraded filing stays degraded at a new sync run of one collection; at the next ready it finishes once the answers of that ready are in: the counts that the failed end left too high are corrected, and the rows that nothing needs leave', async () => {
            const s = setup()
            const { query, authorsSub } = await authorsLive(s)
            const original = SubsetRows.prototype.release
            const release = vi.spyOn(SubsetRows.prototype, 'release').mockImplementation(function (this: SubsetRows, owner: string) {
                if (!owner.startsWith('k:')) {
                    throw new Error('the store refuses every release of a subset')
                }
                return original.call(this, owner)
            })
            const from = s.socket().sent.length
            await query.cleanup().catch(() => undefined)
            await s.reports(1)
            const asked = await nextKeys(s, authorsSub?.id, from)
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: asked.n, seq: 5, values: asked.add, rows: [author(testId('a1')), author(testId('a2'))], full: true })
            await s.reports(2)
            await registryOf(s.connection).filing.idle()
            release.mockRestore()
            expect(registryOf(s.connection).filing.state).toBe('degraded')
            // A new sync run of the comments: the degraded state of the other collections stays.
            const comments = await liveOf(s, createLiveQueryCollection((q) => q.from({ comment: s.comments })), (frame) => ({ t: 'snapshot', sub: frame.id, seq: 5, rows: [] }))
            expect(registryOf(s.connection).filing.state).toBe('degraded')
            // The authors' counts are too high (the release of n1 and n2 threw): a1 and a2 stay live with no note.
            expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
            vi.useFakeTimers()
            s.socket().fireClose()
            vi.advanceTimersByTime(250)
            vi.useRealTimers()
            s.socket(1).fireOpen()
            s.socket(1).receive(ready(6, 'a'.repeat(32), true))
            await tick()
            // The subscriptions of the ready wait for their answers: so does the filing.
            expect(registryOf(s.connection).filing.state).toBe('asking')
            const keyed = keySubs(s, AUTHORS)
            const commentsAgain = s.subs().find((frame) => frame.collection === COMMENTS && frame.keys === undefined) as SubFrame
            s.socket(1).receive({ t: 'delta', sub: keyed[0]?.id, since: 5, seq: 6, rows: [], deletes: [] })
            s.socket(1).receive({ t: 'delta', sub: commentsAgain.id, since: 5, seq: 6, rows: [], deletes: [] })
            await registryOf(s.connection).filing.idle()
            expect(registryOf(s.connection).filing.state).toBe('idle')
            // The end ran again: the rows of the ended subset leave, the authors' counts go to 0, and the key set ends.
            await s.socket(1).sentFrame((frame) => frame.t === 'unsub' && frame.id === keyed[0]?.id)
            expect(stored(s.notes)).toEqual({})
            expect(stored(s.authors)).toEqual({})
            await comments.query.cleanup()
        })

        it('the rows of a key set under a value that is no longer counted (a release that threw before they moved) file no needs after the recovery', async () => {
            const s = setup()
            const view = s.notes.fetchRelations('comments_via_note', 'comments_via_note.author')
            const notes = await liveEvery(s, view, (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                seq: 3,
                rows: [note(testId('n1'), null)],
                expanded: [
                    { path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n1'), testId('a2'))], capped: [] },
                    { path: 'comments_via_note.author', collection: AUTHORS, rows: [author(testId('a2'))] },
                ],
            }))
            const commentsSub = await nextSub(s, (frame) => frame.collection === COMMENTS)
            const authorsSub = await nextSub(s, (frame) => frame.collection === AUTHORS)
            s.socket().receive({ t: 'delta', sub: commentsSub.id, since: 3, seq: 3, rows: [], deletes: [] })
            s.socket().receive({ t: 'delta', sub: authorsSub.id, since: 3, seq: 3, rows: [], deletes: [] })
            // A plain query of the comments holds c1 too, so c1 stays in its store.
            const plain = await liveOf(s, createLiveQueryCollection((q) => q.from({ comment: s.comments })), (frame) => ({ t: 'snapshot', sub: frame.id, seq: 3, rows: [comment(testId('c1'), testId('n1'), testId('a2'))] }))
            const original = SubsetRows.prototype.release
            let refused = false
            const release = vi.spyOn(SubsetRows.prototype, 'release').mockImplementation(function (this: SubsetRows, owner: string) {
                if (!refused && owner.endsWith(testId('n1'))) {
                    refused = true
                    throw new Error('the store refuses the release of n1 once')
                }
                return original.call(this, owner)
            })
            const from = s.socket().sent.length
            await notes.query.cleanup().catch(() => undefined)
            release.mockRestore()
            expect(refused).toBe(true)
            // The plain query of the comments subscribes again, and the authors' key set asks for a2 again (a2 is still
            // counted: the needs of c1 were not released). Their answers end the recovery.
            const plainAgain = await nextSub(s, (frame) => frame.collection === COMMENTS && frame.keys === undefined, from)
            s.socket().receive({ t: 'snapshot', sub: plainAgain.id, seq: 4, rows: [comment(testId('c1'), testId('n1'), testId('a2'))] })
            const asked = await nextKeys(s, authorsSub.id, from)
            s.socket().receive({ t: 'keyed', sub: authorsSub.id, n: asked.n, seq: 4, values: asked.add, rows: [author(testId('a2'))], full: true })
            // c1 is under n1, which nothing counts: its author a2 is not needed, and the authors' key set ends.
            await s.socket().sentFrame((frame) => frame.t === 'unsub' && frame.id === authorsSub.id)
            expect(s.comments.has(testId('c1'))).toBe(true)
            await plain.query.cleanup()
        })

        it('a live delete is nothing when any frame of its commit or later filed the row: an older frame that comes late does not lower that number', async () => {
            const s = setup()
            const made = await liveEvery(s, s.notes.fetchRelations('comments_via_note', 'comments_via_note.author'), (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                seq: 3,
                rows: [note(testId('n1'), null)],
                expanded: [
                    { path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] },
                    { path: 'comments_via_note.author', collection: AUTHORS, rows: [] },
                ],
            }))
            const commentsSub = await nextSub(s, (frame) => frame.collection === COMMENTS)
            s.socket().receive({ t: 'delta', sub: commentsSub.id, since: 3, seq: 3, rows: [], deletes: [], expanded: [{ path: 'author', collection: AUTHORS, rows: [] }] })
            // n2 comes in at 6 with c1 (version 2) as a prefetch: c1 is filed under the pending n2 by commit 6.
            const from = s.socket().sent.length
            s.socket().receive({
                t: 'change',
                sub: made.sub.id,
                seq: 6,
                event: 'insert',
                row: note(testId('n2'), null),
                expanded: [
                    { path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n2'), null, 2)], capped: [] },
                    { path: 'comments_via_note.author', collection: AUTHORS, rows: [] },
                ],
            })
            s.socket().receive({ t: 'commit', seq: 6 })
            const add = await nextKeys(s, commentsSub.id, from)
            expect(add).toEqual({ t: 'keys', sub: commentsSub.id, n: 2, add: [testId('n2')], since: 6 })
            // An older frame (commit 4) files c1 again; a delete of commit 5 comes after it.
            s.socket().receive({ t: 'change', sub: commentsSub.id, seq: 4, event: 'update', row: comment(testId('c1'), testId('n2'), null, 1), expanded: [{ path: 'author', collection: AUTHORS, rows: [] }] })
            s.socket().receive({ t: 'change', sub: commentsSub.id, seq: 5, event: 'delete', id: testId('c1') })
            s.socket().receive({ t: 'keyed', sub: commentsSub.id, n: 2, seq: 7, values: [testId('n2')], rows: [], deletes: [], full: false, expanded: [{ path: 'author', collection: AUTHORS, rows: [] }] })
            // Commit 6 showed c1 under n2 after the delete of commit 5: c1 stays.
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n2'), null, 2)))
        })

        it('the real server order: a resumed answer of the old set that holds a row of a value that the client released and added again (a prefetch) keeps that row', async () => {
            const s = setup()
            const made = await liveEvery(s, s.notes.fetchRelations('comments_via_note'), (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                seq: 3,
                rows: [note(testId('n1'), null), note(testId('n5'), null)],
                expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] }],
            }))
            const commentsSub = await nextSub(s, (frame) => frame.collection === COMMENTS)
            s.socket().receive({ t: 'delta', sub: commentsSub.id, since: 3, seq: 3, rows: [], deletes: [] })
            s.socket().receive({ t: 'commit', seq: 3 })
            vi.useFakeTimers()
            s.socket().fireClose()
            vi.advanceTimersByTime(250)
            vi.useRealTimers()
            s.socket(1).fireOpen()
            s.socket(1).receive(ready(9, 'a'.repeat(32), true))
            // The client sends the notes' sub and the comments' sub, both from 3. The server answers the notes first
            // (read at 11: n5 was deleted), handles commit 12 that it queued meanwhile (n5 again, with c3), and then
            // reads the comments' sub at 12: the old set still has n5, so c3 is in its answer.
            const notesAgain = await nextSub(s, (frame) => frame.collection === NOTES)
            const commentsAgain = await nextSub(s, (frame) => frame.collection === COMMENTS)
            expect([notesAgain.since, commentsAgain.since, commentsAgain.keys?.values]).toEqual([3, 3, [testId('n1'), testId('n5')]])
            s.socket(1).receive({ t: 'delta', sub: notesAgain.id, since: 3, seq: 11, rows: [], deletes: [testId('n5')] })
            s.socket(1).receive({ t: 'commit', seq: 11 })
            const c3 = comment(testId('c3'), testId('n5'), null, 4)
            s.socket(1).receive({ t: 'change', sub: notesAgain.id, seq: 12, event: 'insert', row: note(testId('n5'), null, { _version: 3 }), expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [c3], capped: [] }] })
            s.socket(1).receive({ t: 'commit', seq: 12 })
            s.socket(1).receive({ t: 'delta', sub: commentsAgain.id, since: 3, seq: 12, rows: [c3], deletes: [] })
            const add = await nextKeys(s, commentsAgain.id)
            expect(add.add).toEqual([testId('n5')])
            // The answer of n5 is a delta from 12: c3 did not change after 12, so it is not in it.
            s.socket(1).receive({ t: 'keyed', sub: commentsAgain.id, n: add.n, seq: 12, values: [testId('n5')], rows: [], deletes: [], full: false })
            expect(stored(s.comments)).toEqual(byId(c3))
            await made.query.cleanup()
        })
    })

    describe('final and transient codes of a key set (final review I1, I2)', () => {
        // A load of a1 in the authors' key set; `outcome` follows its promise.
        async function loadA1(s: Setup) {
            s.authors.startSyncImmediate()
            const load = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a1')])
            if (load.ready === true) throw new Error('the load is not ready at once')
            const state = { outcome: 'pending' }
            void load.ready.then(
                () => {
                    state.outcome = 'resolved'
                },
                (error: FerrobaseError) => {
                    state.outcome = error.code
                }
            )
            const sub = await nextSub(s, (frame) => frame.collection === AUTHORS)
            return { load, sub, state }
        }

        it.each(['too_many_subscriptions', 'unknown_collection', 'invalid_expand', 'invalid_message', 'not_ready'])(
            'a code that is not transient (%s) ends the key set and rejects its load',
            async (code) => {
                const s = setup()
                const { load, sub } = await loadA1(s)
                s.socket().receive({ t: 'error', id: sub.id, code, message: 'refused' })
                await expect(load.ready).rejects.toMatchObject({ code })
                load.release()
            }
        )

        it.each(['rate_limited', 'storage'])('a transient code (%s) keeps the load waiting: the sub goes again after RATE_RETRY_MS, and its answer resolves the load', async (code) => {
            const s = setup()
            const { load, sub, state } = await loadA1(s)
            vi.useFakeTimers()
            try {
                s.socket().receive({ t: 'error', id: sub.id, code, message: 'later' })
                await tick()
                expect(state.outcome).toBe('pending')
                const from = s.socket().sent.length
                vi.advanceTimersByTime(RATE_RETRY_MS)
                const again = await nextSub(s, (frame) => frame.collection === AUTHORS, from)
                s.socket().receive({ t: 'snapshot', sub: again.id, seq: 2, rows: [author(testId('a1'))] })
                await load.ready
                expect(state.outcome).toBe('resolved')
            } finally {
                vi.useRealTimers()
            }
            load.release()
        })

        it.each([
            ['unsupported_protocol', 4001],
            ['session_ended', 4003],
        ] as const)('a connection that stops for good (%s) rejects the load of a join', async (code, closeCode) => {
            const s = setup()
            const filing = registryOf(s.connection).filing
            // The loads that TanStack DB gives the filing for the join, with their outcome.
            const outcomes: Promise<string>[] = []
            const load = filing.load.bind(filing)
            filing.load = (spec, values, signal) => {
                const made = load(spec, values, signal)
                if (made.ready !== true) {
                    outcomes.push(made.ready.then(
                        () => 'resolved',
                        (error: FerrobaseError) => error.code
                    ))
                }
                return made
            }
            const query = createLiveQueryCollection((q) =>
                q.from({ note: s.notes }).join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
            )
            // The preload waits for the join's load too: it settles with it.
            const loaded = query.preload().then(
                () => 'resolved',
                (error: FerrobaseError) => error.code
            )
            const sub = await nextSub(s, (frame) => frame.collection === NOTES)
            s.socket().receive({ t: 'snapshot', sub: sub.id, seq: 3, rows: [note(testId('n1'), testId('a1'))] })
            await nextSub(s, (frame) => frame.collection === AUTHORS)
            expect(outcomes.length).toBe(1)
            s.socket().receive({ t: 'error', code, message: 'no' })
            s.socket().fireClose(closeCode)
            expect(await outcomes[0]).toBe(code)
            expect(await loaded).toBe(code)
            await query.cleanup()
        })

        it('a refused value is no longer refused when a later answer makes it live: a new load of it resolves', async () => {
            vi.useFakeTimers()
            try {
                const s = setup()
                s.authors.startSyncImmediate()
                const filing = registryOf(s.connection).filing
                const spec = { address: AUTHORS, field: 'id', paths: [] }
                const first = filing.load(spec, [testId('a1')])
                if (first.ready === true) throw new Error('the first load is not ready at once')
                const firstOutcome = first.ready.then(
                    () => 'resolved',
                    (error: FerrobaseError) => error.code
                )
                await tick()
                const sub = keySubs(s, AUTHORS)[0] as SubFrame
                s.socket().receive({ t: 'snapshot', sub: sub.id, seq: 2, rows: [author(testId('a1'))] })
                await tick()
                const second = filing.load(spec, [testId('a2')])
                if (second.ready === true) throw new Error('the second load is not ready at once')
                const secondOutcome = second.ready.then(
                    () => 'resolved',
                    (error: FerrobaseError) => error.code
                )
                await tick()
                const added = keysFrames(s, sub.id)[0] as { n: number }
                s.socket().receive({ t: 'error', id: sub.id, n: added.n, code: 'too_many_rows', message: 'too many', limit: 'answer' })
                expect(await firstOutcome).toBe('resolved')
                expect(await secondOutcome).toBe('too_many_rows')
                // The value stays counted (its load is not released); the next ready sends it again, and it is answered.
                s.socket().fireClose()
                vi.advanceTimersByTime(250)
                s.socket(1).fireOpen()
                s.socket(1).receive(ready(0, 'a'.repeat(32), false))
                await tick()
                const again = keySubs(s, AUTHORS).at(-1) as SubFrame
                expect(again.keys?.values).toContain(testId('a2'))
                s.socket(1).receive({ t: 'snapshot', sub: again.id, seq: 3, rows: [author(testId('a1')), author(testId('a2'))] })
                await tick()
                const third = filing.load(spec, [testId('a2')])
                if (third.ready !== true) {
                    await third.ready
                }
                expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
                third.release()
                second.release()
                first.release()
            } finally {
                vi.useRealTimers()
            }
        })
    })

    describe('a store write inside the commit of a ghost sweep (final review M2)', () => {
        // A join of the notes and their authors, with n1 (a1) and n2 (a2) loaded; then a new sync run of the notes
        // whose snapshot has n2 only: the sweep deletes the ghost n1.
        async function ghostOfN1(s: Setup) {
            const query = createLiveQueryCollection((q) =>
                q.from({ note: s.notes }).join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
            )
            const loaded = query.preload()
            const sub = await nextSub(s, (frame) => frame.collection === NOTES)
            s.socket().receive({ t: 'snapshot', sub: sub.id, seq: 3, rows: [note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))] })
            const authorsSub = await nextSub(s, (frame) => frame.collection === AUTHORS)
            s.socket().receive({ t: 'snapshot', sub: authorsSub.id, seq: 3, rows: [author(testId('a1')), author(testId('a2'))] })
            await loaded
            const from = s.socket().sent.length
            const reloaded = s.notes.reload()
            const again = await nextSub(s, (frame) => frame.collection === NOTES, from)
            return { query, reloaded, again, authorsSub }
        }

        it('FACT: TanStack DB does not release the lazy load of a join inside the commit of the ghost delete of its parent row (it keeps the load of an old key)', async () => {
            const s = setup()
            const filing = registryOf(s.connection).filing
            const releases: string[] = []
            const load = filing.load.bind(filing)
            filing.load = (spec, values, signal) => {
                const made = load(spec, values, signal)
                return {
                    ready: made.ready,
                    release: () => {
                        releases.push(...values.map(nameOf))
                        made.release()
                    },
                }
            }
            const { query, reloaded, again } = await ghostOfN1(s)
            s.socket().receive({ t: 'snapshot', sub: again.id, seq: 4, rows: [note(testId('n2'), testId('a2'))] })
            await reloaded
            await until([s.notes], () => !s.notes.has(testId('n1')))
            // No release ran inside the sweep's commit (nor after it): no store write nests in that commit.
            expect(releases).toEqual([])
            await query.cleanup()
        })

        it('a sweep whose store write throws starts a recovery; the ghost stays kept, and the end of the recovery deletes it', async () => {
            const s = setup()
            const { query, reloaded, again, authorsSub } = await ghostOfN1(s)
            type Transaction = { operations: { type: string; key: unknown }[] }
            const state = (s.notes as unknown as { _state: { acceptSyncTransaction(transaction: Transaction): void } })._state
            const accept = state.acceptSyncTransaction.bind(state)
            let refused = false
            const spy = vi.spyOn(state, 'acceptSyncTransaction').mockImplementation((transaction) => {
                // The sweep's delete of n1 (no other write deletes it): the store refuses it once.
                const deletesN1 = transaction.operations.some((operation) => operation.type === 'delete' && operation.key === testId('n1'))
                if (!refused && deletesN1) {
                    refused = true
                    throw new Error('the store refuses the delete of the sweep')
                }
                accept(transaction)
            })
            try {
                const from = s.socket().sent.length
                s.socket().receive({ t: 'snapshot', sub: again.id, seq: 4, rows: [note(testId('n2'), testId('a2'))] })
                // The sweep runs when the load of the snapshot settles; its refused write is reported once.
                await s.reports(1)
                expect(refused).toBe(true)
                expect(s.reported.map((error) => error.code)).toEqual(['handler_failed'])
                // The recovery asks the notes and the authors again.
                const recovered = await nextSub(s, (frame) => frame.collection === NOTES, from)
                s.socket().receive({ t: 'snapshot', sub: recovered.id, seq: 5, rows: [note(testId('n2'), testId('a2'))] })
                const asked = (await nextKeys(s, authorsSub.id, from)) as { n: number; add: string[] }
                s.socket().receive({ t: 'keyed', sub: authorsSub.id, n: asked.n, seq: 5, values: asked.add, rows: [author(testId('a1')), author(testId('a2'))], full: true })
                await reloaded
                await registryOf(s.connection).filing.idle()
                await until([s.notes], () => !s.notes.has(testId('n1')))
                expect(s.notes.has(testId('n2'))).toBe(true)
            } finally {
                spy.mockRestore()
            }
            await query.cleanup()
        })
    })

    describe('transient failures of a key set', () => {
        it('a key set that the server ends (too_many_subscriptions) rejects its load, and subscribes again at the next ready with its counted values', async () => {
            const s = setup()
            s.authors.startSyncImmediate()
            const load = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a1')])
            if (load.ready === true) throw new Error('the load is not ready at once')
            let outcome = 'pending'
            void load.ready.then(
                () => {
                    outcome = 'resolved'
                },
                (error: FerrobaseError) => {
                    outcome = error.code
                }
            )
            await tick()
            const first = keySubs(s, AUTHORS)[0]
            s.socket().receive({ t: 'error', id: first?.id, code: 'too_many_subscriptions', message: 'too many' })
            await expect(load.ready).rejects.toMatchObject({ code: 'too_many_subscriptions' })
            expect(outcome).toBe('too_many_subscriptions')
            vi.useFakeTimers()
            s.socket().fireClose()
            vi.advanceTimersByTime(250)
            vi.useRealTimers()
            s.socket(1).fireOpen()
            s.socket(1).receive(ready(0, 'a'.repeat(32), true))
            await tick()
            const again = keySubs(s, AUTHORS)
            expect(again).toEqual([{ t: 'sub', id: expect.any(String), collection: AUTHORS, keys: { field: 'id', values: [testId('a1')] } }])
            s.socket(1).receive({ t: 'snapshot', sub: again[0]?.id, seq: 2, rows: [author(testId('a1'))] })
            // The set has no failure now: a new load of the value resolves.
            const next = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a1')])
            if (next.ready !== true) {
                await next.ready
            }
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
            next.release()
            load.release()
        })

        it('a key set that the server ends subscribes again at a new sync run of its collection', async () => {
            const s = setup()
            s.authors.startSyncImmediate()
            const load = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a1')])
            if (load.ready === true) throw new Error('the load is not ready at once')
            await tick()
            const first = keySubs(s, AUTHORS)[0]
            s.socket().receive({ t: 'error', id: first?.id, code: 'too_many_subscriptions', message: 'too many' })
            await expect(load.ready).rejects.toMatchObject({ code: 'too_many_subscriptions' })
            const reloaded = s.authors.reload()
            await tick()
            const again = keySubs(s, AUTHORS)
            expect(again.length).toBe(2)
            expect(again[1]?.keys).toEqual({ field: 'id', values: [testId('a1')] })
            s.socket().receive({ t: 'snapshot', sub: again[1]?.id, seq: 2, rows: [author(testId('a1'))] })
            await reloaded
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
            load.release()
        })

        it('a load rejects for a final cause: forbidden', async () => {
            const s = setup()
            s.authors.startSyncImmediate()
            const load = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, [testId('a1')])
            await tick()
            const first = keySubs(s, AUTHORS)[0]
            s.socket().receive({ t: 'error', id: first?.id, code: 'forbidden', message: 'no' })
            await expect(load.ready).rejects.toMatchObject({ code: 'forbidden' })
            load.release()
        })

        it('a load of null values only makes no key set and sends nothing', async () => {
            const s = setup()
            const watch = s.authors.subscribeChanges(() => {}, { includeInitialState: false })
            watch.requestSnapshot({ where: new IR.Func('in', [new IR.PropRef(['id']), new IR.Value([null])]) })
            await tick()
            expect(s.authors.isLoadingSubset).toBe(false)
            expect(s.subs()).toEqual([])
            // No key set was made (the filing's key sets are private: the test reads them through a cast).
            expect((registryOf(s.connection).filing as unknown as { sets: Map<string, unknown> }).sets.size).toBe(0)
            watch.unsubscribe()
        })
    })

    describe('reconnects of the key sets', () => {
        it('a resumed ready: the key set sends a sub with its live values and since; a keyed delta touches only its values; a row deleted while away leaves', async () => {
            const s = setup()
            const { sub, authorsSub } = await authorsLive(s)
            vi.useFakeTimers()
            s.socket().fireClose()
            vi.advanceTimersByTime(250)
            vi.useRealTimers()
            s.socket(1).fireOpen()
            s.socket(1).receive(ready(6, 'a'.repeat(32), true))
            await tick()
            const keyed = keySubs(s, AUTHORS)
            expect(keyed).toEqual([{ t: 'sub', id: expect.any(String), collection: AUTHORS, keys: { field: 'id', values: [testId('a1'), testId('a2')] }, since: 3 }])
            const notesAgain = s.subs().find((frame) => frame.collection === NOTES) as SubFrame
            expect(notesAgain.since).toBe(3)
            // a2 was deleted on the server while the socket was down.
            s.socket(1).receive({ t: 'delta', sub: notesAgain.id, since: 3, seq: 6, rows: [], deletes: [] })
            s.socket(1).receive({ t: 'delta', sub: keyed[0]?.id, since: 3, seq: 6, rows: [], deletes: [testId('a2')] })
            s.socket(1).receive({ t: 'commit', seq: 6 })
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
            // A new value a3: its keyed delta names a1, a row of another value; a1 stays.
            s.socket(1).receive({ t: 'change', sub: notesAgain.id, seq: 7, event: 'insert', row: note(testId('n3'), testId('a3')) })
            s.socket(1).receive({ t: 'commit', seq: 7 })
            await tick()
            const add = keysFrames(s, keyed[0]?.id).at(-1)
            expect(add).toEqual({ t: 'keys', sub: keyed[0]?.id, n: expect.any(Number), add: [testId('a3')] })
            s.socket(1).receive({ t: 'keyed', sub: keyed[0]?.id, n: add?.n, seq: 8, values: [testId('a3')], rows: [author(testId('a3'))], deletes: [testId('a1')], full: false })
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a3'))))
            expect([sub.id, authorsSub?.id].every((id) => typeof id === 'string')).toBe(true)
        })

        it('a ready that is not resumed: the prefetch numbers of the old session are dropped; rows deleted while away leave; the stores end as a fresh client\'s', async () => {
            const s = setup()
            const { sub, authorsSub } = await authorsLive(s)
            // n3 with a3 as a prefetch: a3 goes in a keys frame with since 4, and its answer never comes.
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: note(testId('n3'), testId('a3')), expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a3'))] }] })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tick()
            expect(keysFrames(s, authorsSub?.id).at(-1)).toEqual({ t: 'keys', sub: authorsSub?.id, n: 2, add: [testId('a3')], since: 4 })
            vi.useFakeTimers()
            s.socket().fireClose()
            vi.advanceTimersByTime(250)
            vi.useRealTimers()
            s.socket(1).fireOpen()
            s.socket(1).receive(ready(2, 'c'.repeat(32), false))
            await tick()
            const notesAgain = s.subs().find((frame) => frame.collection === NOTES) as SubFrame
            expect(notesAgain.since).toBeUndefined()
            const keyed = keySubs(s, AUTHORS)
            expect(keyed).toEqual([{ t: 'sub', id: expect.any(String), collection: AUTHORS, keys: { field: 'id', values: [testId('a1'), testId('a2'), testId('a3')] } }])
            // n2 and a2 were deleted on the server while away.
            s.socket(1).receive({
                t: 'snapshot',
                sub: notesAgain.id,
                seq: 2,
                rows: [note(testId('n1'), testId('a1')), note(testId('n3'), testId('a3'))],
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a3'))] }],
            })
            s.socket(1).receive({ t: 'snapshot', sub: keyed[0]?.id, seq: 2, rows: [author(testId('a1')), author(testId('a3'))] })
            await tick()
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1')), note(testId('n3'), testId('a3'))))
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a3'))))
        })
    })

    describe('the ghost sweep and the written rows', () => {
        /** n1 (a1), n2 (a2) and n3 (a3) through `author`, with the authors' key subscription answered with since 3. */
        async function threeAuthors(s: Setup) {
            const { sub } = await liveEvery(s, s.notes.fetchRelations('author'), (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                seq: 3,
                rows: [note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2')), note(testId('n3'), testId('a3'))],
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a2')), author(testId('a3'))] }],
            }))
            const authorsSub = await nextSub(s, (frame) => frame.collection === AUTHORS)
            s.socket().receive({ t: 'delta', sub: authorsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            s.socket().receive({ t: 'commit', seq: 3 })
            return { sub, authorsSub }
        }

        // A new sync run of the authors (reload) while n2 and n3 leave the notes: a2 and a3 are kept rows that no
        // holder takes.
        async function reloadAndDrop(s: Setup, sub: SubFrame) {
            void s.authors.reload()
            await tick()
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'delete', id: testId('n2') })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'delete', id: testId('n3') })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tick()
        }

        it('a kept row that no holder takes leaves although the answer of another value never comes', async () => {
            const s = setup()
            const { sub } = await threeAuthors(s)
            await reloadAndDrop(s, sub)
            // The answer for a1 never comes: a2 and a3 leave all the same; a1 waits for its answer.
            await until([s.authors], () => !s.authors.has(testId('a2')) && !s.authors.has(testId('a3')))
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
        })

        it('a sweep that a pass asks for inside the store write of a sweep runs after that write (fix pass 2, F7)', async () => {
            const s = setup()
            const { sub, authorsSub } = await threeAuthors(s)
            let answeredInside = false
            // Inside the commit of the sweep that deletes a2 and a3, the answer for a1 comes: a1 has no row now. Its pass
            // asks for a sweep, which must not be lost.
            const watch = s.authors.subscribeChanges(
                (changes) => {
                    if (answeredInside || !changes.some((change) => change.type === 'delete' && change.key === testId('a2'))) {
                        return
                    }
                    answeredInside = true
                    const asked = keysFrames(s, authorsSub?.id).find((frame) => Array.isArray(frame.remove) && frame.remove.includes(testId('a1')))
                    s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: asked?.n, seq: 5, values: [testId('a1'), testId('a2'), testId('a3')], rows: [], full: true })
                },
                { includeInitialState: false }
            )
            await reloadAndDrop(s, sub)
            await tick()
            watch.unsubscribe()
            expect(answeredInside).toBe(true)
            expect(stored(s.authors)).toEqual({})
        })

        it('a kept row with an optimistic change that has not persisted is not deleted by the sweep; when the change settles, the sweep deletes it (final review M10)', async () => {
            const s = setup()
            const { sub, authorsSub } = await threeAuthors(s)
            // An optimistic change of a3 in a transaction that is not committed yet: it does not persist, so TanStack DB
            // does not hold the sync writes back.
            const tx = createTransaction({ autoCommit: false, mutationFn: async () => {} })
            tx.mutate(() => {
                s.authors.update(testId('a3'), (draft) => {
                    draft.name = 'Cy'
                })
            })
            await reloadAndDrop(s, sub)
            const asked = keysFrames(s, authorsSub?.id).find((frame) => Array.isArray(frame.remove) && frame.remove.includes(testId('a1')))
            expect(asked?.add).toEqual([testId('a1'), testId('a2'), testId('a3')])
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: asked?.n, seq: 5, values: [testId('a1'), testId('a2'), testId('a3')], rows: [author(testId('a1'))], full: true })
            await until([s.authors], () => !s.authors.has(testId('a2')))
            expect(s.authors.get(testId('a3'))?.name).toBe('Cy')
            // When the optimistic change settles (here a rollback), the sweep looks at the row again: no holder takes it,
            // so it leaves, and does not stay as a ghost.
            // (No `until` here: its subscription with the initial state loads every author, and that load holds a3.)
            tx.rollback()
            await tx.when('settled').catch(() => undefined)
            await tick()
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
        })

        it('a kept row whose optimistic change persists leaves when the change settles and no holder takes it (final review M10)', async () => {
            const s = setup()
            const { sub, authorsSub } = await threeAuthors(s)
            let persist: () => void = () => {}
            const tx = createTransaction({ mutationFn: () => new Promise<void>((resolve) => (persist = resolve)) })
            tx.mutate(() => {
                s.authors.update(testId('a3'), (draft) => {
                    draft.name = 'Cy'
                })
            })
            await reloadAndDrop(s, sub)
            const asked = keysFrames(s, authorsSub?.id).find((frame) => Array.isArray(frame.remove) && frame.remove.includes(testId('a1')))
            s.socket().receive({ t: 'keyed', sub: authorsSub?.id, n: asked?.n, seq: 5, values: [testId('a1'), testId('a2'), testId('a3')], rows: [author(testId('a1'))], full: true })
            // TanStack DB holds the sync writes back while the transaction persists; the sweep found a3 with its
            // optimistic change, and keeps it.
            await tick()
            expect(s.authors.get(testId('a3'))?.name).toBe('Cy')
            persist()
            await tx.when('settled')
            await tick()
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
        })

        it('the map of written rows does not grow: after many inserts and deletes of related rows it is empty when no mutation persists', async () => {
            const s = setup()
            const { sub } = await authorsLive(s)
            for (let index = 0; index < 30; index += 1) {
                const seq = 10 + index * 2
                s.socket().receive({ t: 'change', sub: sub.id, seq, event: 'insert', row: note(testId(`m${index}`), testId(`b${index}`)), expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId(`b${index}`))] }] })
                s.socket().receive({ t: 'commit', seq })
                s.socket().receive({ t: 'change', sub: sub.id, seq: seq + 1, event: 'delete', id: testId(`m${index}`) })
                s.socket().receive({ t: 'commit', seq: seq + 1 })
            }
            await tick()
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
            expect(writtenSizeOf(s.authors)).toBe(0)
            expect(writtenSizeOf(s.notes)).toBe(0)
        })
    })

    describe('loads of a key field', () => {
        function inArray(field: string, values: readonly string[]) {
            return new IR.Func('in', [new IR.PropRef([field]), new IR.Value(values)])
        }

        it('a bare inArray on a key field goes to the key set with no limit of values; it resolves when every value is live', async () => {
            const s = setup()
            const values = Array.from({ length: 150 }, (_, index) => testId(`a${index}`))
            const watch = s.authors.subscribeChanges(() => {}, { includeInitialState: false })
            watch.requestSnapshot({ where: inArray('id', values) })
            await tick()
            const sub = keySubs(s, AUTHORS)[0]
            expect(sub?.keys).toEqual({ field: 'id', values })
            expect(s.authors.isLoadingSubset).toBe(true)
            s.socket().receive({ t: 'snapshot', sub: sub?.id, seq: 2, rows: [author(testId('a0'))] })
            await waitFor(() => !s.authors.isLoadingSubset, 'the load to resolve')
            expect(Object.keys(stored(s.authors))).toEqual([testId('a0')])
            watch.unsubscribe()
        })

        it('and(w, inArray) goes to the key set only above 100 values; at or below 100 it is a plain sub', async () => {
            const s = setup()
            const watch = s.comments.subscribeChanges(() => {}, { includeInitialState: false })
            const few = [testId('n1'), testId('n2')]
            const many = Array.from({ length: 101 }, (_, index) => testId(`n${index}`))
            const title = new IR.Func('eq', [new IR.PropRef(['body']), new IR.Value('x')])
            watch.requestSnapshot({ where: new IR.Func('and', [title, inArray('note', few)]) })
            watch.requestSnapshot({ where: new IR.Func('and', [title, inArray('note', many)]) })
            await tick()
            await waitFor(() => s.subs().length === 2, 'two subs')
            const [plain, keyed] = s.subs()
            expect(plain?.keys).toBeUndefined()
            expect(plain?.collection).toBe(COMMENTS)
            expect(keyed?.keys).toEqual({ field: 'note', values: many })
            watch.unsubscribe()
        })

        it('and(w, inArray) checks w as a plain load does: a comparison of two kinds or an unknown field fails at 2 and at 101 values, and sends nothing', async () => {
            const s = setup()
            const watch = s.comments.subscribeChanges(() => {}, { includeInitialState: false })
            const few = [testId('n1'), testId('n2')]
            const many = Array.from({ length: 101 }, (_, index) => testId(`n${index}`))
            const twoKinds = new IR.Func('gt', [new IR.PropRef(['body']), new IR.Value(0)])
            const unknown = new IR.Func('eq', [new IR.PropRef(['missing']), new IR.Value('x')])
            const outcomes: string[] = []
            for (const [w, list] of [
                [twoKinds, few],
                [twoKinds, many],
                [unknown, few],
                [unknown, many],
            ] as const) {
                const result = s.comments._sync.loadSubset({ where: new IR.Func('and', [w, inArray('note', list)]) })
                const error = await Promise.resolve(result).then(
                    () => null,
                    (failure: unknown) => failure
                )
                outcomes.push(error instanceof FerrobaseError ? `${error.code}: ${error.message.slice(0, 60)}` : String(error))
            }
            await tick()
            expect(outcomes.map((outcome) => outcome.split(':')[0])).toEqual(['kind_mismatch', 'kind_mismatch', 'unsupported_expression', 'unsupported_expression'])
            // The same error at both sizes of the list.
            expect(outcomes[0]).toBe(outcomes[1])
            expect(outcomes[2]).toBe(outcomes[3])
            expect(s.subs()).toEqual([])
            watch.unsubscribe()
        })

        it('an inArray on a field that is not a key field (no index) is a plain sub', async () => {
            const s = setup()
            const watch = s.notes.subscribeChanges(() => {}, { includeInitialState: false })
            watch.requestSnapshot({ where: inArray('author', [testId('a1')]) })
            await waitFor(() => s.subs().length === 1, 'the sub')
            expect(s.subs()[0]?.keys).toBeUndefined()
            watch.unsubscribe()
        })

        it('a load rejects when the server refuses its values; a value that is not a ULID is refused on the client', async () => {
            const s = setup()
            s.authors.startSyncImmediate()
            const load = registryOf(s.connection).filing.load({ address: AUTHORS, field: 'id', paths: [] }, ['not-a-ulid'])
            await expect(load.ready).rejects.toMatchObject({ code: 'invalid_keys' })
            load.release()
        })
    })

    describe('optimistic rows and new sync runs', () => {
        it('an optimistic change of a related row whose value is live never flickers back to the old row', async () => {
            const s = setup()
            const { sub } = await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
            await tick()
            const authorsSub = keySubs(s, AUTHORS)[0]
            s.socket().receive({ t: 'delta', sub: authorsSub?.id, since: 3, seq: 3, rows: [], deletes: [] })
            const names: string[] = []
            s.authors.subscribeChanges((changes) => {
                for (const change of changes) {
                    if (change.key === testId('a1')) {
                        names.push(String(change.value.name))
                    }
                }
            })
            const tx = s.authors.update(testId('a1'), (draft) => {
                draft.name = 'Ann'
            })
            await waitFor(() => s.socket().frames().some((frame) => frame.t === 'write'), 'the write')
            const written = s.socket().frames().find((frame) => frame.t === 'write') as { id: string }
            s.socket().receive({ t: 'change', sub: authorsSub?.id, seq: 4, event: 'update', row: author(testId('a1'), 'Ann', 2) })
            s.socket().receive({ t: 'writeResult', id: written.id, ok: true, seq: 4 })
            s.socket().receive({ t: 'commit', seq: 4 })
            await tx.when('settled')
            expect(names.length).toBeGreaterThan(0)
            expect(names.filter((name) => name !== 'Ann')).toEqual([])
            expect(s.authors.get(testId('a1'))?.name).toBe('Ann')
            expect(sub.collection).toBe(NOTES)
        })

        it('reload() of a target collection with filed rows: no error, no ghost row, the newest version', async () => {
            const s = setup()
            await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({
                ...fullSnapshot(frame),
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1')), author(testId('a2')), author(testId('a9'))] }],
            }))
            await tick()
            const first = keySubs(s, AUTHORS)[0]
            s.socket().receive({ t: 'delta', sub: first?.id, since: 3, seq: 3, rows: [], deletes: [] })
            const reloaded = s.authors.reload()
            await tick()
            // The key set asks again for its values, with no since: the server answers them in full.
            expect(keysFrames(s, first?.id)).toEqual([{ t: 'keys', sub: first?.id, n: 2, add: [testId('a1'), testId('a2')], remove: [testId('a1'), testId('a2')] }])
            s.socket().receive({ t: 'keyed', sub: first?.id, n: 2, seq: 6, values: [testId('a1'), testId('a2')], rows: [author(testId('a1'), 'Ann', 2)], full: true })
            await reloaded
            await waitFor(() => !s.authors.has(testId('a2')), 'a2 to leave: the server has no row for it now')
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'), 'Ann', 2)))
            expect(s.authors.status).toBe('ready')
            expect(s.reported).toEqual([])
        })
    })
})

describe('expand against the real server', () => {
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

    /** A connection of the user named `user` (its id is `testId(user)`) that records the collection, the expand and the key field of each subscription that it makes. */
    function open(user: string, gate?: { factory: (url: string) => WebSocket }) {
        const real = connectAs(server, testId(user), { webSocketFactory: gate?.factory })
        connections.push(real)
        const sent: { collection: string; expand: string[] | undefined; keys?: string }[] = []
        const connection: Connection = {
            ...real,
            subscribe(collection, query, handlers) {
                sent.push({ collection, expand: query.expand })
                return real.subscribe(collection, query, handlers)
            },
            subscribeKeys(collection, query, handlers) {
                sent.push({ collection, expand: query.expand === undefined ? undefined : [...query.expand], keys: query.field })
                return real.subscribeKeys(collection, query, handlers)
            },
            write: (ops, options) => real.write(ops, options),
            status: () => real.status(),
            close: () => real.close(),
        }
        const authors = createFerrobaseCollection({ connection, package: 'expand', collection: schema.authors })
        const comments = createFerrobaseCollection({ connection, package: 'expand', collection: schema.comments })
        const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
        return { connection, sent, authors, comments, notes }
    }

    function ids(collection: { keys(): Iterable<string | number> }): string[] {
        return [...collection.keys()].map(String).sort()
    }

    async function seed(writer: ReturnType<typeof open>) {
        await writer.connection.write([
            { op: 'insert', collection: AUTHORS, row: { id: testId('ann'), name: 'Ann' } },
            { op: 'insert', collection: AUTHORS, row: { id: testId('bo'), name: 'Bo' } },
            { op: 'insert', collection: AUTHORS, row: { id: testId('cy'), name: 'Cy' } },
            { op: 'insert', collection: NOTES, row: { id: testId('n1'), title: 'one', author: testId('ann') } },
            { op: 'insert', collection: NOTES, row: { id: testId('n2'), title: 'two', author: testId('bo') } },
            { op: 'insert', collection: COMMENTS, row: { id: testId('c1'), note: testId('n1'), author: testId('bo'), body: 'hi' } },
        ])
    }

    it('files the related rows of a forward and a back expand, and keeps them live: a target change, a link change, a child added and removed', async () => {
        const writer = open('bob')
        await seed(writer)
        const alice = open('alice')
        const query = mounted(createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author', 'comments_via_note', 'comments_via_note.author') })))
        await query.preload()
        expect(ids(query)).toEqual([testId('n1'), testId('n2')])
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo')])
        expect(ids(alice.comments)).toEqual([testId('c1')])
        // The notes' sub, and one key subscription for each key set: the authors (of the notes and of the comments) and the comments.
        expect(alice.sent).toEqual([
            { collection: NOTES, expand: ['author', 'comments_via_note', 'comments_via_note.author'] },
            { collection: AUTHORS, expand: undefined, keys: 'id' },
            { collection: COMMENTS, expand: ['author'], keys: 'note' },
        ])

        await writer.connection.write([{ op: 'update', collection: AUTHORS, id: testId('ann'), set: { name: 'Ann B.' } }])
        await waitFor(() => alice.authors.get(testId('ann'))?.name === 'Ann B.', 'the new name of ann')

        // n2's author moves from bo to cy: bo stays (c1 is by bo), cy enters.
        await writer.connection.write([{ op: 'update', collection: NOTES, id: testId('n2'), set: { author: testId('cy') } }])
        await waitFor(() => alice.authors.has(testId('cy')) && query.get(testId('n2'))?.author === testId('cy'), 'cy to enter')
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo'), testId('cy')])

        // c1 leaves: nothing needs bo any more.
        await writer.connection.write([{ op: 'delete', collection: COMMENTS, id: testId('c1') }])
        await waitFor(() => !alice.comments.has(testId('c1')) && !alice.authors.has(testId('bo')), 'c1 and bo to leave')

        await writer.connection.write([{ op: 'insert', collection: COMMENTS, row: { id: testId('c2'), note: testId('n2'), author: testId('bo'), body: 'new' } }])
        await waitFor(() => alice.comments.has(testId('c2')) && alice.authors.has(testId('bo')), 'c2 and bo to enter')
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo'), testId('cy')])
        await query.cleanup()
    })

    it('a second subscription that holds the same author keeps it after the first unloads; the last unload releases it', async () => {
        const writer = open('bob')
        await seed(writer)
        const alice = open('alice')
        const first = createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author') }))
        const second = createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author') }).where(({ note }) => eq(note.title, 'one')))
        await first.preload()
        await second.preload()
        expect(alice.sent).toEqual([
            { collection: NOTES, expand: ['author'] },
            { collection: AUTHORS, expand: undefined, keys: 'id' },
            { collection: NOTES, expand: ['author'] },
        ])
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo')])
        await first.cleanup()
        await waitFor(() => !alice.authors.has(testId('bo')), 'bo to leave with the first subscription')
        expect(ids(alice.authors)).toEqual([testId('ann')])
        expect(ids(alice.notes)).toEqual([testId('n1')])
        await second.cleanup()
        await waitFor(() => alice.authors.size === 0 && alice.notes.size === 0, 'every row to leave')
    })

    it('a join and an include read the expanded rows from the store: their loads go to the key sets of the expansion, with no other subscription', async () => {
        const writer = open('bob')
        await seed(writer)
        const alice = open('alice')
        const query = mounted(
            createLiveQueryCollection((q) =>
                q
                    .from({ note: alice.notes.fetchRelations('author', 'comments_via_note') })
                    .join({ author: alice.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                    .select(({ note, author }) => ({
                        id: note.id,
                        name: author?.name,
                        comments: toArray(q.from({ comment: alice.comments }).where(({ comment }) => eq(comment.note, note.id))),
                    }))
            )
        )
        await query.preload()
        const shown = () => Object.fromEntries([...query.toArray].map((row) => [nameOf(row.id), [row.name ?? null, row.comments.map((c) => nameOf(c.id)).sort()]]))
        await waitFor(() => shown().n1?.[0] === 'Ann' && shown().n2?.[0] === 'Bo', 'the joined names')
        expect(shown()).toEqual({ n1: ['Ann', ['c1']], n2: ['Bo', []] })
        // A new note with a new author and a comment: no new subscription.
        await writer.connection.write([
            { op: 'insert', collection: AUTHORS, row: { id: testId('dee'), name: 'Dee' } },
            { op: 'insert', collection: NOTES, row: { id: testId('n3'), title: 'three', author: testId('dee') } },
            { op: 'insert', collection: COMMENTS, row: { id: testId('c3'), note: testId('n3'), body: 'new' } },
        ])
        await waitFor(() => shown().n3?.[0] === 'Dee' && shown().n3?.[1]?.length === 1, 'n3 with its author and comment')
        expect(alice.sent).toEqual([
            { collection: NOTES, expand: ['author', 'comments_via_note'] },
            { collection: AUTHORS, expand: undefined, keys: 'id' },
            { collection: COMMENTS, expand: undefined, keys: 'note' },
        ])
        await query.cleanup()
    })

    it('a join that shares a key set with another query\'s expansion stays correct when that expansion loses the parent: the value stays live, with no new subscription', async () => {
        const writer = open('bob')
        await seed(writer)
        const alice = open('alice')
        const first = mounted(createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author') }).where(({ note }) => eq(note.title, 'one'))))
        await first.preload()
        const second = mounted(
            createLiveQueryCollection((q) =>
                q
                    .from({ note: alice.notes })
                    .where(({ note }) => eq(note.author, testId('ann')))
                    .join({ author: alice.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                    .select(({ note, author }) => ({ id: note.id, name: author?.name }))
            )
        )
        await second.preload()
        await waitFor(() => second.toArray[0]?.name === 'Ann', 'n1 with Ann')
        const subscriptions = [
            { collection: NOTES, expand: ['author'] },
            { collection: AUTHORS, expand: undefined, keys: 'id' },
            { collection: NOTES, expand: undefined },
        ]
        expect(alice.sent).toEqual(subscriptions)
        // n1 leaves the first query: the expansion lets ann go, but the second query's join still needs the value.
        await writer.connection.write([{ op: 'update', collection: NOTES, id: testId('n1'), set: { title: 'uno' } }])
        await waitFor(() => first.size === 0, 'n1 to leave the first query')
        expect(second.toArray.map((row) => row.name)).toEqual(['Ann'])
        // The key set follows the server.
        await writer.connection.write([{ op: 'update', collection: AUTHORS, id: testId('ann'), set: { name: 'Ann C.' } }])
        await waitFor(() => second.toArray[0]?.name === 'Ann C.', 'the new name through the key set')
        expect(alice.sent).toEqual(subscriptions)
        expect(second.toArray.map((row) => row.id)).toEqual([testId('n1')])
        await first.cleanup()
        await second.cleanup()
    })

    it('with the frame gate: a new note with a new author shows its author from the prefetch while the answer of its keys frame waits; that answer changes nothing', async () => {
        const writer = open('bob')
        await seed(writer)
        const gate = new FrameGate({ pass: (frame) => frame.t === 'pong' })
        const alice = open('alice', gate)
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: alice.notes.fetchRelations('author') })
                .join({ author: alice.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        const shown: string[] = []
        query.subscribeChanges((changes) => {
            for (const change of changes) {
                shown.push(`${change.type} ${nameOf(change.value.id)} ${change.value.name ?? 'no author'}`)
            }
        })
        const set = registryOf(alice.connection).filing.keySet({ address: AUTHORS, field: 'id', paths: [] })
        // Every frame goes through until the notes and the values of their authors are live.
        const live = () => query.size === 2 && set.ledger.isLive(testId('ann')) && set.ledger.isLive(testId('bo'))
        while (!live()) {
            await gate.next()
            gate.releaseAll()
            await new Promise((resolve) => setImmediate(resolve))
        }
        await writer.connection.write([
            { op: 'insert', collection: AUTHORS, row: { id: testId('dee'), name: 'Dee' } },
            { op: 'insert', collection: NOTES, row: { id: testId('n3'), title: 'three', author: testId('dee') } },
        ])
        // The change of n3 carries dee as a prefetch; the client adds dee with the change's number as since.
        await gate.next((frame) => frame.t === 'commit')
        gate.releaseUntil((frame) => frame.t === 'commit')
        const n3 = () => query.toArray.find((row) => row.id === testId('n3'))
        await waitFor(() => n3() !== undefined, 'n3 in the query')
        expect(n3()?.name).toBe('Dee')
        expect(set.ledger.count(testId('dee'))).toBeGreaterThan(0)
        expect(set.ledger.isLive(testId('dee'))).toBe(false)
        const authorChanges: string[] = []
        logChanges(authorChanges, 'authors', alice.authors)
        const answer = await gate.next((frame) => frame.t === 'keyed')
        expect(answer.frame).toMatchObject({ values: [testId('dee')], full: false, rows: [] })
        gate.releaseAll()
        await waitFor(() => set.ledger.isLive(testId('dee')), 'dee to be live')
        expect(authorChanges).toEqual([])
        expect(shown.filter((entry) => entry.endsWith('no author'))).toEqual([])
        await query.cleanup()
    })

    it('a reconnect after rows changed on the server while the socket was down: the deleted rows leave the key sets and the stores, the rest stays', async () => {
        const writer = open('bob')
        await seed(writer)
        const gate = new Gate()
        const alice = open('alice', gate)
        const query = mounted(createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author', 'comments_via_note', 'comments_via_note.author') })))
        await query.preload()
        await untilChanged([alice.comments, alice.authors], () => alice.comments.has(testId('c1')) && alice.authors.has(testId('bo')))
        const readies = gate.delivered.filter((frame) => frame === 'ready').length
        // The close event of the socket: the client's own listener of it ran first.
        const socket = gate.current
        if (socket === null) throw new Error('no socket')
        const closed = new Promise<void>((resolve) => socket.addEventListener('close', () => resolve(), { once: true }))
        gate.offline = true
        socket.close()
        await closed
        expect(alice.connection.status()).not.toBe('open')
        // c1 leaves and n2 moves to cy: nothing needs bo any more.
        await writer.connection.write([
            { op: 'delete', collection: COMMENTS, id: testId('c1') },
            { op: 'update', collection: NOTES, id: testId('n2'), set: { author: testId('cy') } },
        ])
        gate.offline = false
        await gate.untilDelivered(() => gate.delivered.filter((frame) => frame === 'ready').length > readies)
        await untilChanged([alice.comments, alice.authors], () => !alice.comments.has(testId('c1')) && !alice.authors.has(testId('bo')) && alice.authors.has(testId('cy')))
        expect(ids(query)).toEqual([testId('n1'), testId('n2')])
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('cy')])
        expect(ids(alice.comments)).toEqual([])
        await query.cleanup()
    })

    it('a server restart that changes the role of the user (a ready that is not resumed) gives a fresh snapshot with its expanded nodes: the root list and the targets never lose a kept row', async () => {
        const writer = open('bob')
        await seed(writer)
        const gate = new Gate()
        const alice = open('alice', gate)
        const query = createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author', 'comments_via_note') }))
        await query.preload()
        // The snapshot of the notes and the answers of the two key subscriptions: each subscription has a number.
        const answers = (from: number) => gate.frames.slice(from).filter((frame) => frame.t === 'snapshot' || frame.t === 'delta')
        await gate.untilDelivered(() => answers(0).length === 3)
        const changed: string[] = []
        logChanges(changed, 'notes', alice.notes)
        logChanges(changed, 'authors', alice.authors)
        logChanges(changed, 'comments', alice.comments)
        logChanges(changed, 'query', query)
        const removed = () => changed.filter((entry) => entry.includes(' delete '))
        const before = gate.frames.length
        // The server resumes a session across a restart on the same database (the session is a fingerprint of the
        // database, the schema, the user and the role), and a resumed subscription gets a delta. A new role is a new session.
        await server.restart({ roles: { alice: 'admin' } })
        await gate.untilDelivered(() => answers(before).length === 3)
        expect(gate.frames.slice(before).find((frame) => frame.t === 'ready')).toMatchObject({ resumed: false })
        const fresh = answers(before)
        expect(fresh.map((frame) => frame.t)).toEqual(['snapshot', 'snapshot', 'snapshot'])
        expect(fresh[0]).toMatchObject({ expanded: [{ path: 'author' }, { path: 'comments_via_note' }] })
        await writer.connection.write([{ op: 'update', collection: NOTES, id: testId('n1'), set: { title: 'one again' } }])
        await untilChanged([query], () => query.get(testId('n1'))?.title === 'one again')
        expect(removed()).toEqual([])
        expect(ids(query)).toEqual([testId('n1'), testId('n2')])
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo')])
        expect(ids(alice.comments)).toEqual([testId('c1')])
        expect(alice.sent).toEqual([
            { collection: NOTES, expand: ['author', 'comments_via_note'] },
            { collection: AUTHORS, expand: undefined, keys: 'id' },
            { collection: COMMENTS, expand: undefined, keys: 'note' },
        ])
        await query.cleanup()
    })
})
