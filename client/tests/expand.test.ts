// Expand on the client (2b spec section 7; covered loads on a fake socket are in tests/expand-cover.test.ts): the registry of collections, the views of
// `fetchRelations`, and the filing of expanded rows into their own collections under holders. The first part
// runs on a fake socket, so that every frame and its order is exact; the second part runs against the real
// server, which computes real expansions.

import { createLiveQueryCollection, eq, IR, toArray } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, expectTypeOf, it, vi } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, type ExpandPath, type FerrobaseCollection, FerrobaseError, type FerrobaseRow, type Row } from '../src/index.ts'
// Internal parts of the client (not exported from the package): the tests read the registry and the mirror.
import { expandNodes, type NodeMirror } from '../src/expand.ts'
import { type FiledTarget, registryOf } from '../src/registry.ts'
import { type CollectionWrite, SubsetRows } from '../src/subset-rows.ts'
import type { Condition } from '../src/wire.ts'
import { coreSchema } from '../src/schema.ts'
import { type FakeSocket, fakeSockets, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { nameOf, testId, waitFor } from './helpers.ts'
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

/** The node mirrors that target a collection, by path. */
function nodesOf(connection: Connection, address: string): Record<string, NodeMirror> {
    return Object.fromEntries([...registryOf(connection).nodesTargeting(address)].map((node) => [node.path, node]))
}

/** A plain view of a node mirror's sets, for exact comparisons. */
function mirrorOf(node: NodeMirror | undefined) {
    if (!node) {
        return undefined
    }
    return {
        keys: Object.fromEntries([...node.keys].sort()),
        parents: [...node.parents].sort(),
        capped: [...node.capped].sort(),
        live: node.live,
    }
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

    function setup(options: { alwaysFetchRelations?: ExpandPath<typeof schema.notes>[]; userId?: string } = {}) {
        const fakes = fakeSockets()
        const reported: FerrobaseError[] = []
        const connection = connect({ url: 'ws://fake/ws', userId: options.userId ?? testId('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => reported.push(error) })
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
        return { connection, socket, sockets: fakes.sockets, authors, comments, notes, subs, unsubs, reported, log, watch }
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
            const nodes = expandNodes(['comments_via_note.author', 'author', 'comments_via_note', 'author'], root, schemaOf, '7')
            expect(
                nodes.map((node) => ({ path: node.path, collection: node.collection, parent: node.parent?.path ?? null, link: node.link, holder: node.holder }))
            ).toEqual([
                { path: 'comments_via_note', collection: COMMENTS, parent: null, link: { kind: 'back', field: 'note' }, holder: `x:${NOTES}:7:comments_via_note` },
                { path: 'author', collection: AUTHORS, parent: null, link: { kind: 'forward', field: 'author' }, holder: `x:${NOTES}:7:author` },
                { path: 'comments_via_note.author', collection: AUTHORS, parent: 'comments_via_note', link: { kind: 'forward', field: 'author' }, holder: `x:${NOTES}:7:comments_via_note.author` },
            ])
            expect(nodes.every((node) => node.keys.size === 0 && node.parents.size === 0 && node.capped.size === 0 && !node.live)).toBe(true)
        })

        it('follows a self link both ways and a link to the core users', () => {
            const s = setup()
            createFerrobaseCollection({ connection: s.connection, collection: coreSchema.users })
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
            const other = connect({ url: 'ws://fake/ws', userId: testId('alice'), webSocketFactory: fakeSockets().factory })
            connections.push(other)
            const theirs = createFerrobaseCollection({ connection: other, package: 'expand', collection: schema.authors })
            expect(theirs).not.toBe(s.authors)
            expect(registryOf(s.connection).target(AUTHORS)?.address).toBe(AUTHORS)
            expect(registryOf(other).target(AUTHORS)).not.toBe(registryOf(s.connection).target(AUTHORS))
            expect(registryOf(s.connection).target('expand/nothing')).toBeUndefined()
        })

        it('a second collection of one address (a module hot reload) replaces the first: the rows go to the new one, the old one gets nothing more, no sub leaks', async () => {
            const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
            try {
                const s = setup()
                const { sub } = await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
                expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
                const fresh = createFerrobaseCollection({ connection: s.connection, package: 'expand', collection: schema.authors })
                expect(warn).toHaveBeenCalledTimes(1)
                expect(String(warn.mock.calls[0]?.[0])).toContain(`"${AUTHORS}"`)
                // The subscription with a node into the address asks for a fresh snapshot, which files into the new collection.
                expect(s.unsubs()).toEqual([sub.id])
                const again = s.subs().at(-1)
                expect(s.subs()).toHaveLength(2)
                expect(again).toMatchObject({ collection: NOTES, expand: ['author'] })
                s.socket().receive({ ...fullSnapshot(again as SubFrame, 9), expanded: fullSnapshot(again as SubFrame).expanded.slice(0, 1) })
                await waitFor(() => fresh.size === 2, 'the rows in the new collection')
                expect(stored(fresh)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
                expect(fresh.status).toBe('ready')
                s.socket().receive({ t: 'change', sub: again?.id, seq: 10, path: 'author', event: 'insert', row: author(testId('a3')) })
                s.socket().receive({ t: 'change', sub: again?.id, seq: 10, event: 'insert', row: note(testId('n3'), testId('a3')) })
                s.socket().receive({ t: 'commit', seq: 10 })
                expect(fresh.has(testId('a3'))).toBe(true)
                expect(s.authors.has(testId('a3'))).toBe(false)
                // A cleanup of the old collection does not disturb the subscriptions of the new one.
                await s.authors.cleanup()
                expect(s.subs()).toHaveLength(2)
                expect(s.unsubs()).toEqual([sub.id])
                // A third registration replaces again, with no second warning for the address.
                createFerrobaseCollection({ connection: s.connection, package: 'expand', collection: schema.authors })
                expect(warn).toHaveBeenCalledTimes(1)
            } finally {
                warn.mockRestore()
            }
        })

        it('a load whose expand names a collection that is not registered rejects with unregistered_collection and sends no sub', async () => {
            const fakes = fakeSockets()
            const connection = connect({ url: 'ws://fake/ws', userId: testId('alice'), webSocketFactory: fakes.factory })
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
            expect(s.subs()).toHaveLength(1)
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

    describe('filing', () => {
        it('files a snapshot into the target collections, every node before the root, deepest first; the mirror holds the keys and parents', async () => {
            const s = setup()
            s.watch()
            const { sub } = await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
            expect(sub.expand).toEqual([...FULL])
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))))
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2'))))
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n1'), testId('a2')), comment(testId('c2'), testId('n1'), testId('a1'))))
            expect(s.log).toEqual([
                'authors insert a1',
                'authors insert a2',
                'comments insert c1',
                'comments insert c2',
                'notes insert n1',
                'notes insert n2',
            ])
            const authorsNodes = nodesOf(s.connection, AUTHORS)
            expect(mirrorOf(authorsNodes.author)).toEqual({ keys: { [testId('a1')]: 1, [testId('a2')]: 1 }, parents: [], capped: [], live: true })
            expect(mirrorOf(authorsNodes['comments_via_note.author'])).toEqual({ keys: { [testId('a1')]: 1, [testId('a2')]: 1 }, parents: [], capped: [], live: true })
            expect(mirrorOf(nodesOf(s.connection, COMMENTS).comments_via_note)).toEqual({ keys: {}, parents: [testId('n1'), testId('n2')], capped: [], live: true })
        })

        it('applies each frame of a commit: node frames to their targets, the root last, and keeps the mirror', async () => {
            const s = setup()
            s.watch()
            await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
            s.log.length = 0
            const id = s.subs()[0]?.id
            // Commit 4: n2's author moves from a2 to a3, and a new note n3 (author a3) with a comment c3 (by a4).
            s.socket().receive({ t: 'change', sub: id, seq: 4, path: 'comments_via_note.author', event: 'insert', row: author(testId('a4')) })
            s.socket().receive({ t: 'change', sub: id, seq: 4, path: 'comments_via_note', event: 'insert', row: comment(testId('c3'), testId('n3'), testId('a4')) })
            s.socket().receive({ t: 'change', sub: id, seq: 4, path: 'author', event: 'insert', row: author(testId('a3')) })
            s.socket().receive({ t: 'change', sub: id, seq: 4, event: 'update', row: note(testId('n2'), testId('a3'), { _version: 2 }) })
            s.socket().receive({ t: 'change', sub: id, seq: 4, event: 'insert', row: note(testId('n3'), testId('a3')) })
            s.socket().receive({ t: 'commit', seq: 4 })
            expect(s.log).toEqual(['authors insert a4', 'comments insert c3', 'authors insert a3', 'notes update n2', 'notes insert n3'])
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1')), note(testId('n2'), testId('a3'), { _version: 2 }), note(testId('n3'), testId('a3'))))
            // a2 is still held by comments_via_note.author (c1 is by a2): the server sent no delete for the author node yet.
            expect(stored(s.authors)).toEqual(byId(author(testId('a1')), author(testId('a2')), author(testId('a3')), author(testId('a4'))))
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n1'), testId('a2')), comment(testId('c2'), testId('n1'), testId('a1')), comment(testId('c3'), testId('n3'), testId('a4'))))
            const nodes = nodesOf(s.connection, AUTHORS)
            expect(mirrorOf(nodes.author)?.keys).toEqual({ [testId('a1')]: 1, [testId('a3')]: 2 })
            expect(mirrorOf(nodes['comments_via_note.author'])?.keys).toEqual({ [testId('a1')]: 1, [testId('a2')]: 1, [testId('a4')]: 1 })
            expect(mirrorOf(nodesOf(s.connection, COMMENTS).comments_via_note)?.parents).toEqual([testId('n1'), testId('n2'), testId('n3')])

            // Commit 5: the author node lets a2 go: a2 stays, held by comments_via_note.author. Each node's update of a1
            // changes the one row of the store: the last frame wins (the server can send a row of one commit in two
            // nodes; when they differ, the later frame has the newer version).
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: id, seq: 5, path: 'comments_via_note.author', event: 'update', row: author(testId('a1'), 'Ann', 2) })
            s.socket().receive({ t: 'change', sub: id, seq: 5, path: 'author', event: 'delete', id: testId('a2') })
            s.socket().receive({ t: 'change', sub: id, seq: 5, path: 'author', event: 'update', row: author(testId('a1'), 'Ann B.', 3) })
            s.socket().receive({ t: 'commit', seq: 5 })
            expect(s.log).toEqual(['authors update a1', 'authors update a1'])
            expect(stored(s.authors)[testId('a1')]).toEqual(author(testId('a1'), 'Ann B.', 3))
            expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2'), testId('a3'), testId('a4')])

            // Commit 6: c1 leaves (its note's comments), then its author a2 leaves the deeper node: a2 has no holder left.
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: id, seq: 6, path: 'comments_via_note.author', event: 'delete', id: testId('a2') })
            s.socket().receive({ t: 'change', sub: id, seq: 6, path: 'comments_via_note', event: 'delete', id: testId('c1') })
            s.socket().receive({ t: 'commit', seq: 6 })
            // The releases wait for the commit frame, and go parents first.
            expect(s.log).toEqual(['comments delete c1', 'authors delete a2'])
            expect(mirrorOf(nodesOf(s.connection, AUTHORS)['comments_via_note.author'])?.keys).toEqual({ [testId('a1')]: 1, [testId('a4')]: 1 })

            // Commit 7: n3 leaves the root: the server first sends the node deletes of its rows, then the root delete.
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: id, seq: 7, path: 'comments_via_note.author', event: 'delete', id: testId('a4') })
            s.socket().receive({ t: 'change', sub: id, seq: 7, path: 'comments_via_note', event: 'delete', id: testId('c3') })
            s.socket().receive({ t: 'change', sub: id, seq: 7, event: 'delete', id: testId('n3') })
            s.socket().receive({ t: 'commit', seq: 7 })
            expect(s.log).toEqual(['notes delete n3', 'comments delete c3', 'authors delete a4'])
            expect(mirrorOf(nodesOf(s.connection, AUTHORS).author)?.keys).toEqual({ [testId('a1')]: 1, [testId('a3')]: 1 })
            expect(mirrorOf(nodesOf(s.connection, COMMENTS).comments_via_note)?.parents).toEqual([testId('n1'), testId('n2')])
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'), 'Ann B.', 3), author(testId('a3'))))
            expect(s.reported).toEqual([])
        })

        it('a row that two nodes and an own subset of the target hold leaves the target only when the last holder lets go', async () => {
            const s = setup()
            s.watch()
            const own = createLiveQueryCollection((q) => q.from({ author: s.authors }).where(({ author: row }) => eq(row.name, 'A1')))
            const ownLoaded = own.preload()
            await waitFor(() => s.subs().length === 1, 'the authors sub')
            s.socket().receive({ t: 'snapshot', sub: s.subs()[0]?.id, rows: [author(testId('a1'))], seq: 2 })
            await ownLoaded
            const { query } = await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
            const id = s.subs()[1]?.id
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: id, seq: 4, path: 'comments_via_note.author', event: 'delete', id: testId('a1') })
            s.socket().receive({ t: 'commit', seq: 4 })
            s.socket().receive({ t: 'change', sub: id, seq: 5, path: 'author', event: 'delete', id: testId('a1') })
            s.socket().receive({ t: 'commit', seq: 5 })
            expect(s.log).toEqual([])
            expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
            await own.cleanup()
            await waitFor(() => !s.authors.has(testId('a1')), 'a1 to leave with its last holder')
            expect(Object.keys(stored(s.authors))).toEqual([testId('a2')])
            await query.cleanup()
        })

        it('a cap frame marks a parent of a back node capped and complete again; the mark goes when the parent leaves the root', async () => {
            const s = setup()
            const { sub } = await liveAll(s, s.notes.fetchRelations('comments_via_note'), (frame) => ({
                t: 'snapshot',
                sub: frame.id,
                rows: [note(testId('n1'), null), note(testId('n2'), null)],
                seq: 3,
                expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n1'), null)], capped: [testId('n1')] }],
            }))
            const node = () => mirrorOf(nodesOf(s.connection, COMMENTS).comments_via_note)
            expect(node()).toEqual({ keys: {}, parents: [testId('n1'), testId('n2')], capped: [testId('n1')], live: true })
            s.socket().receive({ t: 'cap', sub: sub.id, seq: 4, path: 'comments_via_note', parent: testId('n1'), capped: false })
            s.socket().receive({ t: 'cap', sub: sub.id, seq: 4, path: 'comments_via_note', parent: testId('n2'), capped: true })
            s.socket().receive({ t: 'commit', seq: 4 })
            expect(node()?.capped).toEqual([testId('n2')])
            // A new parent: its cap frame comes before the root insert of the parent (node frames first).
            s.socket().receive({ t: 'cap', sub: sub.id, seq: 5, path: 'comments_via_note', parent: testId('n3'), capped: true })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 5, event: 'insert', row: note(testId('n3'), null) })
            s.socket().receive({ t: 'commit', seq: 5 })
            expect(node()).toEqual({ keys: {}, parents: [testId('n1'), testId('n2'), testId('n3')], capped: [testId('n2'), testId('n3')], live: true })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 6, event: 'delete', id: testId('n2') })
            s.socket().receive({ t: 'commit', seq: 6 })
            expect(node()).toEqual({ keys: {}, parents: [testId('n1'), testId('n3')], capped: [testId('n3')], live: true })
        })

        it('a cap frame for a forward node is a protocol error: the subscription asks for a fresh snapshot', async () => {
            const s = setup()
            const { sub } = await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
            s.socket().receive({ t: 'cap', sub: sub.id, seq: 4, path: 'author', parent: testId('n1'), capped: true })
            expect(s.reported.map((error) => error.code)).toEqual(['handler_failed'])
            expect(s.unsubs()).toEqual([sub.id])
            expect(s.subs().at(-1)).toMatchObject({ collection: NOTES, expand: ['author'] })
        })

        it('unload ends the sub and releases every node holder: the targets keep only the rows that other holders hold', async () => {
            const s = setup()
            const first = await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
            const second = await liveAll(s, s.notes.fetchRelations('author').fetchRelations(), (sub) => ({
                t: 'snapshot',
                sub: sub.id,
                rows: [note(testId('n1'), testId('a1'))],
                seq: 3,
                expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }],
            }))
            expect(s.subs().map((sub) => sub.expand)).toEqual([[...FULL], ['author']])
            await first.query.cleanup()
            await waitFor(() => s.unsubs().length === 1, 'the unsub of the first query')
            expect(s.unsubs()).toEqual([first.sub.id])
            expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
            expect(stored(s.comments)).toEqual({})
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1'))))
            expect(Object.keys(nodesOf(s.connection, AUTHORS))).toEqual(['author'])
            await second.query.cleanup()
            await waitFor(() => s.unsubs().length === 2, 'the unsub of the second query')
            expect([stored(s.authors), stored(s.comments), stored(s.notes)]).toEqual([{}, {}, {}])
            expect(registryOf(s.connection).nodesTargeting(AUTHORS).size).toBe(0)
            expect(registryOf(s.connection).nodesTargeting(COMMENTS).size).toBe(0)
        })

        it('a cleanup of the root collection ends its subscriptions and releases every node holder in the targets', async () => {
            const s = setup()
            const { sub } = await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
            await s.notes.cleanup({ dependents: true })
            expect(s.unsubs()).toEqual([sub.id])
            expect([stored(s.notes), stored(s.authors), stored(s.comments)]).toEqual([{}, {}, {}])
            expect(registryOf(s.connection).nodesTargeting(AUTHORS).size).toBe(0)
            expect(registryOf(s.connection).nodesTargeting(COMMENTS).size).toBe(0)
        })

        it('a self link files into the root collection itself: a row that the root and a node hold leaves with its last holder', async () => {
            const s = setup()
            const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('parent') }).where(({ note }) => eq(note.title, 'child')))
            const loaded = query.preload()
            await waitFor(() => s.subs().length === 1, 'the sub')
            const id = s.subs()[0]?.id
            expect(s.subs()[0]).toMatchObject({ expand: ['parent'] })
            s.socket().receive({
                t: 'snapshot',
                sub: id,
                rows: [note(testId('n2'), null, { title: 'child', parent: testId('n1') }), note(testId('n3'), null, { title: 'child', parent: testId('n2') })],
                seq: 3,
                expanded: [{ path: 'parent', collection: NOTES, rows: [note(testId('n1'), null), note(testId('n2'), null, { title: 'child', parent: testId('n1') })] }],
            })
            await loaded
            expect(Object.keys(stored(s.notes))).toEqual([testId('n1'), testId('n2'), testId('n3')])
            expect(mirrorOf(nodesOf(s.connection, NOTES).parent)?.keys).toEqual({ [testId('n1')]: 1, [testId('n2')]: 1 })
            // n2 leaves the root (its title changes) but stays as the parent of n3.
            s.socket().receive({ t: 'change', sub: id, seq: 4, event: 'delete', id: testId('n2') })
            s.socket().receive({ t: 'commit', seq: 4 })
            expect(Object.keys(stored(s.notes))).toEqual([testId('n1'), testId('n2'), testId('n3')])
            expect(mirrorOf(nodesOf(s.connection, NOTES).parent)?.keys).toEqual({ [testId('n2')]: 1 })
            s.socket().receive({ t: 'change', sub: id, seq: 5, path: 'parent', event: 'delete', id: testId('n1') })
            s.socket().receive({ t: 'commit', seq: 5 })
            expect(Object.keys(stored(s.notes))).toEqual([testId('n2'), testId('n3')])
            await query.cleanup()
            await waitFor(() => s.notes.size === 0, 'every row to leave')
        })

        it('a target that no live query uses receives rows, and its hold keeps it ready while a node targets it', async () => {
            const s = setup()
            expect(s.comments.status).toBe('idle')
            const { query } = await liveAll(s, s.notes.fetchRelations('comments_via_note'), (sub) => ({ ...fullSnapshot(sub), expanded: fullSnapshot(sub).expanded.slice(1, 2) }))
            expect(s.comments.status).toBe('ready')
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n1'), testId('a2')), comment(testId('c2'), testId('n1'), testId('a1'))))
            // The filed rows are in the target's store; covered loads (tests/expand-cover.test.ts) read them.
            await query.cleanup()
            await waitFor(() => s.unsubs().length === 1, 'the unsub')
            expect(stored(s.comments)).toEqual({})
        })

        it('an explicit cleanup of a target while a node holds rows in it: the rows go, and the subscription gets them again by a fresh snapshot', async () => {
            const s = setup()
            const { sub } = await liveAll(s, s.notes.fetchRelations('comments_via_note'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(1, 2) }))
            await s.comments.cleanup()
            expect(s.comments.size).toBe(0)
            expect(s.unsubs()).toEqual([sub.id])
            const fresh = s.subs().at(-1)
            expect(fresh).toMatchObject({ collection: NOTES, expand: ['comments_via_note'] })
            expect(mirrorOf(nodesOf(s.connection, COMMENTS).comments_via_note)?.live).toBe(false)
            s.socket().receive({ ...fullSnapshot(fresh as SubFrame, 9), expanded: fullSnapshot(fresh as SubFrame).expanded.slice(1, 2) })
            await waitFor(() => s.comments.size === 2, 'the comments to come back')
            expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n1'), testId('a2')), comment(testId('c2'), testId('n1'), testId('a1'))))
            expect(mirrorOf(nodesOf(s.connection, COMMENTS).comments_via_note)).toEqual({ keys: {}, parents: [testId('n1'), testId('n2')], capped: [], live: true })
        })
    })

    describe('a held row never leaves a store and comes back within one server answer', () => {
        const DEEP = ['author', 'comments_via_note.author'] as const

        function reconnect(s: Setup) {
            const index = s.sockets.length - 1
            s.socket(index).fireClose()
            return waitFor(() => s.sockets.length > index + 1, 'the next socket').then(() => {
                const next = s.socket(index + 1)
                next.fireOpen()
                next.receive(ready(50, 'a'.repeat(32), true))
                return next
            })
        }

        /** n1 with no author; its comment c1 is by A: A is held only by the deep node `comments_via_note.author`. */
        function deepOnly(sub: SubFrame): SnapshotFrame {
            return {
                t: 'snapshot',
                sub: sub.id,
                rows: [note(testId('n1'), null)],
                seq: 3,
                expanded: [
                    { path: 'author', collection: AUTHORS, rows: [] },
                    { path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n1'), 'A')], capped: [] },
                    { path: 'comments_via_note.author', collection: AUTHORS, rows: [author('A')] },
                ],
            }
        }

        it('a reconnect snapshot that moves a row from a deep node to a shallow node: no delete of the row', async () => {
            const s = setup()
            s.watch()
            await liveAll(s, s.notes.fetchRelations(...DEEP), deepOnly)
            s.log.length = 0
            const next = await reconnect(s)
            const resent = s.subs().at(-1)
            // While the socket was down, c1 was deleted and n1's author became A.
            next.receive({
                t: 'snapshot',
                sub: resent?.id,
                rows: [note(testId('n1'), 'A', { _version: 2 })],
                seq: 60,
                expanded: [
                    { path: 'author', collection: AUTHORS, rows: [author('A')] },
                    { path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] },
                    { path: 'comments_via_note.author', collection: AUTHORS, rows: [] },
                ],
            })
            await waitFor(() => !s.comments.has(testId('c1')), 'c1 to leave')
            // A is never deleted (an update to the same row emits no change).
            expect(s.log.filter((entry) => entry.startsWith('authors'))).toEqual([])
            expect(stored(s.authors)).toEqual(byId(author('A')))
            expect(stored(s.notes)).toEqual(byId(note(testId('n1'), 'A', { _version: 2 })))
        })

        it('a reconnect snapshot that moves a row from a self-link node to the root: no delete of the row', async () => {
            const s = setup()
            s.watch()
            const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('parent') }).where(({ note }) => eq(note.title, 'child')))
            const loaded = query.preload()
            await waitFor(() => s.subs().length === 1, 'the sub')
            s.socket().receive({
                t: 'snapshot',
                sub: s.subs()[0]?.id,
                rows: [note(testId('n2'), null, { title: 'child', parent: testId('n1') })],
                seq: 3,
                expanded: [{ path: 'parent', collection: NOTES, rows: [note(testId('n1'), null)] }],
            })
            await loaded
            s.log.length = 0
            const next = await reconnect(s)
            // While the socket was down, n1 became a child itself (no parent), and n2 left.
            next.receive({
                t: 'snapshot',
                sub: s.subs().at(-1)?.id,
                rows: [note(testId('n1'), null, { title: 'child', _version: 2 })],
                seq: 60,
                expanded: [{ path: 'parent', collection: NOTES, rows: [] }],
            })
            await waitFor(() => !s.notes.has(testId('n2')), 'n2 to leave')
            expect(s.log).toEqual(['notes update n1', 'notes delete n2'])
            expect(query.toArray.map((row) => row.id)).toEqual([testId('n1')])
            await query.cleanup()
        })

        it('a live commit that deletes a row in a deep node and inserts it in a shallow node: no delete of the row', async () => {
            const s = setup()
            s.watch()
            const { sub } = await liveAll(s, s.notes.fetchRelations(...DEEP), deepOnly)
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note.author', event: 'delete', id: 'A' })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note', event: 'delete', id: testId('c1') })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'author', event: 'insert', row: author('A') })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'update', row: note(testId('n1'), 'A', { _version: 2 }) })
            expect(s.log).toEqual(['notes update n1'])
            s.socket().receive({ t: 'commit', seq: 4 })
            expect(s.log).toEqual(['notes update n1', 'comments delete c1'])
            expect(stored(s.authors)).toEqual(byId(author('A')))
        })

        it('a real delete of a live commit: the rows leave at its commit frame, not before; parents before the rows that they point to', async () => {
            const s = setup()
            s.watch()
            const { sub } = await liveAll(s, s.notes.fetchRelations(...DEEP), deepOnly)
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note.author', event: 'delete', id: 'A' })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note', event: 'delete', id: testId('c1') })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'delete', id: testId('n1') })
            expect(s.log).toEqual([])
            expect(Object.keys(stored(s.authors))).toEqual(['A'])
            s.socket().receive({ t: 'commit', seq: 4 })
            expect(s.log).toEqual(['notes delete n1', 'comments delete c1', 'authors delete A'])
            expect([stored(s.notes), stored(s.comments), stored(s.authors)]).toEqual([{}, {}, {}])
        })

        it('a socket that closes before the commit frame: the deleted rows stay, and the next snapshot removes them', async () => {
            const s = setup()
            s.watch()
            const { sub } = await liveAll(s, s.notes.fetchRelations(...DEEP), deepOnly)
            s.log.length = 0
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note.author', event: 'delete', id: 'A' })
            s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note', event: 'delete', id: testId('c1') })
            const next = await reconnect(s)
            expect(s.log).toEqual([])
            expect(Object.keys(stored(s.authors))).toEqual(['A'])
            // A commit of another subscription on the new socket, before the snapshot, applies nothing of the old one.
            next.receive({ t: 'commit', seq: 51 })
            expect(s.log).toEqual([])
            next.receive({
                t: 'snapshot',
                sub: s.subs().at(-1)?.id,
                rows: [note(testId('n1'), null)],
                seq: 60,
                expanded: [
                    { path: 'author', collection: AUTHORS, rows: [] },
                    { path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] },
                    { path: 'comments_via_note.author', collection: AUTHORS, rows: [] },
                ],
            })
            await waitFor(() => !s.authors.has('A'), 'A to leave')
            expect(s.log.filter((entry) => entry.includes(' delete '))).toEqual(['comments delete c1', 'authors delete A'])
        })
    })

    describe('reconnect and errors', () => {
        function reconnect(s: Setup, resumed: boolean) {
            const index = s.sockets.length - 1
            s.socket(index).fireClose()
            return waitFor(() => s.sockets.length > index + 1, 'the next socket').then(() => {
                const next = s.socket(index + 1)
                next.fireOpen()
                next.receive(ready(50, 'a'.repeat(32), resumed))
                return next
            })
        }

        for (const resumed of [true, false]) {
            it(`after a reconnect (resumed: ${resumed}) the sub has no since; its snapshot replaces every node, with no moment without a kept row`, async () => {
                const s = setup()
                s.watch()
                await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
                s.socket().receive({ t: 'commit', seq: 4 })
                s.log.length = 0
                const next = await reconnect(s, resumed)
                // While the socket was down the rows stayed.
                expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
                const resent = s.subs()[0]
                expect(resent).toEqual({ t: 'sub', id: resent?.id, collection: NOTES, where: null, expand: [...FULL] })
                // n2 left; c1 changed its author to a1; a2 is in no node any more.
                next.receive({
                    t: 'snapshot',
                    sub: resent?.id,
                    rows: [note(testId('n1'), testId('a1'))],
                    seq: 60,
                    expanded: [
                        { path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] },
                        { path: 'comments_via_note', collection: COMMENTS, rows: [comment(testId('c1'), testId('n1'), testId('a1'), 2), comment(testId('c2'), testId('n1'), testId('a1'))], capped: [] },
                        { path: 'comments_via_note.author', collection: AUTHORS, rows: [author(testId('a1'))] },
                    ],
                })
                await waitFor(() => !s.authors.has(testId('a2')), 'a2 to leave')
                expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a1'))))
                expect(stored(s.authors)).toEqual(byId(author(testId('a1'))))
                expect(stored(s.comments)).toEqual(byId(comment(testId('c1'), testId('n1'), testId('a1'), 2), comment(testId('c2'), testId('n1'), testId('a1'))))
                // Only the rows that left were deleted: a kept row was never absent.
                expect(s.log.filter((entry) => entry.includes('delete'))).toEqual(['notes delete n2', 'authors delete a2'])
                expect(mirrorOf(nodesOf(s.connection, AUTHORS).author)?.keys).toEqual({ [testId('a1')]: 1 })
                expect(mirrorOf(nodesOf(s.connection, COMMENTS).comments_via_note)?.parents).toEqual([testId('n1')])
            })
        }

        it('a refusal of the first sub with expand rejects the load with the server code; no node holds anything', async () => {
            const s = setup()
            const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
            const loaded = query.preload()
            await waitFor(() => s.subs().length === 1, 'the sub')
            s.socket().receive({ t: 'error', code: 'invalid_expand', message: 'declare an index', id: s.subs()[0]?.id })
            await expect(loaded).rejects.toMatchObject({ code: 'invalid_expand' })
            expect(registryOf(s.connection).nodesTargeting(AUTHORS).size).toBe(0)
        })

        it('a first snapshot with an expanded path that is not a node rejects the load with invalid_message and ends the sub', async () => {
            const s = setup()
            const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
            const loaded = query.preload()
            await waitFor(() => s.subs().length === 1, 'the sub')
            const sub = s.subs()[0]
            s.socket().receive({
                t: 'snapshot',
                sub: sub?.id,
                rows: [note(testId('n1'), testId('a1'))],
                seq: 3,
                expanded: [
                    { path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] },
                    { path: 'parent', collection: NOTES, rows: [] },
                ],
            })
            await expect(loaded).rejects.toMatchObject({ code: 'invalid_message' })
            expect(s.unsubs()).toEqual([sub?.id])
            expect(s.reported.map((error) => error.code)).toEqual(['invalid_message'])
            expect([s.notes.size, s.authors.size]).toEqual([0, 0])
        })

        it('a later snapshot with an expanded path that is not a node: a fresh snapshot is asked for once; a second one ends the subscription', async () => {
            const s = setup()
            const { sub } = await liveAll(s, s.notes.fetchRelations('author'), (frame) => ({ ...fullSnapshot(frame), expanded: fullSnapshot(frame).expanded.slice(0, 1) }))
            const strange = (id: string | undefined, seq: number) => ({
                t: 'snapshot',
                sub: id,
                rows: [note(testId('n1'), testId('a1'))],
                seq,
                expanded: [
                    { path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] },
                    { path: 'parent', collection: NOTES, rows: [] },
                ],
            })
            // The answer after a reconnect is strange.
            let socket = await reconnect(s, true)
            const second = s.subs().at(-1)
            socket.receive(strange(second?.id, 55))
            expect(s.unsubs()).toEqual([second?.id])
            const third = s.subs().at(-1)
            expect(third?.id).not.toBe(second?.id)
            expect(third).toEqual({ t: 'sub', id: third?.id, collection: NOTES, where: null, expand: ['author'] })
            socket.receive({ ...fullSnapshot(third as SubFrame, 56), expanded: fullSnapshot(third as SubFrame).expanded.slice(0, 1) })
            expect(s.notes.health.failureReason).toBeNull()
            // A good snapshot resets the rule: the next strange answer asks again once, the one after ends it.
            socket = await reconnect(s, true)
            const fourth = s.subs().at(-1)
            socket.receive(strange(fourth?.id, 57))
            const fifth = s.subs().at(-1)
            expect(fifth?.id).not.toBe(fourth?.id)
            socket.receive(strange(fifth?.id, 58))
            expect(s.subs().at(-1)?.id).toBe(fifth?.id)
            expect(s.unsubs()).toEqual([fourth?.id, fifth?.id])
            expect(sub.id).not.toBe(second?.id)
            // The rows stay (stale) until the demand ends, as after any error that ends an established subscription.
            expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
            expect(s.notes.health.failureReason).toMatchObject({ code: 'invalid_message' })
        })

        it('an error that ends a subscription after its snapshot goes to the root health; the node rows stay until the demand ends', async () => {
            const s = setup()
            const { query, sub } = await liveAll(s, s.notes.fetchRelations(...FULL), fullSnapshot)
            s.socket().receive({ t: 'error', code: 'too_many_rows', message: 'a node passed 10000 rows', id: sub.id })
            expect(s.notes.health.failureReason).toMatchObject({ code: 'too_many_rows' })
            expect(Object.keys(stored(s.authors))).toEqual([testId('a1'), testId('a2')])
            expect(mirrorOf(nodesOf(s.connection, AUTHORS).author)?.live).toBe(false)
            await query.cleanup()
            await waitFor(() => s.authors.size === 0 && s.comments.size === 0, 'the node rows to leave with the demand')
            expect(s.notes.health.failureReason).toBeNull()
        })
    })
})

/**
 * A target collection whose store is a plain map that refuses as TanStack DB does (an insert of a key that it
 * holds, an update or a delete of a key that it lacks) and that throws on demand: the strict store of part 2a.
 */
function strictTarget(address: string, definition: FiledTarget['definition']) {
    const store = new Map<string, Row>()
    const held = new SubsetRows((id) => store.get(id))
    let failNext = 0
    let holds = 0
    const target: FiledTarget = {
        address,
        definition,
        file(compute: (rows: SubsetRows) => CollectionWrite[]) {
            return held.change(
                () => compute(held),
                (writes) => {
                    const next = new Map(store)
                    for (const write of writes) {
                        if (failNext > 0) {
                            failNext -= 1
                            throw new Error('the store refused the write')
                        }
                        const id = write.type === 'delete' ? write.id : String(write.row.id)
                        if (write.type === 'insert' ? next.has(id) : !next.has(id)) {
                            throw new Error(`a ${write.type} of ${id} that the store cannot take`)
                        }
                        if (write.type === 'delete') {
                            next.delete(id)
                        } else {
                            next.set(id, write.row)
                        }
                    }
                    store.clear()
                    for (const [id, row] of next) {
                        store.set(id, row)
                    }
                    return Promise.resolve()
                }
            )
        },
        hold() {
            holds += 1
            return () => {
                holds -= 1
            }
        },
    }
    return {
        target,
        store,
        held,
        holds: () => holds,
        failNextWrites(count: number) {
            failNext = count
        },
    }
}

describe('a store that throws while the frames of a commit are applied', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    function setup() {
        const fakes = fakeSockets()
        const reported: FerrobaseError[] = []
        const connection = connect({ url: 'ws://fake/ws', userId: testId('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => reported.push(error) })
        connections.push(connection)
        const socket = () => {
            const found = fakes.sockets.at(-1)
            if (!found) throw new Error('no socket')
            return found
        }
        socket().fireOpen()
        socket().receive(ready())
        const authors = strictTarget(AUTHORS, schema.authors.compiled)
        registryOf(connection).register(AUTHORS, authors.target)
        const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
        const subs = () => socket().frames().filter((frame) => frame.t === 'sub') as unknown as SubFrame[]
        const unsubs = () => socket().frames().filter((frame) => frame.t === 'unsub').map((frame) => frame.id)
        return { connection, socket, authors, notes, subs, unsubs, reported }
    }

    /** True when some holder of the table holds the row: probed by an insert that is then rolled back. */
    function isHeld(rows: SubsetRows, id: string): boolean {
        let held = false
        try {
            rows.change(
                // The highest version wins over every stored row, so that a held row always gives an update.
                () => rows.applyInsert('probe', { id, _version: Number.MAX_SAFE_INTEGER }),
                (writes) => {
                    held = writes[0]?.type === 'update'
                    throw new Error('probe')
                }
            )
        } catch {
            // The probe always rolls back.
        }
        return held
    }

    it('a node frame that the target store refuses: no holder is ahead of the store, and the subscription asks for a fresh snapshot', async () => {
        const s = setup()
        const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
        const loaded = query.preload()
        await waitFor(() => s.subs().length === 1, 'the sub')
        const first = s.subs()[0]
        s.socket().receive({ t: 'snapshot', sub: first?.id, rows: [note(testId('n1'), testId('a1'))], seq: 3, expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }] })
        await loaded
        expect(s.authors.holds()).toBe(1)
        expect([...s.authors.store.keys()]).toEqual([testId('a1')])
        s.authors.failNextWrites(1)
        s.socket().receive({ t: 'change', sub: first?.id, seq: 4, path: 'author', event: 'insert', row: author(testId('a2')) })
        s.socket().receive({ t: 'change', sub: first?.id, seq: 4, event: 'update', row: note(testId('n1'), testId('a2')) })
        s.socket().receive({ t: 'commit', seq: 4 })
        // The store kept its rows, and the holder table went back with it: a2 is in neither.
        expect([...s.authors.store.keys()]).toEqual([testId('a1')])
        expect([isHeld(s.authors.held, testId('a1')), isHeld(s.authors.held, testId('a2'))]).toEqual([true, false])
        expect(s.reported.map((error) => error.code)).toEqual(['handler_failed'])
        // The subscription starts again: the old one ends, a new sub asks for a fresh snapshot, applied as a diff.
        expect(s.unsubs()).toEqual([first?.id])
        const fresh = s.subs()[1]
        expect(fresh).toMatchObject({ collection: NOTES, expand: ['author'] })
        expect(mirrorOf(nodesOf(s.connection, AUTHORS).author)?.live).toBe(false)
        s.socket().receive({ t: 'snapshot', sub: fresh?.id, rows: [note(testId('n1'), testId('a2'))], seq: 4, expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a2'))] }] })
        expect([...s.authors.store.keys()]).toEqual([testId('a2')])
        expect(stored(s.notes)).toEqual(byId(note(testId('n1'), testId('a2'))))
        expect(mirrorOf(nodesOf(s.connection, AUTHORS).author)).toEqual({ keys: { [testId('a2')]: 1 }, parents: [], capped: [], live: true })
        expect(s.notes.health.failureReason).toBeNull()
        await query.cleanup()
        await waitFor(() => s.authors.holds() === 0, 'the hold to end')
        expect([...s.authors.store.keys()]).toEqual([])
    })

    it('a second failure before the fresh snapshot applies stops the subscription: the error goes to the root health', async () => {
        const s = setup()
        const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
        const loaded = query.preload()
        await waitFor(() => s.subs().length === 1, 'the sub')
        s.socket().receive({ t: 'snapshot', sub: s.subs()[0]?.id, rows: [note(testId('n1'), testId('a1'))], seq: 3, expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }] })
        await loaded
        s.authors.failNextWrites(2)
        s.socket().receive({ t: 'change', sub: s.subs()[0]?.id, seq: 4, path: 'author', event: 'update', row: author(testId('a1'), 'x', 2) })
        s.socket().receive({ t: 'snapshot', sub: s.subs()[1]?.id, rows: [note(testId('n1'), testId('a1'))], seq: 4, expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'), 'x', 2)] }] })
        expect(s.subs()).toHaveLength(2)
        expect(s.unsubs()).toEqual([s.subs()[0]?.id, s.subs()[1]?.id])
        expect(s.notes.health.failureReason).toMatchObject({ code: 'handler_failed' })
        expect(s.authors.store.get(testId('a1'))).toEqual(author(testId('a1')))
        expect(mirrorOf(nodesOf(s.connection, AUTHORS).author)?.live).toBe(false)
        await query.cleanup()
        await waitFor(() => s.authors.store.size === 0, 'the rows to leave with the demand')
        expect(s.notes.health.failureReason).toBeNull()
    })

    it('a first snapshot that the target store refuses rejects the load; nothing stays filed', async () => {
        const s = setup()
        s.authors.failNextWrites(1)
        const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
        const loaded = query.preload()
        await waitFor(() => s.subs().length === 1, 'the sub')
        s.socket().receive({ t: 'snapshot', sub: s.subs()[0]?.id, rows: [note(testId('n1'), testId('a1'))], seq: 3, expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }] })
        await expect(loaded).rejects.toMatchObject({ code: 'handler_failed' })
        expect(s.authors.store.size).toBe(0)
        expect(s.notes.size).toBe(0)
        expect(s.authors.holds()).toBe(0)
        expect(isHeld(s.authors.held, testId('a1'))).toBe(false)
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

    /** A connection of the user named `user` (its id is `testId(user)`) that records the collection and the expand of each `sub` that it sends. */
    function open(user: string, gate?: Gate) {
        const real = connect({ url: server.wsUrl, userId: testId(user), webSocketFactory: gate?.factory })
        connections.push(real)
        const sent: { collection: string; expand: string[] | undefined }[] = []
        const connection: Connection = {
            ...real,
            subscribe(collection, query, handlers) {
                sent.push({ collection, expand: query.expand })
                return real.subscribe(collection, query, handlers)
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
        const query = createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author', 'comments_via_note', 'comments_via_note.author') }))
        await query.preload()
        expect(ids(query)).toEqual([testId('n1'), testId('n2')])
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo')])
        expect(ids(alice.comments)).toEqual([testId('c1')])
        expect(alice.sent).toEqual([{ collection: NOTES, expand: ['author', 'comments_via_note', 'comments_via_note.author'] }])

        await writer.connection.write([{ op: 'update', collection: AUTHORS, id: testId('ann'), set: { name: 'Ann B.' } }])
        await waitFor(() => alice.authors.get(testId('ann'))?.name === 'Ann B.', 'the new name of ann')

        // n2's author moves from bo to cy: bo stays (c1 is by bo), cy enters.
        await writer.connection.write([{ op: 'update', collection: NOTES, id: testId('n2'), set: { author: testId('cy') } }])
        await waitFor(() => alice.authors.has(testId('cy')) && query.get(testId('n2'))?.author === testId('cy'), 'cy to enter')
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo'), testId('cy')])

        // c1 leaves: bo is in no node any more.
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
        expect(alice.sent.map((sub) => sub.expand)).toEqual([['author'], ['author']])
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo')])
        await first.cleanup()
        await waitFor(() => !alice.authors.has(testId('bo')), 'bo to leave with the first subscription')
        expect(ids(alice.authors)).toEqual([testId('ann')])
        expect(ids(alice.notes)).toEqual([testId('n1')])
        await second.cleanup()
        await waitFor(() => alice.authors.size === 0 && alice.notes.size === 0, 'every row to leave')
    })

    it('a join and an include read the expanded rows from the store: one sub for the notes, none for the authors or the comments', async () => {
        const writer = open('bob')
        await seed(writer)
        const alice = open('alice')
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: alice.notes.fetchRelations('author', 'comments_via_note') })
                .join({ author: alice.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({
                    id: note.id,
                    name: author?.name,
                    comments: toArray(q.from({ comment: alice.comments }).where(({ comment }) => eq(comment.note, note.id))),
                }))
        )
        await query.preload()
        const shown = () => Object.fromEntries([...query.toArray].map((row) => [nameOf(row.id), [row.name ?? null, row.comments.map((c) => nameOf(c.id)).sort()]]))
        await waitFor(() => shown().n1?.[0] === 'Ann' && shown().n2?.[0] === 'Bo', 'the joined names')
        expect(shown()).toEqual({ n1: ['Ann', ['c1']], n2: ['Bo', []] })
        // A new note with a new author and a comment: still no sub but the first.
        await writer.connection.write([
            { op: 'insert', collection: AUTHORS, row: { id: testId('dee'), name: 'Dee' } },
            { op: 'insert', collection: NOTES, row: { id: testId('n3'), title: 'three', author: testId('dee') } },
            { op: 'insert', collection: COMMENTS, row: { id: testId('c3'), note: testId('n3'), body: 'new' } },
        ])
        await waitFor(() => shown().n3?.[0] === 'Dee' && shown().n3?.[1]?.length === 1, 'n3 with its author and comment')
        expect(alice.sent).toEqual([{ collection: NOTES, expand: ['author', 'comments_via_note'] }])
        await query.cleanup()
    })

    it('a join covered by another query\'s expansion stays correct when that expansion loses the parent: the load is promoted to its own sub', async () => {
        const writer = open('bob')
        await seed(writer)
        const alice = open('alice')
        const first = createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author') }).where(({ note }) => eq(note.title, 'one')))
        await first.preload()
        const second = createLiveQueryCollection((q) =>
            q
                .from({ note: alice.notes })
                .where(({ note }) => eq(note.author, testId('ann')))
                .join({ author: alice.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await second.preload()
        await waitFor(() => second.toArray[0]?.name === 'Ann', 'n1 with Ann')
        expect(alice.sent).toEqual([
            { collection: NOTES, expand: ['author'] },
            { collection: NOTES, expand: undefined },
        ])
        // n1 leaves the first query: the expansion lets ann go, and the second query's join gets its own sub.
        await writer.connection.write([{ op: 'update', collection: NOTES, id: testId('n1'), set: { title: 'uno' } }])
        await waitFor(() => first.size === 0, 'n1 to leave the first query')
        await waitFor(() => alice.sent.length === 3 && second.toArray[0]?.name === 'Ann', 'the promoted sub and Ann again')
        expect(alice.sent[2]).toEqual({ collection: AUTHORS, expand: undefined })
        // The promoted sub follows the server.
        await writer.connection.write([{ op: 'update', collection: AUTHORS, id: testId('ann'), set: { name: 'Ann C.' } }])
        await waitFor(() => second.toArray[0]?.name === 'Ann C.', 'the new name through the promoted sub')
        expect(second.toArray.map((row) => row.id)).toEqual([testId('n1')])
        await first.cleanup()
        await second.cleanup()
    })

    it('a server restart gives a fresh snapshot with its expanded nodes: the root list and the targets never lose a kept row', async () => {
        const writer = open('bob')
        await seed(writer)
        const gate = new Gate()
        const alice = open('alice', gate)
        const query = createLiveQueryCollection((q) => q.from({ note: alice.notes.fetchRelations('author', 'comments_via_note') }))
        await query.preload()
        const changed: string[] = []
        logChanges(changed, 'notes', alice.notes)
        logChanges(changed, 'authors', alice.authors)
        logChanges(changed, 'comments', alice.comments)
        logChanges(changed, 'query', query)
        const removed = () => changed.filter((entry) => entry.includes(' delete '))
        const snapshotsBefore = gate.delivered.filter((frame) => frame === 'snapshot').length
        await server.restart()
        await waitFor(() => gate.delivered.filter((frame) => frame === 'snapshot').length > snapshotsBefore, 'the snapshot after the restart')
        await writer.connection.write([{ op: 'update', collection: NOTES, id: testId('n1'), set: { title: 'one again' } }])
        await waitFor(() => query.get(testId('n1'))?.title === 'one again', 'the write after the restart')
        expect(removed()).toEqual([])
        expect(ids(query)).toEqual([testId('n1'), testId('n2')])
        expect(ids(alice.authors)).toEqual([testId('ann'), testId('bo')])
        expect(ids(alice.comments)).toEqual([testId('c1')])
        expect(alice.sent).toEqual([{ collection: NOTES, expand: ['author', 'comments_via_note'] }])
        await query.cleanup()
    })
})
