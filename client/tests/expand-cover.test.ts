// Covered loads (2b spec section 7.4): a load of a target collection that a live expansion already answers sends
// no `sub`, holds a reference on the covering subscription, and is promoted to a server subscription of its own
// when it loses the cover. Every test runs on a fake socket, so that each frame out is exact; the real server's
// flows are in tests/expand.test.ts.

import { createLiveQueryCollection, eq, IR, inArray, type LoadSubsetOptions, toArray } from '@tanstack/db'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, type FerrobaseCollection, type FerrobaseError, type Row } from '../src/index.ts'
import { coverOf, coveringNode, type NodeMirror } from '../src/expand.ts'
import { registryOf } from '../src/registry.ts'
import type { Condition } from '../src/wire.ts'
import { coreSchema } from '../src/schema.ts'
import { type FakeSocket, fakeSockets, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { nameOf, testId, waitFor } from './helpers.ts'

const NOTES = 'expand/notes'
const AUTHORS = 'expand/authors'
const COMMENTS = 'expand/comments'

interface SubFrame {
    t: 'sub'
    id: string
    collection: string
    where: Condition | null
    expand?: string[]
}

const author = (id: string, name = nameOf(id).toUpperCase(), version = 1): Row => ({ id, name, user: null, _version: version })
const note = (id: string, authorId: string | null, extra: Partial<Row> = {}): Row => ({ id, title: `Note ${nameOf(id)}`, author: authorId, parent: null, _version: 1, ...extra })
const comment = (id: string, noteId: string, authorId: string | null = null): Row => ({ id, note: noteId, author: authorId, body: `body ${nameOf(id)}`, _version: 1 })

const ref = (field: string) => new IR.PropRef([field])
const val = (value: unknown) => new IR.Value(value)
const func = (name: string, ...args: IR.BasicExpression[]) => new IR.Func(name, args)

describe('coverOf', () => {
    it('finds inArray(field, values) and eq(field, value), alone and as a conjunct of a top and; an orderBy alone is allowed', () => {
        const inIds = func('in', ref('id'), val([testId('a1'), testId('a2')]))
        expect(coverOf({ where: inIds })).toEqual({ field: 'id', values: [testId('a1'), testId('a2')] })
        expect(coverOf({ where: func('eq', ref('note'), val(testId('n1'))) })).toEqual({ field: 'note', values: [testId('n1')] })
        expect(coverOf({ where: func('and', func('eq', ref('title'), val('x')), inIds) })).toEqual({ field: 'title', values: ['x'] })
        expect(coverOf({ where: func('and', func('gt', ref('title'), val('x')), inIds) })).toEqual({ field: 'id', values: [testId('a1'), testId('a2')] })
        const orderBy: IR.OrderBy = [{ expression: ref('name'), compareOptions: { direction: 'asc', nulls: 'first', stringSort: 'lexical' } }]
        expect(coverOf({ where: inIds, orderBy })).toEqual({ field: 'id', values: [testId('a1'), testId('a2')] })
        // Core's lazy join loads carry `cursor: false` (fact X1).
        expect(coverOf({ where: inIds, cursor: false } as unknown as LoadSubsetOptions)).toEqual({ field: 'id', values: [testId('a1'), testId('a2')] })
    })

    it('is null for a limit, an offset, a cursor, no where, or a where with no such conjunct', () => {
        const inIds = func('in', ref('id'), val([testId('a1')]))
        expect(coverOf({ where: inIds, limit: 5 })).toBeNull()
        expect(coverOf({ where: inIds, offset: 2 })).toBeNull()
        expect(coverOf({ where: inIds, cursor: { whereFrom: func('gt', ref('id'), val(testId('a0'))), whereCurrent: func('eq', ref('id'), val(testId('a0'))) } })).toBeNull()
        expect(coverOf({})).toBeNull()
        expect(coverOf({ where: func('or', inIds, func('eq', ref('id'), val(testId('a2')))) })).toBeNull()
        expect(coverOf({ where: func('not', inIds) })).toBeNull()
        expect(coverOf({ where: func('in', ref('id'), val(testId('a1'))) })).toBeNull()
        expect(coverOf({ where: func('eq', func('lower', ref('id')), val(testId('a1'))) })).toBeNull()
        expect(coverOf({ where: func('eq', new IR.PropRef(['author', 'id']), val(testId('a1'))) })).toBeNull()
    })
})

describe('coveringNode', () => {
    function node(kind: 'forward' | 'back', field: string, sets: { keys?: string[]; members?: string[]; parents?: string[]; capped?: string[] }, live = true): NodeMirror {
        return {
            path: kind === 'forward' ? field : `x_via_${field}`,
            collection: AUTHORS,
            parent: null,
            link: { kind, field },
            holder: 'h',
            keys: new Map((sets.keys ?? []).map((key) => [key, 1])),
            members: new Set(sets.members),
            parents: new Set(sets.parents),
            capped: new Set(sets.capped),
            live,
            waiting: false,
        }
    }

    it('forward: on id, every value a key of a live node; back: on its field, every value a parent that is not capped', () => {
        const forward = node('forward', 'author', { keys: [testId('a1'), testId('a2')] })
        const back = node('back', 'note', { parents: [testId('n1'), testId('n2')], capped: [testId('n2')] })
        const nodes = new Set([back, forward])
        expect(coveringNode({ field: 'id', values: [testId('a1'), testId('a2')] }, nodes)).toBe(forward)
        expect(coveringNode({ field: 'id', values: [testId('a1'), testId('a3')] }, nodes)).toBeNull()
        expect(coveringNode({ field: 'note', values: [testId('n1')] }, nodes)).toBe(back)
        expect(coveringNode({ field: 'note', values: [testId('n1'), testId('n2')] }, nodes)).toBeNull()
        expect(coveringNode({ field: 'note', values: [testId('n3')] }, nodes)).toBeNull()
        expect(coveringNode({ field: 'author', values: [testId('a1')] }, nodes)).toBeNull()
        expect(coveringNode({ field: 'id', values: [] }, nodes)).toBeNull()
        expect(coveringNode({ field: 'id', values: [null] }, nodes)).toBeNull()
        expect(coveringNode({ field: 'id', values: [1] }, nodes)).toBeNull()
        // A member (a row that the node holds) covers its id too; a value that is neither a key nor a member does not.
        const held = node('forward', 'author', { keys: [testId('a1')], members: [testId('a1'), testId('a5')] })
        expect(coveringNode({ field: 'id', values: [testId('a1'), testId('a5')] }, new Set([held]))).toBe(held)
        expect(coveringNode({ field: 'id', values: [testId('a5'), testId('a6')] }, new Set([held]))).toBeNull()
    })

    it('a node that is not live covers nothing', () => {
        const forward = node('forward', 'author', { keys: [testId('a1')] }, false)
        expect(coveringNode({ field: 'id', values: [testId('a1')] }, new Set([forward]))).toBeNull()
    })
})

describe('covered loads on a fake socket', () => {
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
        const socket = (): FakeSocket => {
            const found = fakes.sockets.at(-1)
            if (!found) throw new Error('no socket')
            return found
        }
        socket().fireOpen()
        socket().receive(ready())
        const authors = createFerrobaseCollection({ connection, package: 'expand', collection: schema.authors })
        const comments = createFerrobaseCollection({ connection, package: 'expand', collection: schema.comments })
        const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
        const all = () => fakes.sockets.flatMap((one) => one.frames())
        const subs = () => all().filter((frame) => frame.t === 'sub') as unknown as SubFrame[]
        const unsubs = () => all().filter((frame) => frame.t === 'unsub').map((frame) => frame.id)
        /** The subscriptions open on the wire now: every sub with no unsub, by id. */
        const open = () => subs().filter((sub) => !unsubs().includes(sub.id))
        const reconnect = async (resumed = true) => {
            const count = fakes.sockets.length
            socket().fireClose()
            await waitFor(() => fakes.sockets.length > count, 'the next socket')
            socket().fireOpen()
            socket().receive(ready(50, 'a'.repeat(32), resumed))
        }
        return { connection, socket, authors, comments, notes, all, subs, unsubs, open, reported, reconnect }
    }

    type Setup = ReturnType<typeof setup>

    /** The next sub that the client sends. */
    async function nextSub(s: Setup, before: number): Promise<SubFrame> {
        await waitFor(() => s.subs().length > before, 'a sub')
        const sub = s.subs()[before]
        if (!sub) throw new Error('no sub')
        return sub
    }

    /** Notes n1 (author a1, comments c1, c2) and n2 (author a2, no comment), expanded by `author` and `comments_via_note`. */
    function snapshot(sub: SubFrame, options: { seq?: number; capped?: string[]; rows?: Row[]; authors?: Row[]; comments?: Row[] } = {}) {
        const expanded = []
        for (const path of sub.expand ?? []) {
            if (path === 'author') expanded.push({ path, collection: AUTHORS, rows: options.authors ?? [author(testId('a1')), author(testId('a2'))] })
            if (path === 'comments_via_note') expanded.push({ path, collection: COMMENTS, rows: options.comments ?? [comment(testId('c1'), testId('n1')), comment(testId('c2'), testId('n1'))], capped: options.capped ?? [] })
        }
        return { t: 'snapshot', sub: sub.id, rows: options.rows ?? [note(testId('n1'), testId('a1')), note(testId('n2'), testId('a2'))], seq: options.seq ?? 3, expanded }
    }

    /** A live query of the notes of `source` with each note's author name (a left join) and its comment ids (an include). */
    function notesWithRelations(s: Setup, source: FerrobaseCollection<typeof schema.notes>) {
        return createLiveQueryCollection((q) =>
            q
                .from({ note: source })
                .join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({
                    id: note.id,
                    name: author?.name,
                    comments: toArray(q.from({ comment: s.comments }).where(({ comment }) => eq(comment.note, note.id))),
                }))
        )
    }

    /** The rows of a query by the name of their test id. */
    function shown(query: { toArray: { id: string; name?: string | undefined; comments: { id: string }[] }[] }) {
        return Object.fromEntries(
            [...query.toArray].sort((a, b) => (a.id < b.id ? -1 : 1)).map((row) => [nameOf(row.id), { name: row.name ?? null, comments: row.comments.map((c) => c.id).sort() }])
        )
    }

    /** A live query of the authors with these ids: its load is `inArray(id, ids)`. */
    function authorsIn(s: Setup, ids: string[]) {
        return createLiveQueryCollection((q) => q.from({ author: s.authors }).where(({ author }) => inArray(author.id, ids)))
    }

    /** The expansion: one live query of the notes through a view with `author` and `comments_via_note`. */
    async function expanded(s: Setup, answer: (sub: SubFrame) => object = (sub) => snapshot(sub)) {
        const before = s.subs().length
        const query = notesWithRelations(s, s.notes.fetchRelations('author', 'comments_via_note'))
        const loaded = query.preload()
        const sub = await nextSub(s, before)
        s.socket().receive(answer(sub))
        await loaded
        await waitFor(() => !s.authors.isLoadingSubset && !s.comments.isLoadingSubset, 'the joined loads')
        return { query, sub }
    }

    it('a join and an include over an expansion send one sub: the forward and the back loads are covered', async () => {
        const s = setup()
        const { query, sub } = await expanded(s)
        expect(sub).toMatchObject({ collection: NOTES, expand: ['author', 'comments_via_note'] })
        expect(s.subs()).toHaveLength(1)
        expect(shown(query)).toEqual({ n1: { name: 'A1', comments: [testId('c1'), testId('c2')] }, n2: { name: 'A2', comments: [] } })
        // A new note with a new author and a comment: the node frames come first, so the new keys are covered.
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note', event: 'insert', row: comment(testId('c3'), testId('n3')) })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'author', event: 'insert', row: author(testId('a3')) })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'insert', row: note(testId('n3'), testId('a3')) })
        s.socket().receive({ t: 'commit', seq: 4 })
        await waitFor(() => shown(query).n3?.name === 'A3', 'n3 with its author')
        expect(shown(query).n3).toEqual({ name: 'A3', comments: [testId('c3')] })
        expect(s.subs()).toHaveLength(1)
        await query.cleanup()
        await waitFor(() => s.unsubs().length === 1, 'the unsub')
        expect(s.open()).toEqual([])
        expect([s.notes.size, s.authors.size, s.comments.size]).toEqual([0, 0, 0])
    })

    it('measure: 50 notes with a left join and an include: 1 sub with expand; 3 subs without; a new note with a new author: 0 more with expand', async () => {
        const fifty = Array.from({ length: 50 }, (_, index) => `${index}`.padStart(2, '0'))
        const rows = fifty.map((id) => note(testId(`n${id}`), testId(`a${id}`)))
        const authors = fifty.map((id) => author(testId(`a${id}`)))
        const comments = fifty.map((id) => comment(testId(`c${id}`), testId(`n${id}`)))

        const withExpand = setup()
        const covered = await expanded(withExpand, (sub) => snapshot(sub, { rows, authors, comments }))
        expect(Object.keys(shown(covered.query))).toHaveLength(50)
        expect(shown(covered.query).n07).toEqual({ name: 'A07', comments: [testId('c07')] })
        expect(withExpand.subs().map((sub) => sub.collection)).toEqual([NOTES])
        withExpand.socket().receive({ t: 'change', sub: covered.sub.id, seq: 4, path: 'author', event: 'insert', row: author(testId('a99')) })
        withExpand.socket().receive({ t: 'change', sub: covered.sub.id, seq: 4, event: 'insert', row: note(testId('n99'), testId('a99')) })
        withExpand.socket().receive({ t: 'commit', seq: 4 })
        await waitFor(() => shown(covered.query).n99?.name === 'A99', 'n99')
        expect(withExpand.subs()).toHaveLength(1)

        const without = setup()
        const query = notesWithRelations(without, without.notes)
        const loaded = query.preload()
        const root = await nextSub(without, 0)
        without.socket().receive({ t: 'snapshot', sub: root.id, rows, seq: 3 })
        await waitFor(() => without.subs().length === 3, 'the join and include subs')
        const [, first, second] = without.subs()
        for (const sub of [first, second]) {
            const answer = sub?.collection === AUTHORS ? authors : comments
            without.socket().receive({ t: 'snapshot', sub: sub?.id, rows: answer, seq: 3 })
        }
        await loaded
        await waitFor(() => shown(query).n07?.name === 'A07', 'the joined rows')
        expect(without.subs().map((sub) => sub.collection).sort()).toEqual([AUTHORS, COMMENTS, NOTES])
        without.socket().receive({ t: 'change', sub: root.id, seq: 4, event: 'insert', row: note(testId('n99'), testId('a99')) })
        without.socket().receive({ t: 'commit', seq: 4 })
        await waitFor(() => without.subs().length === 5, 'the subs of the new keys')
        expect(without.subs().slice(3).map((sub) => [sub.collection, sub.where])).toEqual(
            expect.arrayContaining([
                [AUTHORS, { id: { _in: [testId('a99')] } }],
                [COMMENTS, { note: { _in: [testId('n99')] } }],
            ])
        )
    })

    it('a load with one value that is not a key, or with a capped parent, sends a sub', async () => {
        const s = setup()
        const query = notesWithRelations(s, s.notes.fetchRelations('author', 'comments_via_note'))
        const loaded = query.preload()
        const root = await nextSub(s, 0)
        s.socket().receive(snapshot(root, { capped: [testId('n1')] }))
        // The include's load was not covered (n1 is capped): its own sub. The join's load was covered.
        const capped = await nextSub(s, 1)
        expect(capped).toMatchObject({ collection: COMMENTS, where: { note: { _in: [testId('n1'), testId('n2')] } } })
        s.socket().receive({ t: 'snapshot', sub: capped.id, rows: [comment(testId('c1'), testId('n1')), comment(testId('c2'), testId('n1')), comment(testId('c9'), testId('n1'))], seq: 3 })
        await loaded
        await waitFor(() => shown(query).n1?.comments.length === 3, 'every comment of the capped parent')
        expect(s.subs()).toHaveLength(2)
        const before = s.subs().length
        const other = authorsIn(s, [testId('a1'), testId('zz')])
        void other.preload()
        expect(await nextSub(s, before)).toMatchObject({ collection: AUTHORS, where: { id: { _in: [testId('a1'), testId('zz')] } } })
        await other.cleanup()
    })

    it('a covered inArray of 150 values does not fail; an uncovered one fails with unsupported_expression that names fetchRelations', async () => {
        const ids = Array.from({ length: 150 }, (_, index) => testId(`a${index}`))
        const s = setup()
        await expanded(s, (sub) => snapshot(sub, { rows: ids.map((id, index) => note(testId(`n${index}`), id)), authors: ids.map((id) => author(id)), comments: [] }))
        expect(s.subs()).toHaveLength(1)
        const covered = authorsIn(s, ids)
        await covered.preload()
        expect(covered.size).toBe(150)
        expect(s.subs()).toHaveLength(1)
        const uncovered = authorsIn(s, [...ids, testId('zz')])
        await expect(uncovered.preload()).rejects.toMatchObject({ code: 'unsupported_expression', message: expect.stringContaining('fetchRelations') })
        expect(s.subs()).toHaveLength(1)
    })

    it('a node whose subset has not applied its first snapshot, or has failed, covers nothing', async () => {
        const s = setup()
        const query = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
        const loaded = query.preload()
        const sub = await nextSub(s, 0)
        const early = authorsIn(s, [testId('a1')])
        void early.preload()
        expect(await nextSub(s, 1)).toMatchObject({ collection: AUTHORS })
        s.socket().receive(snapshot(sub))
        await loaded
        s.socket().receive({ t: 'error', code: 'too_many_rows', message: 'a node passed 10000 rows', id: sub.id })
        const late = authorsIn(s, [testId('a2')])
        void late.preload()
        expect(await nextSub(s, 2)).toMatchObject({ collection: AUTHORS, where: { id: { _in: [testId('a2')] } } })
    })

    it('a load through a view with expand paths is never covered: its rows need their own expansion', async () => {
        const s = setup()
        createFerrobaseCollection({ connection: s.connection, collection: coreSchema.users })
        await expanded(s)
        const query = createLiveQueryCollection((q) => q.from({ author: s.authors.fetchRelations('user') }).where(({ author }) => inArray(author.id, [testId('a1')])))
        void query.preload()
        expect(await nextSub(s, 1)).toMatchObject({ collection: AUTHORS, expand: ['user'] })
    })

    it('the covering subscription does not end while a covered load holds it, in both orders of the unloads', async () => {
        for (const order of ['expansion first', 'covered first'] as const) {
            const s = setup()
            const { query, sub } = await expanded(s)
            const covered = authorsIn(s, [testId('a1')])
            await covered.preload()
            expect(covered.toArray.map((row) => row.id)).toEqual([testId('a1')])
            expect(s.subs()).toHaveLength(1)
            const [first, second] = order === 'expansion first' ? [query, covered] : [covered, query]
            await first.cleanup()
            if (order === 'expansion first') {
                // The covered load keeps the expansion live: no unsub, the rows stay and follow the server.
                expect(s.unsubs()).toEqual([])
                s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'author', event: 'update', row: author(testId('a1'), 'Ann', 2) })
                s.socket().receive({ t: 'commit', seq: 4 })
                expect(covered.toArray.map((row) => row.name)).toEqual(['Ann'])
            }
            await second.cleanup()
            await waitFor(() => s.unsubs().length === 1, 'the unsub')
            expect(s.open()).toEqual([])
            expect(s.authors.size).toBe(0)
        }
    })

    it('a parent that leaves the expansion: the covered load is promoted to its own sub, and the old reference goes after its snapshot', async () => {
        const s = setup()
        const { query, sub } = await expanded(s)
        const covered = authorsIn(s, [testId('a1')])
        await covered.preload()
        await query.cleanup()
        expect(s.unsubs()).toEqual([])
        // n1 leaves; it was a1's only parent: the node deletes a1 first, then the root deletes n1.
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note', event: 'delete', id: testId('c1') })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'comments_via_note', event: 'delete', id: testId('c2') })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'author', event: 'delete', id: testId('a1') })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'delete', id: testId('n1') })
        const promoted = s.subs().at(-1)
        expect(promoted).toEqual({ t: 'sub', id: promoted?.id, collection: AUTHORS, where: { id: { _in: [testId('a1')] } } })
        s.socket().receive({ t: 'commit', seq: 4 })
        // The release of a1 by the node: the known gap of a promotion, until the new snapshot applies.
        expect(s.authors.has(testId('a1'))).toBe(false)
        expect(s.unsubs()).toEqual([])
        s.socket().receive({ t: 'snapshot', sub: promoted?.id, rows: [author(testId('a1'))], seq: 4 })
        await waitFor(() => covered.toArray.length === 1, 'a1 again')
        // The old reference was the last demand of the expansion: it ends now.
        await waitFor(() => s.unsubs().length === 1, 'the unsub of the expansion')
        expect(s.unsubs()).toEqual([sub.id])
        expect(covered.toArray.map((row) => row.id)).toEqual([testId('a1')])
        await covered.cleanup()
        await waitFor(() => s.unsubs().length === 2, 'the unsub of the promoted sub')
        expect(s.open()).toEqual([])
    })

    it('a link change: the covered load of the old key is promoted; the join of the new key is covered', async () => {
        const s = setup()
        const { query, sub } = await expanded(s)
        const covered = authorsIn(s, [testId('a2')])
        await covered.preload()
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'author', event: 'insert', row: author(testId('a3')) })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'author', event: 'delete', id: testId('a2') })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'update', row: note(testId('n2'), testId('a3'), { _version: 2 }) })
        s.socket().receive({ t: 'commit', seq: 4 })
        await waitFor(() => shown(query).n2?.name === 'A3', 'n2 with a3')
        expect(s.subs().slice(1).map((one) => [one.collection, one.where])).toEqual([[AUTHORS, { id: { _in: [testId('a2')] } }]])
    })

    it('a parent that becomes capped: a covered back load is promoted to its own sub', async () => {
        const s = setup()
        const { sub } = await expanded(s)
        const covered = createLiveQueryCollection((q) => q.from({ comment: s.comments }).where(({ comment }) => inArray(comment.note, [testId('n1')])))
        await covered.preload()
        expect(s.subs()).toHaveLength(1)
        expect(covered.size).toBe(2)
        s.socket().receive({ t: 'cap', sub: sub.id, seq: 4, path: 'comments_via_note', parent: testId('n1'), capped: true })
        expect(s.subs().at(-1)).toMatchObject({ collection: COMMENTS, where: { note: { _in: [testId('n1')] } } })
        s.socket().receive({ t: 'commit', seq: 4 })
        expect(covered.size).toBe(2)
    })

    it('the covering subscription ends with an error: the covered load is promoted, and the rows stay until its snapshot', async () => {
        const s = setup()
        const { query, sub } = await expanded(s)
        const covered = authorsIn(s, [testId('a1')])
        await covered.preload()
        await query.cleanup()
        s.socket().receive({ t: 'error', code: 'too_many_rows', message: 'a node passed 10000 rows', id: sub.id })
        const promoted = s.subs().at(-1)
        expect(promoted).toMatchObject({ collection: AUTHORS })
        expect(covered.toArray.map((row) => row.id)).toEqual([testId('a1')])
        s.socket().receive({ t: 'snapshot', sub: promoted?.id, rows: [author(testId('a1'), 'Ann', 2)], seq: 9 })
        await waitFor(() => covered.toArray[0]?.name === 'Ann', 'the fresh row')
        // The old reference was the expansion's last: it ends after the promoted snapshot, and its rows leave.
        await waitFor(() => !s.authors.has(testId('a2')), 'a2 to leave with the expansion')
        expect(s.authors.has(testId('a1'))).toBe(true)
        expect(s.notes.health.failureReason).toBeNull()
    })

    it('a promotion that the server refuses: the error goes to the target health, the old rows stay until the unload', async () => {
        const s = setup()
        const { sub } = await expanded(s)
        const covered = authorsIn(s, [testId('a1')])
        await covered.preload()
        s.socket().receive({ t: 'error', code: 'too_many_rows', message: 'too many', id: sub.id })
        // Every covered load of the expansion is promoted: the join's, the include's, and this one.
        expect(s.subs().slice(1).map((sub) => sub.collection).sort()).toEqual([AUTHORS, AUTHORS, COMMENTS])
        const promoted = s.subs().find((sub) => JSON.stringify(sub.where) === JSON.stringify({ id: { _in: [testId('a1')] } }))
        s.socket().receive({ t: 'error', code: 'too_many_subscriptions', message: 'at most 100', id: promoted?.id })
        await waitFor(() => s.authors.health.failureReason !== null, 'the error in the health')
        expect(s.authors.health.failureReason).toMatchObject({ code: 'too_many_subscriptions' })
        expect(covered.toArray.map((row) => row.id)).toEqual([testId('a1')])
        await covered.cleanup()
        await waitFor(() => s.authors.health.failureReason === null, 'the error to clear')
    })

    it('a reconnect keeps a covered load covered: no sub for it, and the store keeps its rows', async () => {
        const s = setup()
        const { query } = await expanded(s)
        await s.reconnect()
        const again = s.subs().at(-1)
        expect(again).toMatchObject({ collection: NOTES, expand: ['author', 'comments_via_note'] })
        s.socket().receive(snapshot(again as SubFrame, { seq: 60 }))
        await waitFor(() => !s.notes.isLoadingSubset, 'the snapshot')
        expect(s.subs().filter((sub) => sub.collection !== NOTES)).toEqual([])
        expect(shown(query)).toEqual({ n1: { name: 'A1', comments: [testId('c1'), testId('c2')] }, n2: { name: 'A2', comments: [] } })
    })

    it('a refetch load that a node covers takes its own reference, which its unload gives back', async () => {
        const s = setup()
        const { query, sub } = await expanded(s)
        const covered = authorsIn(s, [testId('a1')])
        await covered.preload()
        const subscription = covered.subscribeChanges(() => {})
        // A refetch of the same demand (core sends one to repair an ordered prefix): no sub, one more reference.
        const loadOptions = { where: func('in', ref('id'), val([testId('a1')])), refetch: true }
        const sync = (s.authors as unknown as { _sync: { loadSubset(o: LoadSubsetOptions): true | Promise<void>; unloadSubset(o: LoadSubsetOptions): void } })._sync
        expect(sync.loadSubset(loadOptions)).toBe(true)
        expect(s.subs()).toHaveLength(1)
        await query.cleanup()
        await covered.cleanup()
        subscription.unsubscribe()
        expect(s.unsubs()).toEqual([])
        sync.unloadSubset(loadOptions)
        sync.unloadSubset(loadOptions)
        await waitFor(() => s.unsubs().length === 1, 'the unsub')
        expect(s.unsubs()).toEqual([sub.id])
    })

    it('a collection that a second registration replaced (a hot reload) covers no load: its load is a sub into its own store', async () => {
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
        try {
            const s = setup()
            const { sub } = await expanded(s)
            createFerrobaseCollection({ connection: s.connection, package: 'expand', collection: schema.authors })
            // The expansion asks for a fresh snapshot, which files into the new collection.
            expect(s.unsubs()).toEqual([sub.id])
            const again = s.subs().at(-1) as SubFrame
            s.socket().receive(snapshot(again, { seq: 9 }))
            await waitFor(() => !s.notes.isLoadingSubset, 'the fresh snapshot')
            const before = s.subs().length
            // A live query compiled before the reload still reads the old collection: its load is not covered.
            const old = authorsIn(s, [testId('a1')])
            const loaded = old.preload()
            const own = await nextSub(s, before)
            expect(own).toEqual({ t: 'sub', id: own.id, collection: AUTHORS, where: { id: { _in: [testId('a1')] } } })
            s.socket().receive({ t: 'snapshot', sub: own.id, rows: [author(testId('a1'), 'Ann')], seq: 9 })
            await loaded
            expect(old.toArray.map((row) => row.name)).toEqual(['Ann'])
            expect(s.subs()).toHaveLength(before + 1)
        } finally {
            warn.mockRestore()
        }
    })

    it('a covered load of a collection that a hot reload replaces is promoted to a sub into its own store', async () => {
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
        try {
            const s = setup()
            const { sub } = await expanded(s)
            const covered = authorsIn(s, [testId('a1')])
            await covered.preload()
            expect(s.subs()).toHaveLength(1)
            createFerrobaseCollection({ connection: s.connection, package: 'expand', collection: schema.authors })
            // The expansion asks for a fresh snapshot; each covered load of the old collection (this one and the
            // expansion's own join) gets its own sub.
            expect(s.unsubs()).toEqual([sub.id])
            const ids = (frame: SubFrame) => JSON.stringify(frame.where)
            const a1 = JSON.stringify({ id: { _in: [testId('a1')] } })
            const both = JSON.stringify({ id: { _in: [testId('a1'), testId('a2')] } })
            const sent = s.subs().slice(1).map((one) => [one.collection, one.expand ?? null, ids(one)])
            expect(sent).toHaveLength(3)
            expect(sent).toEqual(
                expect.arrayContaining([
                    [AUTHORS, null, a1],
                    [AUTHORS, null, both],
                    [NOTES, ['author', 'comments_via_note'], 'null'],
                ])
            )
            const own = s.subs().find((one) => ids(one) === a1) as SubFrame
            s.socket().receive({ t: 'snapshot', sub: own.id, rows: [author(testId('a1'), 'Ann')], seq: 9 })
            await waitFor(() => covered.toArray[0]?.name === 'Ann', 'the row of its own sub')
            expect(s.subs()).toHaveLength(4)
        } finally {
            warn.mockRestore()
        }
    })

    it('a covered load waits while its covering subscription asks for a fresh snapshot, and stays covered after it: no sub', async () => {
        const s = setup()
        const { sub } = await expanded(s)
        const covered = authorsIn(s, [testId('a1')])
        await covered.preload()
        // A cleanup of the comments collection: the expansion asks for a fresh snapshot (it refreshes).
        await s.comments.cleanup()
        expect(s.unsubs()).toEqual([sub.id])
        expect(s.subs()).toHaveLength(2)
        const again = s.subs().at(-1) as SubFrame
        expect(again).toMatchObject({ collection: NOTES, expand: ['author', 'comments_via_note'] })
        expect(covered.toArray.map((row) => row.id)).toEqual([testId('a1')])
        s.socket().receive(snapshot(again, { seq: 9, authors: [author(testId('a1'), 'Ann'), author(testId('a2'))] }))
        await waitFor(() => covered.toArray[0]?.name === 'Ann', 'the fresh row')
        expect(s.subs()).toHaveLength(2)
        expect(s.unsubs()).toEqual([sub.id])
        expect(s.authors.health.failureReason).toBeNull()
        // The loan still holds the refreshed subscription: it gets the later changes.
        s.socket().receive({ t: 'change', sub: again.id, seq: 10, path: 'author', event: 'update', row: author(testId('a1'), 'Anna', 3) })
        s.socket().receive({ t: 'commit', seq: 10 })
        expect(covered.toArray.map((row) => row.name)).toEqual(['Anna'])
    })

    it('a promotion that failed (more than 100 values) borrows again when a live node covers the load again, and the health clears', async () => {
        const ids = Array.from({ length: 150 }, (_, index) => testId(`a${index}`))
        const s = setup()
        const { sub } = await expanded(s, (frame) => snapshot(frame, { rows: ids.map((id, index) => note(testId(`n${index}`), id)), authors: ids.map((id) => author(id)), comments: [] }))
        const covered = authorsIn(s, ids)
        await covered.preload()
        expect(covered.size).toBe(150)
        // n149 leaves, with a149: the load loses its cover, and its promotion fails before any sub (150 values).
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, path: 'author', event: 'delete', id: testId('a149') })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 4, event: 'delete', id: testId('n149') })
        s.socket().receive({ t: 'commit', seq: 4 })
        await waitFor(() => s.authors.health.failureReason !== null, 'the failed promotion in the health')
        expect(s.authors.health.failureReason).toMatchObject({ code: 'unsupported_expression' })
        // n149 comes back with a149: the node covers the load again.
        s.socket().receive({ t: 'change', sub: sub.id, seq: 5, path: 'author', event: 'insert', row: author(testId('a149')) })
        s.socket().receive({ t: 'change', sub: sub.id, seq: 5, event: 'insert', row: note(testId('n149'), testId('a149')) })
        s.socket().receive({ t: 'commit', seq: 5 })
        await waitFor(() => s.authors.health.failureReason === null, 'the health to clear')
        expect(covered.size).toBe(150)
        expect(s.subs()).toHaveLength(1)
        expect(s.unsubs()).toEqual([])
        // A later loss promotes again from the new loan.
        s.socket().receive({ t: 'change', sub: sub.id, seq: 6, path: 'author', event: 'update', row: author(testId('a0'), 'Zero', 2) })
        s.socket().receive({ t: 'commit', seq: 6 })
        expect(covered.toArray.find((row) => row.id === testId('a0'))?.name).toBe('Zero')
    })

    it('a forward load is covered when every value is a member of a live node, also before the parent row that names it', async () => {
        const s = setup()
        // X expands `author` over every note; Y expands only the comments and joins the authors.
        const x = createLiveQueryCollection((q) => q.from({ note: s.notes.fetchRelations('author') }))
        const xLoaded = x.preload()
        const xSub = await nextSub(s, 0)
        s.socket().receive({ t: 'snapshot', sub: xSub.id, rows: [note(testId('n1'), testId('a1'))], seq: 3, expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }] })
        await xLoaded
        const y = createLiveQueryCollection((q) =>
            q
                .from({ note: s.notes.fetchRelations('comments_via_note') })
                .join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        const yLoaded = y.preload()
        const ySub = await nextSub(s, 1)
        s.socket().receive({ t: 'snapshot', sub: ySub.id, rows: [note(testId('n1'), testId('a1'))], seq: 3, expanded: [{ path: 'comments_via_note', collection: COMMENTS, rows: [], capped: [] }] })
        await yLoaded
        await waitFor(() => y.toArray[0]?.name === 'A1', 'the joined name')
        expect(s.subs()).toHaveLength(2)
        // A new note: X's node frame first, then Y's root frame (before X's), then X's root frame.
        s.socket().receive({ t: 'change', sub: xSub.id, seq: 4, path: 'author', event: 'insert', row: author(testId('a3')) })
        s.socket().receive({ t: 'change', sub: ySub.id, seq: 4, event: 'insert', row: note(testId('n3'), testId('a3')) })
        s.socket().receive({ t: 'change', sub: xSub.id, seq: 4, event: 'insert', row: note(testId('n3'), testId('a3')) })
        s.socket().receive({ t: 'commit', seq: 4 })
        await waitFor(() => y.toArray.find((row) => row.id === testId('n3'))?.name === 'A3', 'n3 with its author')
        expect(s.subs()).toHaveLength(2)
        expect(coveringNode({ field: 'id', values: [testId('a3')] }, registryOf(s.connection).nodesTargeting(AUTHORS))).not.toBeNull()
    })

    it('a join sub opened for an optimistic write is demoted to a loan when the expansion brings the row: unsub, and the row never leaves', async () => {
        const s = setup()
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: s.notes.fetchRelations('author') })
                .join({ author: s.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        const loaded = query.preload()
        const list = await nextSub(s, 0)
        s.socket().receive({ t: 'snapshot', sub: list.id, rows: [note(testId('n1'), testId('a1'))], seq: 3, expanded: [{ path: 'author', collection: AUTHORS, rows: [author(testId('a1'))] }] })
        await loaded
        await waitFor(() => query.toArray[0]?.name === 'A1', 'the joined name')
        const deletes: string[] = []
        const watch = s.authors.subscribeChanges((changes) => {
            for (const change of changes) {
                if (change.type === 'delete') deletes.push(String(change.key))
            }
        })
        // An optimistic note of a new author: the join asks for a9 before the expansion holds it.
        s.notes.insert({ id: testId('n9'), title: 'Note n9', author: testId('a9'), parent: null })
        const join = await nextSub(s, 1)
        expect(join).toEqual({ t: 'sub', id: join.id, collection: AUTHORS, where: { id: { _in: [testId('a9')] } } })
        s.socket().receive({ t: 'snapshot', sub: join.id, rows: [author(testId('a9'))], seq: 3 })
        await waitFor(() => query.toArray.find((row) => row.id === testId('n9'))?.name === 'A9', 'n9 with a9')
        const write = s.all().find((frame) => frame.t === 'write')
        s.socket().receive({ t: 'writeResult', id: write?.id, ok: true, seq: 4 })
        // The server's commit brings a9 through the list's expansion: the join's sub ends, its load is a loan.
        s.socket().receive({ t: 'change', sub: list.id, seq: 4, path: 'author', event: 'insert', row: author(testId('a9')) })
        s.socket().receive({ t: 'change', sub: list.id, seq: 4, event: 'insert', row: note(testId('n9'), testId('a9')) })
        s.socket().receive({ t: 'commit', seq: 4 })
        await waitFor(() => s.unsubs().length === 1, 'the unsub of the join sub')
        expect(s.unsubs()).toEqual([join.id])
        expect(s.subs()).toHaveLength(2)
        expect(s.authors.has(testId('a9'))).toBe(true)
        // Later changes of a9 come through the node.
        s.socket().receive({ t: 'change', sub: list.id, seq: 5, path: 'author', event: 'update', row: author(testId('a9'), 'Nine', 2) })
        s.socket().receive({ t: 'commit', seq: 5 })
        await waitFor(() => query.toArray.find((row) => row.id === testId('n9'))?.name === 'Nine', 'the new name')
        expect(deletes).toEqual([])
        watch.unsubscribe()
        await query.cleanup()
        await waitFor(() => s.unsubs().length === 2, 'the unsub of the list')
        expect(s.open()).toEqual([])
    })

    it('the registry lends only nodes of a live subscription; a cleanup of the target gives every reference back', async () => {
        const s = setup()
        const { query, sub } = await expanded(s)
        const covered = authorsIn(s, [testId('a1')])
        await covered.preload()
        await query.cleanup()
        expect(s.unsubs()).toEqual([])
        await s.authors.cleanup()
        // The reference of the covered load went with the target's sync: the expansion ends.
        await waitFor(() => s.unsubs().includes(sub.id), 'the unsub of the expansion')
        expect([...registryOf(s.connection).nodesTargeting(AUTHORS)]).toEqual([])
        expect(s.reported).toEqual([])
    })
})
