// Aggregates in the client (sync part 2b-1, spec sections 8 and 12): `compileFilter`, the collection that
// `ferrobaseAggregate` makes (on a fake socket: frames in, frames out, the store), and one live flow against
// the real server. Each wait is on a frame, a row or a status, never on a time; the fake clock is for the
// behaviours that are a time (pacing, the garbage collection of a collection).

import {
    createCollection,
    createLiveQueryCollection,
    eq as dbEq,
    MissingDeleteHandlerError,
    MissingInsertHandlerError,
    MissingUpdateHandlerError,
    not as dbNot,
} from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, expectTypeOf, it, vi } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Proxy, startProxy } from '../../e2e/proxy.ts'
import {
    type AggregateGroup,
    type Connection,
    compileFilter,
    connect,
    type Expr,
    ferrobaseAggregate,
    ferrobaseCollection,
    FerrobaseError,
    RATE_RETRY_MS,
    RECONNECT_DELAYS_MS,
} from '../src/index.ts'
import { and, collection, defineSchema, eq, exists, ferrobaseTables, gt, gte, inList, isNull, lt, lte, ne, not, or, text, user } from '../src/schema.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import kinds from './fixtures/kinds/schema.ts'
import { connectAs, note, stderrLines, testId, waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

/** A row without the virtual properties (`$key`, `$origin`, ...) that TanStack DB adds to each row that it gives out. */
function plain(row: object | undefined): object | undefined {
    return row === undefined ? undefined : Object.fromEntries(Object.entries(row).filter(([name]) => !name.startsWith('$')))
}

// The user ids of the fixtures.
const ALICE = testId('alice')
const BOB = testId('bob')
const CAROL = testId('carol')
const DAVE = testId('dave')

const isInvalid = (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_expression'
const isUnsupported = (error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_expression'

describe('compileFilter', () => {
    const compile = (where: Parameters<typeof compileFilter<typeof schema.notes>>[1]): Expr => compileFilter(schema.notes, where)

    it('gives the wire tree of each operator of the builder', () => {
        expect(compile((n) => eq(n.private, false))).toEqual({ eq: [{ field: 'private' }, { value: false }] })
        expect(compile((n) => ne(n.owner, ALICE))).toEqual({ ne: [{ field: 'owner' }, { value: ALICE }] })
        expect(compile((n) => lt(n.title, 'm'))).toEqual({ lt: [{ field: 'title' }, { value: 'm' }] })
        expect(compile((n) => lte(n.title, 'm'))).toEqual({ lte: [{ field: 'title' }, { value: 'm' }] })
        expect(compile((n) => gt(n.title, 'm'))).toEqual({ gt: [{ field: 'title' }, { value: 'm' }] })
        expect(compile((n) => isNull(n.title))).toEqual({ isNull: { field: 'title' } })
        expect(compile((n) => inList(n.owner, [ALICE, BOB]))).toEqual({ in: [{ field: 'owner' }, [{ value: ALICE }, { value: BOB }]] })
        expect(compile((n) => eq(n.id, testId('n1')))).toEqual({ eq: [{ field: 'id' }, { value: testId('n1') }] })
        expect(compile((n) => and(eq(n.private, false), or(eq(n.owner, ALICE), not(ne(n.title, 'x')))))).toEqual({
            and: [
                { eq: [{ field: 'private' }, { value: false }] },
                { or: [{ eq: [{ field: 'owner' }, { value: ALICE }] }, { not: { ne: [{ field: 'title' }, { value: 'x' }] } }] },
            ],
        })
        expect(compile(() => and())).toEqual({ and: [] })
    })

    it('gives a plain tree that survives JSON, and a new tree on each call', () => {
        const where = (n: Parameters<Parameters<typeof compile>[0]>[0]) => eq(n.private, false)
        const first = compile(where)
        expect(JSON.parse(JSON.stringify(first))).toEqual(first)
        expect(compile(where)).not.toBe(first)
    })

    it('refuses user and exists with unsupported_expression, also deep inside and, or and not', () => {
        const refused = [
            (n: Parameters<Parameters<typeof compile>[0]>[0]) => eq(n.owner, user.id),
            (n: Parameters<Parameters<typeof compile>[0]>[0]) => and(eq(n.private, false), not(eq(user.role, 'admin'))),
            (n: Parameters<Parameters<typeof compile>[0]>[0]) => or(eq(n.private, false), eq(n.owner, user.id)),
            () => inList(user.role, ['admin']),
            (n: Parameters<Parameters<typeof compile>[0]>[0]) => exists(ferrobaseTables.users, (u) => eq(u.id, n.owner)),
            (n: Parameters<Parameters<typeof compile>[0]>[0]) => and(not(exists(ferrobaseTables.users, (u) => eq(u.id, n.owner)))),
        ]
        for (const where of refused) {
            expect(() => compile(where)).toThrow(expect.toSatisfy(isUnsupported))
        }
        expect(() => compile((n) => eq(n.owner, user.id))).toThrow(/user/)
        expect(() => compile((n) => exists(ferrobaseTables.users, (u) => eq(u.id, n.owner)))).toThrow(/exists/)
    })

    it('refuses a tree with no JSON form with unsupported_expression, and folds two literals', () => {
        // The builder does not check field names; the JSON form of a filter has none that is not [a-z][a-z0-9_]*.
        const odd = defineSchema({ odd: collection({ fields: { Title: text() } }) })
        expect(() => compileFilter(odd.odd, (row) => eq(row.Title, 'x'))).toThrow(expect.toSatisfy(isUnsupported))
        expect(() => compileFilter(odd.odd, (row) => eq(row.Title, 'x'))).toThrow(/no JSON form \(the tree is not valid\)/)
        // A comparison of two literals folds, by the server's rules: true is an empty and, false an empty or.
        expect(compile((n) => and(eq(n.private, false), eq(1, 1), gt(1, 2)))).toEqual({ and: [{ eq: [{ field: 'private' }, { value: false }] }, { and: [] }, { or: [] }] })
        // A comparison with a null literal is unknown, as the live query's adapter folds it: false at an even number
        // of not, true at an odd number. With a second literal and with a field.
        expect(compile(() => lt(null as never, 1))).toEqual({ or: [] })
        expect(compile(() => gte(null as never, null as never))).toEqual({ or: [] })
        expect(compile((n) => or(eq(n.private, false), gt(n.title, null as never), lte(null as never, n.title)))).toEqual({
            or: [{ eq: [{ field: 'private' }, { value: false }] }, { or: [] }, { or: [] }],
        })
        expect(compile((n) => ne(n.title, null))).toEqual({ or: [] })
        expect(compile((n) => not(ne(n.title, null)))).toEqual({ not: { and: [] } })
        expect(compile((n) => not(or(eq(n.title, 'x'), not(eq(n.owner, null)))))).toEqual({ not: { or: [{ eq: [{ field: 'title' }, { value: 'x' }] }, { not: { or: [] } }] } })
        // isNull is its own node, and a null of a list is dropped.
        expect(compile((n) => isNull(n.title))).toEqual({ isNull: { field: 'title' } })
        expect(compile((n) => not(isNull(n.title)))).toEqual({ not: { isNull: { field: 'title' } } })
        expect(compile((n) => inList(n.title, ['a', null] as never))).toEqual({ in: [{ field: 'title' }, [{ value: 'a' }]] })
    })

    it('refuses what the server refuses, with invalid_expression', () => {
        // An unknown field names the fields of the collection.
        expect(() => compile((n) => eq((n as unknown as { nope: never }).nope, 1))).toThrow(expect.toSatisfy(isInvalid))
        expect(() => compile((n) => eq((n as unknown as { nope: never }).nope, 1))).toThrow(/"nope".*fields: id, title, private, owner/)
        // A json field is not comparable (the types refuse it too).
        expect(() => compileFilter(kinds.things, (t) => eq(t.data as never, 1))).toThrow(expect.toSatisfy(isInvalid))
        expect(() => compileFilter(kinds.things, (t) => eq(t.data as never, 1))).toThrow(/json field "data"/)
        // An ordering operator on a bool, enum or relation field.
        expect(() => compile((n) => lt(n.private as never, 1))).toThrow(expect.toSatisfy(isInvalid))
        expect(() => compile((n) => lt(n.owner as never, 'a'))).toThrow(/relation field "owner"/)
        expect(() => compile((n) => lt(n.owner as never, null as never))).toThrow(/relation field "owner"/)
        // A tree that the builder did not make.
        expect(() => compile(() => ({ eq: [{ field: 'private' }, { value: false }] }) as never)).toThrow(expect.toSatisfy(isInvalid))
        // More than 256 nodes: the server's limit.
        expect(() => compile((n) => and(...Array.from({ length: 130 }, () => eq(n.private, false))))).toThrow(expect.toSatisfy(isInvalid))
        expect(() => compile((n) => and(...Array.from({ length: 85 }, () => eq(n.private, false))))).not.toThrow()
        // A hole that a changed expression puts in a list of the tree is a part that is not an expression.
        const holed = (make: (n: Parameters<Parameters<typeof compile>[0]>[0]) => ReturnType<typeof eq>, list: (expr: unknown) => unknown[]) => () =>
            compile((n) => {
                const expr = make(n)
                delete list(expr)[0]
                return expr
            })
        for (const where of [
            holed((n) => and(eq(n.private, false), eq(n.title, 'a')), (expr) => (expr as { and: unknown[] }).and),
            holed((n) => or(eq(n.private, false), eq(n.title, 'a')), (expr) => (expr as { or: unknown[] }).or),
            holed((n) => inList(n.owner, [ALICE, BOB]), (expr) => (expr as { in: [unknown, unknown[]] }).in[1]),
            holed((n) => eq(n.private, false), (expr) => (expr as { eq: unknown[] }).eq),
        ]) {
            expect(where).toThrow(expect.toSatisfy(isInvalid))
            expect(where).toThrow(/the filter has a part that is not an expression/)
        }
        // 100 literals in an inList are the most; the builder refuses 101.
        expect(compile((n) => inList(n.owner, Array.from({ length: 100 }, (_, index) => testId(`u${index}`))))).toMatchObject({ in: [{ field: 'owner' }, { length: 100 }] })
    })
})

// ---- The collection on a fake socket ----

const SESSION = 'e'.repeat(32)

type Change = { type: string; key: string }

describe('ferrobaseAggregate on a fake socket', () => {
    const connections: Connection[] = []
    let reports: FerrobaseError[] = []

    beforeEach(() => {
        vi.useFakeTimers()
        reports = []
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
        vi.unstubAllGlobals()
    })

    function openFake() {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken(ALICE),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            now: () => Date.now(),
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        return { connection, socket }
    }

    const aggs = (socket: FakeSocket) => socket.frames().filter((frame) => frame.t === 'agg') as unknown as { id: string; where: unknown; groupBy?: string[]; measures: unknown[] }[]
    const unsubs = (socket: FakeSocket) => socket.frames().filter((frame) => frame.t === 'unsub')
    const group = (key: AggregateGroup['key'], values: AggregateGroup['values']): AggregateGroup => ({ key, values })

    /** The collection of "notes by owner" with a count and the last title, and the socket that is ready. */
    function byOwner() {
        const { connection, socket } = openFake()
        const collection = createCollection(
            ferrobaseAggregate({
                connection,
                package: 'notes',
                collection: schema.notes,
                where: (n) => eq(n.private, false),
                groupBy: ['owner'],
                measures: [
                    { fn: 'count', as: 'notes' },
                    { fn: 'max', field: 'title', as: 'last' },
                ],
            })
        )
        // Every batch of changes that a subscriber sees, with the size of the collection at that moment.
        const batches: { changes: Change[]; size: number }[] = []
        collection.subscribeChanges((changes) => batches.push({ changes: changes.map((change) => ({ type: change.type, key: String(change.key) })), size: collection.size }))
        const preloaded = collection.preload()
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        return { connection, socket, collection, batches, preloaded }
    }

    const flush = () => vi.advanceTimersByTimeAsync(0)

    it('sends agg with the compiled filter, the group fields and the measures, and stays loading until the first aggSnapshot', async () => {
        const { socket, collection, preloaded } = byOwner()
        await flush()
        expect(aggs(socket(0))).toEqual([
            {
                t: 'agg',
                id: aggs(socket(0))[0]?.id,
                collection: 'notes/notes',
                where: { private: { _eq: false } },
                groupBy: ['owner'],
                measures: [
                    { fn: 'count', as: 'notes' },
                    { fn: 'max', field: 'title', as: 'last' },
                ],
            },
        ])
        expect(collection.status).toBe('loading')
        expect(collection.isReady()).toBe(false)
        socket(0).receive({ t: 'aggSnapshot', agg: aggs(socket(0))[0]?.id, seq: 4, groups: [group([ALICE], { notes: 3, last: 'c' }), group([BOB], { notes: 1, last: null })] })
        await preloaded
        expect(collection.status).toBe('ready')
        expect(collection.size).toBe(2)
        // A row is its key, its group fields and its measures, with the wire types.
        expect(plain(collection.get(`["${ALICE}"]`))).toEqual({ key: `["${ALICE}"]`, owner: ALICE, notes: 3, last: 'c' })
        expect(plain(collection.get(`["${BOB}"]`))).toEqual({ key: `["${BOB}"]`, owner: BOB, notes: 1, last: null })
    })

    it('an agg that the server stopped goes out again and its load ends well', async () => {
        const { socket, collection, preloaded } = byOwner()
        await flush()
        const first = aggs(socket(0))[0]
        socket(0).receive({ t: 'error', code: 'server_busy', message: 'the server stopped this read; send it again', id: first?.id })
        await flush()
        expect(collection.status).toBe('loading')
        vi.advanceTimersByTime(RATE_RETRY_MS - 1)
        expect(aggs(socket(0))).toHaveLength(1)
        vi.advanceTimersByTime(1)
        const again = aggs(socket(0))[1]
        expect(again?.id).not.toBe(first?.id)
        socket(0).receive({ t: 'aggSnapshot', agg: again?.id, seq: 4, groups: [group([ALICE], { notes: 3, last: 'c' })] })
        await preloaded
        expect(collection.status).toBe('ready')
        expect(plain(collection.get(`["${ALICE}"]`))).toEqual({ key: `["${ALICE}"]`, owner: ALICE, notes: 3, last: 'c' })
        expect(reports).toEqual([])
    })

    it('after six server_busy answers in a row for an agg the app gets the error', async () => {
        const { socket, preloaded } = byOwner()
        const outcome = preloaded.then(
            () => 'resolved',
            (error: FerrobaseError) => error.code
        )
        await flush()
        for (let retry = 0; retry < 5; retry += 1) {
            socket(0).receive({ t: 'error', code: 'server_busy', message: 'stopped', id: aggs(socket(0))[retry]?.id })
            const wait = RATE_RETRY_MS * 2 ** retry
            vi.advanceTimersByTime(wait - 1)
            expect(aggs(socket(0))).toHaveLength(retry + 1)
            vi.advanceTimersByTime(1)
            expect(aggs(socket(0))).toHaveLength(retry + 2)
        }
        socket(0).receive({ t: 'error', code: 'server_busy', message: 'stopped', id: aggs(socket(0))[5]?.id })
        expect(await outcome).toBe('server_busy')
        vi.advanceTimersByTime(RATE_RETRY_MS * 2 ** 6)
        expect(aggs(socket(0))).toHaveLength(6)
    })

    it('a snapshot with no group makes the collection ready with no row', async () => {
        const { socket, collection, preloaded } = byOwner()
        await flush()
        socket(0).receive({ t: 'aggSnapshot', agg: aggs(socket(0))[0]?.id, seq: 4, groups: [] })
        await preloaded
        expect(collection.status).toBe('ready')
        expect(collection.size).toBe(0)
    })

    it('without groupBy the one group has the key "[]"; with two group fields the key holds both values', async () => {
        const { connection, socket } = openFake()
        const total = createCollection(ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, measures: [{ fn: 'count', as: 'all' }] }))
        const grouped = createCollection(
            ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, groupBy: ['owner', 'private'], measures: [{ fn: 'count', as: 'notes' }] })
        )
        const loads = [total.preload(), grouped.preload()]
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        await flush()
        const [one, two] = aggs(socket(0))
        expect(one).not.toHaveProperty('groupBy')
        expect(two?.groupBy).toEqual(['owner', 'private'])
        socket(0).receive({ t: 'aggSnapshot', agg: one?.id, seq: 1, groups: [group([], { all: 5 })] })
        socket(0).receive({ t: 'aggSnapshot', agg: two?.id, seq: 1, groups: [group([ALICE, false], { notes: 2 }), group([ALICE, true], { notes: 1 })] })
        await Promise.all(loads)
        expect(total.toArray.map(plain)).toEqual([{ key: '[]', all: 5 }])
        expect(grouped.toArray.map(plain)).toEqual([
            { key: `["${ALICE}",false]`, owner: ALICE, private: false, notes: 2 },
            { key: `["${ALICE}",true]`, owner: ALICE, private: true, notes: 1 },
        ])
    })

    it('the key is the JSON text of the group values: it keeps a comma in a text, a number, a bool, a text number and null apart', async () => {
        const { connection, socket } = openFake()
        const open = createCollection(ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }] }))
        const pair = createCollection(ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, groupBy: ['owner', 'title'], measures: [{ fn: 'count', as: 'notes' }] }))
        const loads = [open.preload(), pair.preload()]
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        await flush()
        const [one, two] = aggs(socket(0))
        const kinds: AggregateGroup['key'][] = [['a,b'], [1], ['1'], [true], ['true'], [null], ['null'], ['']]
        socket(0).receive({ t: 'aggSnapshot', agg: one?.id, seq: 1, groups: kinds.map((key) => group(key, { notes: 1 })) })
        socket(0).receive({ t: 'aggSnapshot', agg: two?.id, seq: 1, groups: [group(['a', 'b'], { notes: 1 }), group(['a,b', ''], { notes: 1 }), group(['a', 'b,'], { notes: 1 })] })
        await Promise.all(loads)
        expect(open.toArray.map((row) => row.key).sort()).toEqual(['["a,b"]', '[1]', '["1"]', '[true]', '["true"]', '[null]', '["null"]', '[""]'].sort())
        expect(new Set(open.toArray.map((row) => row.key)).size).toBe(kinds.length)
        // The group field keeps its wire value, not the text of the key.
        expect(open.get('[1]')).toMatchObject({ owner: 1 })
        expect(open.get('[null]')).toMatchObject({ owner: null })
        expect(pair.toArray.map((row) => row.key).sort()).toEqual(['["a","b"]', '["a,b",""]', '["a","b,"]'].sort())
    })

    it('aggChange upserts the groups and deletes the keys in one transaction, and a delete of a key that is not held is nothing', async () => {
        const { socket, collection, batches, preloaded } = byOwner()
        await flush()
        const id = aggs(socket(0))[0]?.id
        socket(0).receive({ t: 'aggSnapshot', agg: id, seq: 4, groups: [group([ALICE], { notes: 3, last: 'c' }), group([BOB], { notes: 1, last: 'x' })] })
        await preloaded
        batches.length = 0
        socket(0).receive({ t: 'aggChange', agg: id, seq: 5, upserts: [group([CAROL], { notes: 1, last: 'm' }), group([ALICE], { notes: 4, last: 'd' })], deletes: [[BOB], [testId('zed')]] })
        await flush()
        expect(batches).toHaveLength(1)
        expect([...(batches[0]?.changes ?? [])].sort((a, b) => a.key.localeCompare(b.key))).toEqual([
            { type: 'update', key: `["${ALICE}"]` },
            { type: 'delete', key: `["${BOB}"]` },
            { type: 'insert', key: `["${CAROL}"]` },
        ])
        expect(collection.toArray.map((row) => [row.key, row.notes, row.last])).toEqual([
            [`["${ALICE}"]`, 4, 'd'],
            [`["${CAROL}"]`, 1, 'm'],
        ])
        // An upsert that changes nothing is no change event.
        batches.length = 0
        socket(0).receive({ t: 'aggChange', agg: id, seq: 6, upserts: [group([ALICE], { notes: 4, last: 'd' })], deletes: [] })
        await flush()
        expect(batches).toEqual([])
    })

    it('a reconnect sends agg again, keeps the groups while it is down, and the new aggSnapshot is one transaction with only the real differences and no empty moment', async () => {
        const { socket, collection, batches, preloaded } = byOwner()
        await flush()
        socket(0).receive({
            t: 'aggSnapshot',
            agg: aggs(socket(0))[0]?.id,
            seq: 4,
            groups: [group([ALICE], { notes: 3, last: 'c' }), group([BOB], { notes: 1, last: 'x' }), group([CAROL], { notes: 2, last: 'q' })],
        })
        await preloaded
        expect(collection.size).toBe(3)
        batches.length = 0

        socket(0).fireClose()
        await vi.advanceTimersByTimeAsync(RECONNECT_DELAYS_MS[0] ?? 0)
        // Down: the groups stay, the status stays ready.
        expect(collection.size).toBe(3)
        expect(collection.status).toBe('ready')
        socket(1).fireOpen()
        socket(1).receive(ready(9, SESSION, true))
        await flush()
        const again = aggs(socket(1))
        expect(again).toHaveLength(1)
        expect(again[0]?.id).not.toBe(aggs(socket(0))[0]?.id)
        expect(again[0]).not.toHaveProperty('since')
        // Until the snapshot comes, nothing changed.
        expect(batches).toEqual([])
        expect(collection.size).toBe(3)

        // alice is the same, bob has another count, carol is gone, dave is new.
        socket(1).receive({
            t: 'aggSnapshot',
            agg: again[0]?.id,
            seq: 9,
            groups: [group([ALICE], { notes: 3, last: 'c' }), group([BOB], { notes: 5, last: 'x' }), group([DAVE], { notes: 1, last: 'z' })],
        })
        await flush()
        expect(batches).toHaveLength(1)
        expect([...(batches[0]?.changes ?? [])].sort((a, b) => a.key.localeCompare(b.key))).toEqual([
            { type: 'update', key: `["${BOB}"]` },
            { type: 'delete', key: `["${CAROL}"]` },
            { type: 'insert', key: `["${DAVE}"]` },
        ])
        expect(batches.every((batch) => batch.size > 0)).toBe(true)
        expect(collection.toArray.map((row) => [row.key, row.notes])).toEqual([
            [`["${ALICE}"]`, 3],
            [`["${BOB}"]`, 5],
            [`["${DAVE}"]`, 1],
        ])
        expect(collection.status).toBe('ready')
        expect(reports).toEqual([])
    })

    it('a reconnect with an identical snapshot changes nothing; a new session (resumed false) is the same', async () => {
        const { socket, collection, batches, preloaded } = byOwner()
        await flush()
        const groups = [group([ALICE], { notes: 3, last: 'c' })]
        socket(0).receive({ t: 'aggSnapshot', agg: aggs(socket(0))[0]?.id, seq: 4, groups })
        await preloaded
        batches.length = 0
        socket(0).fireClose()
        await vi.advanceTimersByTimeAsync(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(1).fireOpen()
        socket(1).receive(ready(0, 'f'.repeat(32), false))
        await flush()
        socket(1).receive({ t: 'aggSnapshot', agg: aggs(socket(1))[0]?.id, seq: 0, groups })
        await flush()
        expect(batches).toEqual([])
        expect(collection.size).toBe(1)
    })

    it('insert, update and delete throw the missing-handler errors of TanStack DB', async () => {
        const { socket, collection, preloaded } = byOwner()
        await flush()
        socket(0).receive({ t: 'aggSnapshot', agg: aggs(socket(0))[0]?.id, seq: 4, groups: [group([ALICE], { notes: 3, last: 'c' })] })
        await preloaded
        expect(() => collection.insert({ key: `["${testId('x')}"]`, owner: testId('x'), notes: 1, last: null })).toThrow(MissingInsertHandlerError)
        expect(() =>
            collection.update(`["${ALICE}"]`, (draft) => {
                draft.notes = 9
            })
        ).toThrow(MissingUpdateHandlerError)
        expect(() => collection.delete(`["${ALICE}"]`)).toThrow(MissingDeleteHandlerError)
        expect(collection.get(`["${ALICE}"]`)).toMatchObject({ notes: 3 })
        expect(socket(0).frames().some((frame) => frame.t === 'write')).toBe(false)
    })

    const FIRST_REFUSALS = ['invalid_aggregate', 'too_many_groups', 'aggregate_overflow', 'too_many_aggregates', 'too_many_subscriptions', 'unknown_collection', 'invalid_expression']

    it.each(FIRST_REFUSALS)('a refusal of the first agg (%s) puts the collection in status error with a FerrobaseError that holds the code', async (code) => {
        const { socket, collection, preloaded } = byOwner()
        const rejected = expect(preloaded).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === code)
        await flush()
        socket(0).receive({ t: 'error', code, message: `refused: ${code}`, id: aggs(socket(0))[0]?.id })
        await rejected
        expect(collection.status).toBe('error')
        expect(collection.isReady()).toBe(false)
        // The health holds a copy of the error: its message and its code.
        expect(collection.health.error).toMatchObject({ message: `refused: ${code}`, code })
        // The refusal of the app's own error handler path: no second report of it.
        expect(reports).toEqual([])
    })

    it('an error for a live aggregate goes to health.failureReason; the groups and the status stay; the aggregate is not sent again, also after a reconnect', async () => {
        const { socket, collection, preloaded } = byOwner()
        await flush()
        const id = aggs(socket(0))[0]?.id
        socket(0).receive({ t: 'aggSnapshot', agg: id, seq: 4, groups: [group([ALICE], { notes: 3, last: 'c' })] })
        await preloaded
        socket(0).receive({ t: 'error', code: 'too_many_groups', message: 'more than 1000 groups', id })
        await flush()
        expect(collection.status).toBe('ready')
        expect(collection.health.failureReason).toMatchObject({ message: 'more than 1000 groups', code: 'too_many_groups' })
        expect(collection.toArray).toHaveLength(1)
        // The connection also tells the app (as for a sub that the server ends).
        expect(reports.map((error) => error.code)).toEqual(['too_many_groups'])

        await vi.advanceTimersByTimeAsync(60_000)
        expect(aggs(socket(0))).toHaveLength(1)
        socket(0).fireClose()
        await vi.advanceTimersByTimeAsync(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(1).fireOpen()
        socket(1).receive(ready(9, SESSION, true))
        await flush()
        expect(aggs(socket(1))).toEqual([])
        expect(collection.toArray).toHaveLength(1)
        expect(collection.status).toBe('ready')
        // The server ended it: there is nothing to unsub.
        await collection.cleanup()
        expect(unsubs(socket(1))).toEqual([])
    })

    it('after a live error, cleanup() and then preload() ask for the aggregate again: the groups are current and the failure is clear', async () => {
        const { socket, collection, preloaded } = byOwner()
        await flush()
        const first = aggs(socket(0))[0]?.id
        socket(0).receive({ t: 'aggSnapshot', agg: first, seq: 4, groups: [group([ALICE], { notes: 3, last: 'c' })] })
        await preloaded
        socket(0).receive({ t: 'error', code: 'aggregate_overflow', message: 'sum of "total" is too large', id: first })
        await flush()
        expect(collection.health.failureReason).toMatchObject({ code: 'aggregate_overflow' })

        await collection.cleanup()
        const again = collection.preload()
        await flush()
        const sent = aggs(socket(0))
        expect(sent).toHaveLength(2)
        expect(sent[1]?.id).not.toBe(first)
        socket(0).receive({ t: 'aggSnapshot', agg: sent[1]?.id, seq: 9, groups: [group([BOB], { notes: 1, last: 'x' })] })
        await again
        expect(collection.status).toBe('ready')
        expect(collection.toArray.map(plain)).toEqual([{ key: `["${BOB}"]`, owner: BOB, notes: 1, last: 'x' }])
        expect(collection.health.failureReason).toBeNull()
        // The new aggregate is live: a change applies.
        socket(0).receive({ t: 'aggChange', agg: sent[1]?.id, seq: 10, upserts: [group([BOB], { notes: 2, last: 'y' })], deletes: [] })
        await flush()
        expect(collection.toArray.map(plain)).toEqual([{ key: `["${BOB}"]`, owner: BOB, notes: 2, last: 'y' }])
    })

    it('an aggregate collection on a closed connection fails at once with offline, not loading for ever', async () => {
        const { connection } = openFake()
        connection.close()
        const collection = createCollection(ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, measures: [{ fn: 'count', as: 'all' }] }))
        await expect(collection.preload()).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'offline')
        expect(collection.status).toBe('error')
    })

    it('close() ends an aggregate that waits for its first aggSnapshot with no groups and no error (fix pass 2, F6: it does not wait for ever); a live query of it writes nothing to stderr', async () => {
        const { connection, collection, preloaded } = byOwner()
        const written = stderrLines()
        const view = createLiveQueryCollection((q) => q.from({ group: collection }))
        const viewed = view.preload()
        await flush()
        connection.close()
        await preloaded
        await viewed
        expect({ status: collection.status, size: collection.size, view: view.status }).toEqual({ status: 'ready', size: 0, view: 'ready' })
        expect(written()).toEqual([])
    })

    it('a group that does not fit the aggregate fails the collection before it is ready', async () => {
        const { socket, collection, preloaded } = byOwner()
        const rejected = expect(preloaded).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_message')
        await flush()
        // A group whose key has no value for the group field is not a group of this aggregate.
        const id = aggs(socket(0))[0]?.id
        socket(0).receive({ t: 'aggSnapshot', agg: id, seq: 1, groups: [group([], { notes: 1, last: null })] })
        await rejected
        expect(collection.status).toBe('error')
        expect(collection.size).toBe(0)
        // The aggregate ends on the server too: it holds no place there, and it is not sent again after a reconnect.
        expect(unsubs(socket(0))).toEqual([{ t: 'unsub', id }])
        socket(0).fireClose()
        await vi.advanceTimersByTimeAsync(RECONNECT_DELAYS_MS[0] ?? 0)
        socket(1).fireOpen()
        socket(1).receive(ready(3, SESSION, true))
        await flush()
        expect(aggs(socket(1))).toEqual([])
    })

    it('cleanup sends unsub, clears the groups, and a frame for the old id is dropped', async () => {
        const { socket, collection, batches, preloaded } = byOwner()
        await flush()
        const id = aggs(socket(0))[0]?.id
        socket(0).receive({ t: 'aggSnapshot', agg: id, seq: 4, groups: [group([ALICE], { notes: 3, last: 'c' })] })
        await preloaded
        await collection.cleanup()
        expect(unsubs(socket(0))).toEqual([{ t: 'unsub', id }])
        expect(collection.size).toBe(0)
        batches.length = 0
        socket(0).receive({ t: 'aggChange', agg: id, seq: 5, upserts: [group([BOB], { notes: 1, last: 'x' })], deletes: [] })
        socket(0).receive({ t: 'aggSnapshot', agg: id, seq: 6, groups: [group([BOB], { notes: 1, last: 'x' })] })
        await flush()
        expect(collection.size).toBe(0)
        expect(batches).toEqual([])
        expect(reports).toEqual([])
    })

    it('when the last user goes away and gcTime passes, the server aggregate ends; a new user starts a new aggregate', async () => {
        const { connection, socket } = openFake()
        const collection = createCollection({
            ...ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, measures: [{ fn: 'count', as: 'all' }] }),
            gcTime: 1000,
        })
        const subscription = collection.subscribeChanges(() => {})
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        await flush()
        const first = aggs(socket(0))[0]?.id
        socket(0).receive({ t: 'aggSnapshot', agg: first, seq: 1, groups: [group([], { all: 2 })] })
        await flush()
        expect(collection.size).toBe(1)
        subscription.unsubscribe()
        await vi.advanceTimersByTimeAsync(999)
        expect(unsubs(socket(0))).toEqual([])
        await vi.advanceTimersByTimeAsync(1)
        // The garbage collection then runs the cleanup in an idle callback (a timer when there is no idle callback).
        await vi.advanceTimersByTimeAsync(1000)
        expect(unsubs(socket(0))).toEqual([{ t: 'unsub', id: first }])
        expect(collection.status).toBe('cleaned-up')
        // Used again, it syncs from the start: a new agg with a new id.
        const again = collection.preload()
        await flush()
        const second = aggs(socket(0))[1]?.id
        expect(second).toBeDefined()
        expect(second).not.toBe(first)
        socket(0).receive({ t: 'aggSnapshot', agg: second, seq: 2, groups: [group([], { all: 3 })] })
        await again
        expect(collection.toArray.map(plain)).toEqual([{ key: '[]', all: 3 }])
    })

    it('an aggregate that waits in the send queue when the collection is cleaned up is never sent', async () => {
        const { connection, socket } = openFake()
        const collection = createCollection(ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, measures: [{ fn: 'count', as: 'all' }] }))
        void collection.preload()
        socket(0).fireOpen()
        // A burst of 1 and 4 a second: hello took the token, so the agg waits 250 ms.
        socket(0).receive(ready(0, SESSION, false, { maxFrameBytes: 1_048_576, maxLimit: 1000, maxSnapshotRows: 10_000, maxSubscriptions: 100, writeKeyRetentionSeconds: 1, ratePerSecond: 5, rateBurst: 2 }))
        await flush()
        expect(aggs(socket(0))).toEqual([])
        await collection.cleanup()
        await vi.advanceTimersByTimeAsync(10_000)
        expect(socket(0).frames().map((frame) => frame.t)).toEqual(['hello'])
    })

    it('rows keep the types of the wire: int and real as numbers, bool as boolean, null as null', async () => {
        const { connection, socket } = openFake()
        const collection = createCollection(
            ferrobaseAggregate({
                connection,
                package: 'kinds',
                collection: kinds.things,
                groupBy: ['state'],
                measures: [
                    { fn: 'sum', field: 'count', as: 'total' },
                    { fn: 'avg', field: 'score', as: 'mean' },
                    { fn: 'min', field: 'done', as: 'anyUndone' },
                    { fn: 'max', field: 'due', as: 'latest' },
                ],
            })
        )
        const loaded = collection.preload()
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION))
        await flush()
        socket(0).receive({
            t: 'aggSnapshot',
            agg: aggs(socket(0))[0]?.id,
            seq: 1,
            groups: [group(['draft'], { total: 7, mean: 1.5, anyUndone: false, latest: 1_700_000_000_000 }), group(['done'], { total: null, mean: null, anyUndone: null, latest: null })],
        })
        await loaded
        expect(plain(collection.get('["draft"]'))).toEqual({ key: '["draft"]', state: 'draft', total: 7, mean: 1.5, anyUndone: false, latest: 1_700_000_000_000 })
        expect(plain(collection.get('["done"]'))).toEqual({ key: '["done"]', state: 'done', total: null, mean: null, anyUndone: null, latest: null })
        expectTypeOf(collection.toArray[0]?.total).toEqualTypeOf<number | null | undefined>()
    })

    it('a refresh on a connection that stops for good with invalid_url is reported once, by the connection', async () => {
        const fakes = fakeSockets()
        let made = 0
        // The default factory: the first socket opens, and `WebSocket` refuses the URL at the reconnect.
        vi.stubGlobal(
            'WebSocket',
            class {
                constructor(url: string) {
                    made += 1
                    if (made > 1) throw new DOMException('refused', 'SecurityError')
                    return fakes.factory(url)
                }
            }
        )
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken(ALICE), random: () => 0.5, onProtocolError: (error) => reports.push(error) })
        connections.push(connection)
        let handlers: Parameters<Connection['aggregate']>[2] | undefined
        const watched = {
            aggregate: (...args: Parameters<Connection['aggregate']>) => {
                handlers = args[2]
                return connection.aggregate(...args)
            },
        } as unknown as Connection
        const config = ferrobaseAggregate({ connection: watched, package: 'notes', collection: schema.notes, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }] })
        let refuse = false
        const params = {
            begin: () => {},
            write: () => {
                if (refuse) throw new Error('store refused')
            },
            commit: () => true,
            markReady: () => {},
            reportError: (error: FerrobaseError) => reports.push(error),
            reportHealthy: () => {},
            fail: (error: FerrobaseError) => reports.push(error),
            truncate: () => {},
            invalidateLoadedSubsets: () => {},
        }
        config.sync.sync(params as unknown as Parameters<typeof config.sync.sync>[0])
        const [socket] = fakes.sockets
        if (socket === undefined) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(ready())
        handlers?.onSnapshot([group(['alice'], { notes: 1 })])
        refuse = true
        expect(() => handlers?.onChange([group(['bob'], { notes: 1 })], [])).toThrow('store refused')
        socket.fireClose(1006)
        await vi.advanceTimersByTimeAsync(Math.max(...RECONNECT_DELAYS_MS) * 2)
        expect(made).toBe(2)
        expect(reports.map((error) => error.code)).toEqual(['invalid_url'])
    })
})

// ---- The writes to the store ----

describe('ferrobaseAggregate store writes', () => {
    /** The options' sync run by hand, with a connection that gives the handlers and a store that records its calls. */
    function start() {
        let handlers: Parameters<Connection['aggregate']>[2] | undefined
        let ended = 0
        let started = 0
        const connection = {
            aggregate: (_collection: string, _query: unknown, given: Parameters<Connection['aggregate']>[2]) => {
                handlers = given
                started += 1
                return () => {
                    ended += 1
                }
            },
        } as unknown as Connection
        const config = ferrobaseAggregate({
            connection,
            package: 'notes',
            collection: schema.notes,
            groupBy: ['owner'],
            measures: [{ fn: 'count', as: 'notes' }],
        })
        const calls: string[] = []
        let failure: unknown = null
        let reported: unknown = null
        let thrown = false
        let throwOnce = false
        const params = {
            begin: () => calls.push('begin'),
            write: (message: { type: string; key?: string; value?: { key: string } }) => {
                if (thrown) throw new Error('store refused')
                if (throwOnce) {
                    throwOnce = false
                    throw new Error('store refused once')
                }
                calls.push(`${message.type} ${message.key ?? message.value?.key}`)
            },
            commit: () => {
                calls.push('commit')
                return true
            },
            markReady: () => calls.push('ready'),
            reportError: (error: unknown) => {
                reported = error
                calls.push('reportError')
            },
            reportHealthy: () => {},
            fail: (error: unknown) => {
                failure = error
                calls.push('fail')
            },
            truncate: () => {},
            invalidateLoadedSubsets: () => {},
        }
        const run = config.sync.sync(params as unknown as Parameters<typeof config.sync.sync>[0])
        const cleanup = (): void => {
            if (typeof run === 'function') {
                run()
            } else {
                run?.cleanup?.()
            }
        }
        const given = () => {
            if (!handlers) throw new Error('the aggregate was not started')
            return handlers
        }
        return {
            given,
            calls,
            cleanup,
            failure: () => failure,
            reported: () => reported,
            refuseWrites: () => (thrown = true),
            refuseOnce: () => (throwOnce = true),
            ended: () => ended,
            started: () => started,
        }
    }

    // The group of the user named `owner`: its key is `testId(owner)`.
    const group = (owner: string, notes: number): AggregateGroup => ({ key: [testId(owner)], values: { notes } })

    it('the first snapshot is one transaction, and the collection is ready after its commit', () => {
        const { given, calls } = start()
        given().onSnapshot([group('alice', 1), group('bob', 2)])
        expect(calls).toEqual(['begin', `insert ["${ALICE}"]`, `insert ["${BOB}"]`, 'commit', 'ready'])
    })

    it('an empty first snapshot makes the collection ready with no transaction', () => {
        const { given, calls } = start()
        given().onSnapshot([])
        expect(calls).toEqual(['ready'])
    })

    it('a later snapshot is one transaction with the deletes, the updates and the inserts, and nothing for an unchanged group; an identical one writes nothing', () => {
        const { given, calls } = start()
        given().onSnapshot([group('alice', 1), group('bob', 2), group('carol', 3)])
        calls.length = 0
        given().onSnapshot([group('alice', 1), group('bob', 5), group('dave', 1)])
        expect(calls).toEqual(['begin', `delete ["${CAROL}"]`, `update ["${BOB}"]`, `insert ["${DAVE}"]`, 'commit'])
        calls.length = 0
        given().onSnapshot([group('alice', 1), group('bob', 5), group('dave', 1)])
        expect(calls).toEqual([])
    })

    it('a change writes only the groups that it names', () => {
        const { given, calls } = start()
        given().onSnapshot([group('alice', 1), group('bob', 2)])
        calls.length = 0
        given().onChange([group('bob', 2), group('carol', 1)], [[ALICE], [testId('nobody')]])
        expect(calls).toEqual(['begin', `delete ["${ALICE}"]`, `insert ["${CAROL}"]`, 'commit'])
    })

    it('a store that throws leaves the held groups as they were, so the next frame writes them again', () => {
        const { given, calls, refuseWrites } = start()
        given().onSnapshot([group('alice', 1)])
        calls.length = 0
        refuseWrites()
        expect(() => given().onChange([group('bob', 1)], [])).toThrow('store refused')
        // The transaction is dropped, not left open.
        expect(calls).toEqual(['begin', 'commit'])
    })

    it('the first snapshot that the store refuses fails the collection; no ready, and no later frame is written', () => {
        const { given, calls, refuseWrites, failure } = start()
        refuseWrites()
        given().onSnapshot([group('alice', 1)])
        expect(calls).toEqual(['begin', 'commit', 'fail'])
        expect(failure()).toMatchObject({ code: 'handler_failed', message: expect.stringContaining('store refused') })
        given().onChange([group('bob', 1)], [])
        given().onSnapshot([group('bob', 1)])
        expect(calls).toEqual(['begin', 'commit', 'fail'])
    })

    it('a group field or a measure named key throws invalid_aggregate before anything is sent (a caller can defeat the types)', () => {
        let started = 0
        const connection = {
            aggregate: () => {
                started += 1
                return () => {}
            },
        } as unknown as Connection
        const isKeyRefusal = (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_aggregate' && /"key"/.test(error.message)
        expect(() =>
            ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, groupBy: ['key'] as unknown as ['owner'], measures: [{ fn: 'count', as: 'n' }] })
        ).toThrow(expect.toSatisfy(isKeyRefusal))
        expect(() =>
            ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, measures: [{ fn: 'count', as: 'key' as string }] as never })
        ).toThrow(expect.toSatisfy(isKeyRefusal))
        expect(started).toBe(0)
    })

    it('a store write that fails once after ready asks for a fresh snapshot: the old aggregate ends, a new one starts, and its snapshot is applied', () => {
        const { given, calls, refuseOnce, ended, started, reported } = start()
        given().onSnapshot([group('alice', 1), group('bob', 2)])
        calls.length = 0
        refuseOnce()
        // The error goes to the connection, which reports it once (handler_failed).
        expect(() => given().onChange([group('carol', 1)], [[ALICE]])).toThrow('store refused once')
        expect([ended(), started()]).toEqual([1, 2])
        // The server's base had alice gone and carol in; the store has neither change. The fresh snapshot brings it there.
        given().onSnapshot([group('bob', 2), group('carol', 1)])
        expect(calls).toEqual(['begin', 'commit', 'begin', `delete ["${ALICE}"]`, `insert ["${CAROL}"]`, 'commit'])
        expect(reported()).toBeNull()
        // The new aggregate is live: a change applies on the fresh base.
        calls.length = 0
        given().onChange([group('bob', 3)], [])
        expect(calls).toEqual(['begin', `update ["${BOB}"]`, 'commit'])
        expect([ended(), started()]).toEqual([1, 2])
    })

    it('when the fresh snapshot fails too, the aggregate stops: the error goes to health once and nothing is asked again', () => {
        const { given, calls, refuseWrites, ended, started, reported } = start()
        given().onSnapshot([group('alice', 1)])
        refuseWrites()
        expect(() => given().onChange([group('bob', 1)], [])).toThrow('store refused')
        expect([ended(), started()]).toEqual([1, 2])
        calls.length = 0
        given().onSnapshot([group('bob', 1)])
        expect(calls).toEqual(['begin', 'commit', 'reportError'])
        expect(reported()).toMatchObject({ code: 'handler_failed', message: expect.stringContaining('store refused') })
        expect([ended(), started()]).toEqual([2, 2])
        given().onChange([group('carol', 1)], [])
        expect(calls).toEqual(['begin', 'commit', 'reportError'])
    })

    it('a refresh on a connection that is closed for good is reported once, not twice', async () => {
        const reports: unknown[] = []
        let handlers: Parameters<Connection['aggregate']>[2] | undefined
        let calls = 0
        const connection = {
            aggregate: (_collection: string, _query: unknown, given: Parameters<Connection['aggregate']>[2]) => {
                calls += 1
                handlers = given
                // The refresh: the connection is closed for good and fails the new aggregate at once, after the call
                // returns (as the real connection does: it never calls a handler inside a call of the caller).
                if (calls > 1) queueMicrotask(() => given.onError?.(new FerrobaseError('offline', 'The connection is closed')))
                return () => {}
            },
        } as unknown as Connection
        const config = ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }] })
        let refuse = false
        const params = {
            begin: () => {},
            write: () => {
                if (refuse) throw new Error('store refused')
            },
            commit: () => true,
            markReady: () => {},
            reportError: (error: unknown) => reports.push(error),
            reportHealthy: () => {},
            fail: (error: unknown) => reports.push(error),
            truncate: () => {},
            invalidateLoadedSubsets: () => {},
        }
        config.sync.sync(params as unknown as Parameters<typeof config.sync.sync>[0])
        handlers?.onSnapshot([{ key: [ALICE], values: { notes: 1 } }])
        refuse = true
        // What the handler throws, the connection reports; count it as a report too.
        try {
            handlers?.onChange([{ key: [BOB], values: { notes: 1 } }], [])
        } catch (error) {
            reports.push(error)
        }
        await Promise.resolve()
        expect(calls).toBe(2)
        // The store's refusal is the one report (the connection reports what the handler threw); the refused refresh
        // only ends the aggregate.
        expect(reports).toHaveLength(1)
        expect(reports[0]).toMatchObject({ message: 'store refused' })
    })

    it('a refresh that the server refuses (too_many_subscriptions) stops the aggregate with the error in its health: one report (final review M1)', () => {
        const { given, refuseOnce, ended, started, reported, calls } = start()
        given().onSnapshot([group('alice', 1)])
        refuseOnce()
        expect(() => given().onChange([group('bob', 1)], [])).toThrow('store refused once')
        expect([ended(), started()]).toEqual([1, 2])
        given().onError?.(new FerrobaseError('too_many_subscriptions', 'too many'))
        expect(reported()).toMatchObject({ code: 'too_many_subscriptions' })
        expect(calls.filter((call) => call === 'reportError')).toEqual(['reportError'])
        // The aggregate is over: a later frame writes nothing, and nothing is asked again.
        calls.length = 0
        given().onChange([group('carol', 1)], [])
        expect(calls).toEqual([])
        expect(started()).toBe(2)
    })

    it('cleanup ends the aggregate once', () => {
        const { cleanup, ended } = start()
        cleanup()
        expect(ended()).toBe(1)
    })
})

// ---- The collection against the real server ----

describe('ferrobaseAggregate against the real server', () => {
    let server: TestServer
    let proxy: Proxy | null = null
    const connections: Connection[] = []
    let reports: FerrobaseError[] = []

    beforeEach(async () => {
        reports = []
        // An interval of 0: a dirty aggregate runs at once, so each wait below is a wait for a row.
        server = await startServer({ aggregateIntervalMs: 0 })
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await proxy?.close()
        proxy = null
        // Only the test that expects the end of a live aggregate leaves a report, and it empties the list.
        expect(reports).toEqual([])
        await server.stop()
    })

    // A connection of the user named `name`: its user id is `testId(name)`.
    function open(name: string, url = server.wsUrl, factory?: (url: string) => WebSocket): Connection {
        const connection = connectAs(server, testId(name), { url, webSocketFactory: factory, onProtocolError: (error) => reports.push(error) })
        connections.push(connection)
        return connection
    }

    // An insert of the note named `name` of the user named `owner` (see `note`).
    const insertNote = (name: string, owner: string, extra: Record<string, boolean | string> = {}) =>
        [{ op: 'insert' as const, collection: 'notes/notes', row: note(name, owner, extra) }]

    it('shows the count of public notes and follows the writes of another connection: an insert, a change of the filter, a delete', async () => {
        const alice = open('alice')
        const bob = open('bob')
        const publicCount = createCollection(
            ferrobaseAggregate({ connection: alice, package: 'notes', collection: schema.notes, where: (n) => eq(n.private, false), measures: [{ fn: 'count', as: 'notes' }] })
        )
        await publicCount.preload()
        expect(publicCount.toArray.map(plain)).toEqual([{ key: '[]', notes: 0 }])
        const notes = () => publicCount.get('[]')?.notes

        await bob.write(insertNote('n1', 'bob'))
        await waitFor(() => notes() === 1, 'the count to be 1')
        await bob.write(insertNote('n2', 'bob', { private: true }))
        await bob.write(insertNote('n3', 'bob'))
        await waitFor(() => notes() === 2, 'the count to be 2')
        await bob.write([{ op: 'update', collection: 'notes/notes', id: testId('n1'), set: { private: true } }])
        await waitFor(() => notes() === 1, 'the count to go back to 1')
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n3') }])
        await waitFor(() => notes() === 0, 'the count to go back to 0')
        expect(publicCount.size).toBe(1)
    })

    it('a where with a comparison of two literals folds: true counts the rows of the other condition, false counts none', async () => {
        const alice = open('alice')
        await alice.write([...insertNote('n1', 'alice'), ...insertNote('n2', 'alice', { private: true }), ...insertNote('n3', 'alice')])
        const counted = (where: Parameters<typeof compileFilter<typeof schema.notes>>[1]) =>
            createCollection(ferrobaseAggregate({ connection: alice, package: 'notes', collection: schema.notes, where, measures: [{ fn: 'count', as: 'notes' }] }))
        const withTrue = counted((n) => and(eq(n.private, false), eq(true, true)))
        const withFalse = counted((n) => and(eq(n.private, false), eq(true, false)))
        await withTrue.preload()
        await withFalse.preload()
        expect(withTrue.toArray.map(plain)).toEqual([{ key: '[]', notes: 2 }])
        expect(withFalse.toArray.map(plain)).toEqual([{ key: '[]', notes: 0 }])
    })

    // Spec 9.8: the count of a filter with `not` over rows where the field is null equals the length of the live
    // query's result. A comparison with null is unknown, and `not` of unknown is unknown: the row is not counted.
    it('the count of not(eq(value, x)) over rows with null equals the rows of the same live query', async () => {
        const alice = open('alice')
        const rows = [
            { id: testId('w1'), user: 'ann', value: 'x' },
            { id: testId('w2'), user: 'ann', value: null },
            { id: testId('w3'), user: null, value: 'x' },
            { id: testId('w4'), user: null, value: null },
            { id: testId('w5'), user: 'bea', value: 'y' },
            { id: testId('w6'), user: 'cat', value: '' },
        ]
        await alice.write(rows.map((row) => ({ op: 'insert' as const, collection: 'kinds/words', row })))
        const counted = createCollection(
            ferrobaseAggregate({ connection: alice, package: 'kinds', collection: kinds.words, where: (word) => not(eq(word.value, 'x')), measures: [{ fn: 'count', as: 'words' }] })
        )
        const words = createCollection(ferrobaseCollection({ connection: alice, package: 'kinds', collection: kinds.words }))
        const view = createLiveQueryCollection((q) => q.from({ word: words }).where(({ word }) => dbNot(dbEq(word.value, 'x'))))
        await counted.preload()
        await view.preload()
        expect(view.toArray.length).toBe(2)
        expect(counted.toArray.map(plain)).toEqual([{ key: '[]', words: view.toArray.length }])
    })

    it('groups by owner with a count and the last title: a group appears, changes, and leaves with its last row', async () => {
        const alice = open('alice')
        const bob = open('bob')
        const byOwner = createCollection(
            ferrobaseAggregate({
                connection: alice,
                package: 'notes',
                collection: schema.notes,
                groupBy: ['owner'],
                measures: [
                    { fn: 'count', as: 'notes' },
                    { fn: 'max', field: 'title', as: 'last' },
                ],
            })
        )
        await byOwner.preload()
        expect(byOwner.size).toBe(0)
        await bob.write([...insertNote('n1', 'bob', { title: 'b' }), ...insertNote('n2', 'bob', { title: 'd' })])
        await waitFor(() => byOwner.get(`["${BOB}"]`)?.notes === 2, 'the group of bob')
        expect(plain(byOwner.get(`["${BOB}"]`))).toEqual({ key: `["${BOB}"]`, owner: BOB, notes: 2, last: 'd' })
        await alice.write(insertNote('a1', 'alice', { title: 'a' }))
        await waitFor(() => byOwner.size === 2, 'the group of alice')
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n2') }])
        await waitFor(() => byOwner.get(`["${BOB}"]`)?.last === 'b', 'the last title of bob to fall back')
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n1') }])
        await waitFor(() => byOwner.size === 1, 'the group of bob to leave')
        expect(byOwner.toArray.map((row) => row.key)).toEqual([`["${ALICE}"]`])
        // An insert into an aggregate collection throws.
        expect(() => byOwner.insert({ key: `["${testId('x')}"]`, owner: testId('x'), notes: 1, last: null })).toThrow(MissingInsertHandlerError)
    })

    it('the server refuses what the types cannot see: a sum of text is invalid_aggregate, and a field with a read rule too', async () => {
        const alice = open('alice')
        const sumOfText = createCollection(
            ferrobaseAggregate({ connection: alice, package: 'notes', collection: schema.notes, measures: [{ fn: 'sum', field: 'title' as never, as: 'bad' }] })
        )
        await expect(sumOfText.preload()).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_aggregate')
        expect(sumOfText.status).toBe('error')

        const hidden = createCollection(
            ferrobaseAggregate({ connection: alice, package: 'kinds', collection: kinds.cards, groupBy: ['note' as never], measures: [{ fn: 'count', as: 'cards' }] })
        )
        await expect(hidden.preload()).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_aggregate' && error.message.includes('"note"'))

        const unknown = createCollection(ferrobaseAggregate({ connection: alice, package: 'nope', collection: schema.notes, measures: [{ fn: 'count', as: 'n' }] }))
        await expect(unknown.preload()).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unknown_collection')
    })

    it('a live aggregate that overflows ends with health.failureReason; its groups stay and its status stays ready', async () => {
        const alice = open('alice')
        const sum = createCollection(
            ferrobaseAggregate({ connection: alice, package: 'kinds', collection: kinds.things, measures: [{ fn: 'sum', field: 'count', as: 'total' }] })
        )
        const half = 2 ** 52
        await alice.write([{ op: 'insert', collection: 'kinds/things', row: { id: testId('t1'), title: 'a', owner: ALICE, count: half } }])
        await sum.preload()
        expect(sum.get('[]')?.total).toBe(half)
        await alice.write([{ op: 'insert', collection: 'kinds/things', row: { id: testId('t2'), title: 'b', owner: ALICE, count: half } }])
        await waitFor(() => sum.health.failureReason !== null, 'the failure of the aggregate')
        expect(sum.health.failureReason).toMatchObject({ code: 'aggregate_overflow' })
        expect(sum.status).toBe('ready')
        expect(sum.get('[]')?.total).toBe(half)
        // The connection tells the app too, as for a subscription that the server ends.
        expect(reports.map((error) => error.code)).toEqual(['aggregate_overflow'])
        reports = []
    })

    it('a collection that is cleaned up frees its place on the server: 16 are the most, and a cleaned-up one makes room', async () => {
        const alice = open('alice')
        const make = () => createCollection(ferrobaseAggregate({ connection: alice, package: 'notes', collection: schema.notes, measures: [{ fn: 'count', as: 'all' }] }))
        const held = Array.from({ length: 16 }, make)
        await Promise.all(held.map((collection) => collection.preload()))
        const refused = make()
        await expect(refused.preload()).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'too_many_aggregates')
        await held[0]?.cleanup()
        const accepted = make()
        await accepted.preload()
        expect(accepted.status).toBe('ready')
        expect(accepted.get('[]')?.all).toBe(0)
    })

    it('after a cut and a gap with writes, the aggregate sends agg again with no since, shows the new groups, and no held group is ever absent', async () => {
        proxy = await startProxy(Number(new URL(server.url).port))
        const sent: { t: string; id?: string; since?: number }[][] = []
        const recording = (url: string): WebSocket => {
            const socket = new WebSocket(url)
            const frames: { t: string; id?: string; since?: number }[] = []
            sent.push(frames)
            const send = socket.send.bind(socket)
            socket.send = (data) => {
                if (typeof data === 'string') frames.push(JSON.parse(data) as { t: string; id?: string; since?: number })
                send(data)
            }
            return socket
        }
        const bob = open('bob')
        await bob.write([...insertNote('n1', 'bob'), ...insertNote('n2', 'bob'), ...insertNote('n3', 'bob')])
        const alice = open('alice', `ws://127.0.0.1:${proxy.port}/ws`, recording)
        const byOwner = createCollection(ferrobaseAggregate({ connection: alice, package: 'notes', collection: schema.notes, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }] }))
        await byOwner.preload()
        expect(byOwner.get(`["${BOB}"]`)?.notes).toBe(3)
        const sizes: number[] = []
        byOwner.subscribeChanges(() => sizes.push(byOwner.size))

        proxy.hold()
        proxy.cut()
        await waitFor(() => alice.status() !== 'open', 'alice to lose her socket')
        // The groups stay while the socket is down.
        expect(byOwner.size).toBe(1)
        await bob.write([{ op: 'delete', collection: 'notes/notes', id: testId('n1') }, ...insertNote('n4', 'bob')])
        await bob.write(insertNote('n5', 'bob'))
        await open('alice').write(insertNote('a1', 'alice'))
        proxy.release()

        await waitFor(() => byOwner.get(`["${BOB}"]`)?.notes === 4 && byOwner.get(`["${ALICE}"]`)?.notes === 1, 'the groups after the reconnect')
        expect(sent).toHaveLength(2)
        const again = sent[1]?.filter((frame) => frame.t === 'agg')
        expect(again).toHaveLength(1)
        expect(again?.[0]).not.toHaveProperty('since')
        expect(again?.[0]?.id).not.toBe(sent[0]?.find((frame) => frame.t === 'agg')?.id)
        // The group of bob was never absent.
        expect(sizes.every((size) => size >= 1)).toBe(true)
        // The same as a fresh client shows.
        const fresh = createCollection(ferrobaseAggregate({ connection: open('alice'), package: 'notes', collection: schema.notes, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }] }))
        await fresh.preload()
        expect(byOwner.toArray.map(plain)).toEqual(fresh.toArray.map(plain))
    })
})
