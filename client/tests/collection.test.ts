import { and, BasicIndex, createCollection, createLiveQueryCollection, eq, gt, gte, IR, inArray, isNull, type LoadSubsetOptions, localOnlyCollectionOptions, lt, lte, not, or, upper } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, expectTypeOf, it, vi } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import {
    type Connection,
    connect,
    type Expr,
    ferrobaseCollection,
    FerrobaseError,
    type FerrobaseRow,
    type Row,
    tieOf as tieOfCollection,
    translateLoad as translateLoadOf,
    translateWhere as translateWhereOf,
    type WriteOp,
} from '../src/index.ts'
import { holds } from '../src/collection.ts'
import type { Scalar } from '../src/protocol.ts'
import { collection, type CompiledCollection, defineSchema, ferrobaseSchema, type InferInsert, json, text } from '../src/schema.ts'
import type { Condition } from '../src/wire.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import kinds from './fixtures/kinds/schema.ts'
import { connectAs, mounted, testId, waitFor } from './helpers.ts'
import { buildWordWhere, random } from './null-trees.ts'
import { Gate } from './sockets.ts'
import { startServer, type TestServer } from './server.ts'

type Note = InferInsert<typeof schema.notes>

// The translations read the kind of each field from a schema: the notes of the example (`title` and `owner` are text,
// `private` a boolean), unless a test names another collection.
const translateWhere = (where: IR.BasicExpression | undefined, definition: CompiledCollection = schema.notes.compiled) => translateWhereOf(where, definition)
const translateLoad = (options: LoadSubsetOptions) => translateLoadOf(options, schema.notes.compiled)
const tieOf = (options: LoadSubsetOptions) => tieOfCollection(options, schema.notes.compiled)

describe('ferrobaseCollection', () => {
    let server: TestServer
    const connections: Connection[] = []
    const subscribed: { collection: string; where: Expr | null }[] = []
    // The writes that reached the connection, so that a test can tell a refusal of the client from one of the server.
    const written: WriteOp[][] = []

    // A connection of the user named `name`: its user id is `testId(name)`.
    function connectionFor(name: string, gate?: Gate): Connection {
        const real = connectAs(server, testId(name), { webSocketFactory: gate?.factory })
        connections.push(real)
        return {
            ...real,
            subscribe(collection, query, handlers) {
                subscribed.push({ collection, where: query.where })
                return real.subscribe(collection, query, handlers)
            },
            write: (ops, options) => {
                written.push(ops)
                return real.write(ops, options)
            },
            status: () => real.status(),
            close: () => real.close(),
        }
    }

    function notesFor(user: string, gate?: Gate) {
        return createCollection(ferrobaseCollection({ connection: connectionFor(user, gate), package: 'notes', collection: schema.notes }))
    }

    function thingsFor(user: string) {
        return createCollection(ferrobaseCollection({ connection: connectionFor(user), package: 'kinds', collection: kinds.things }))
    }

    function cardsFor(user: string) {
        return createCollection(ferrobaseCollection({ connection: connectionFor(user), package: 'kinds', collection: kinds.cards }))
    }

    function everything(notes: ReturnType<typeof notesFor>) {
        return createLiveQueryCollection((q) => q.from({ note: notes }))
    }

    // The note named `name` of the user named `owner`: its id is `testId(name)` and its owner `testId(owner)`.
    function newNote(name: string, owner: string, title = `Note ${name}`): Note {
        return { id: testId(name), title, private: false, owner: testId(owner) }
    }

    beforeEach(async () => {
        subscribed.length = 0
        written.length = 0
        server = await startServer()
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    it('a live query shows rows and updates when another user writes', async () => {
        const alice = notesFor('alice')
        const bob = notesFor('bob')
        const bobsView = mounted(everything(bob))
        const alicesView = mounted(everything(alice))
        await bobsView.preload()
        await alicesView.preload()
        expect(bobsView.toArray).toEqual([])

        await alice.insert(newNote('n1', 'alice')).when('settled')
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see the note')
        expect(bobsView.toArray[0]).toMatchObject({ id: testId('n1'), owner: testId('alice') })

        await alice.update(testId('n1'), (draft) => {
            draft.title = 'Renamed'
        }).when('settled')
        await waitFor(() => bobsView.toArray[0]?.title === 'Renamed', 'bob to see the new title')

        await alice.delete(testId('n1')).when('settled')
        await waitFor(() => bobsView.toArray.length === 0, 'bob to see the delete')
    })

    it('on a closed connection, a load that the live windows hold loads, a load that needs a new window fails with offline, and nothing else is reported', async () => {
        const errors: FerrobaseError[] = []
        const real = connectAs(server, testId('alice'), { onProtocolError: (error) => errors.push(error) })
        connections.push(real)
        await connectionFor('bob').write(['n1', 'n2', 'n3', 'n4', 'n5', 'n6'].map((name) => ({ op: 'insert', collection: 'notes/notes', row: newNote(name, 'bob', `title ${7 - Number(name.slice(1))}`) })))
        const notes = createCollection(ferrobaseCollection({ connection: real, package: 'notes', collection: schema.notes }))
        const all = createLiveQueryCollection((q) => q.from({ note: notes }).orderBy(({ note }) => note.id))
        const first = createLiveQueryCollection((q) => q.from({ note: notes }).orderBy(({ note }) => note.title).limit(2))
        await Promise.all([all.preload(), first.preload()])
        expect([all.toArray.length, first.toArray.length]).toEqual([6, 2])
        real.close()
        // The loads that TanStack DB starts from now on: the window of `first` loads more when rows of `all` leave.
        const late: Promise<unknown>[] = []
        const load = notes._sync.loadSubset.bind(notes._sync)
        notes._sync.loadSubset = (options) => {
            const result = load(options)
            if (result instanceof Promise) {
                late.push(result.then(() => 'loaded', (error: unknown) => error))
            }
            return result
        }
        await all.cleanup()
        expect(late.length).toBeGreaterThan(0)
        // The repairs of `first` need no server: its live window still holds its 2 rows.
        const outcomes = await Promise.all(late)
        expect(outcomes).toEqual(late.map(() => 'loaded'))
        expect(notes.size).toBe(2)
        // A load of more rows than the window holds needs a new window: on the closed connection it fails with offline.
        const more = notes._sync.loadSubset({ orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 3, offset: 0 })
        await expect(more).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'offline')
        expect(errors.map((error) => [error.code, error.message])).toEqual([])
    })

    it('an optimistic insert shows at once and stays after the server confirms it', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert(newNote('n1', 'alice'))
        expect(view.toArray.map((row) => row.id)).toEqual([testId('n1')])

        await transaction.when('settled')
        expect(view.toArray).toHaveLength(1)
        expect(view.toArray[0]).toMatchObject({ id: testId('n1'), title: 'Note n1' })
        // The row now comes from the server, so it carries the server's version.
        expect(view.toArray[0]).toHaveProperty('_version')
    })

    it('an insert that the hook rejects leaves the collection', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert(newNote('n1', 'alice', '   '))
        expect(view.toArray).toHaveLength(1)
        await expect(transaction.when('settled')).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'rejected'
        )
        expect(view.toArray).toHaveLength(0)
    })

    it('an insert with a value that is not a scalar rejects with invalid_row and leaves the collection', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert({ ...newNote('n1', 'alice'), title: [] as unknown as string })
        expect(view.toArray).toHaveLength(1)
        await expect(transaction.when('settled')).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_row'
        )
        expect(view.toArray).toHaveLength(0)
    })

    it('an insert with an id that is no ULID is refused by the server with invalid_row and leaves the collection', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert({ ...newNote('n1', 'alice'), id: 'n1' })
        expect(view.toArray).toHaveLength(1)
        await expect(transaction.when('settled')).rejects.toSatisfy(
            (error: unknown) =>
                error instanceof FerrobaseError && error.code === 'invalid_row' && /the id must be a ULID \(26 characters, upper case\)/.test(error.message)
        )
        expect(written).toHaveLength(1)
        expect(view.toArray).toHaveLength(0)
    })

    it('a token that the server refuses fails every load and write with signed_out after one more try, and the client does not reconnect', async () => {
        let opened = 0
        const reports: FerrobaseError[] = []
        const connection = connect({
            url: server.wsUrl,
            auth: () => 'not a token',
            webSocketFactory: (url) => {
                opened += 1
                return new WebSocket(url)
            },
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
        const isRefusal = (error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out' && /invalid_token/.test(error.message)
        const view = everything(notes)
        await expect(view.preload()).rejects.toSatisfy(isRefusal)
        await waitFor(() => connection.status() === 'closed', 'the connection to be closed')
        // The health of the live query holds the same error as the load.
        expect(view.status).toBe('error')
        expect(view.health.error).toMatchObject({ code: 'signed_out', message: expect.stringMatching(/invalid_token/) })
        expect(reports).toHaveLength(1)
        expect(reports[0]).toSatisfy(isRefusal)
        await expect(connection.write([{ op: 'insert', collection: 'notes/notes', row: newNote('n1', 'alice') }])).rejects.toSatisfy(isRefusal)
        // Closed for good: a load after the refusal fails at once, and no socket opened after the second (the one more
        // try with a token of the `refused` call).
        await expect(everything(notes).preload()).rejects.toSatisfy(isRefusal)
        expect(opened).toBe(2)
        expect(connection.status()).toBe('closed')
    })

    it('a where filter reaches the server', async () => {
        const alice = notesFor('alice')
        const view = createLiveQueryCollection((q) =>
            q.from({ note: alice }).where(({ note }) => eq(note.private, false))
        )
        await view.preload()
        expect(subscribed).toEqual([{ collection: 'notes/notes', where: { eq: [{ field: 'private' }, { value: false }] } }])
    })

    it('an operator that cannot be translated fails with its name', async () => {
        const alice = notesFor('alice')
        const view = createLiveQueryCollection((q) =>
            q.from({ note: alice }).where(({ note }) => eq(upper(note.title), 'X'))
        )
        await expect(view.preload()).rejects.toThrow(/"upper"/)
        expect(subscribed).toEqual([])
    })

    it('and, or, not and every comparison reach the server as one tree', async () => {
        const alice = notesFor('alice')
        const view = createLiveQueryCollection((q) =>
            q.from({ note: alice }).where(({ note }) =>
                and(
                    or(gt(note.title, 'a'), gte(note.title, 'b')),
                    not(lt(note.title, 'c')),
                    lte(note.title, 'd'),
                    eq(note.owner, testId('alice'))
                )
            )
        )
        await view.preload()
        expect(subscribed.map((s) => s.where)).toEqual([
            {
                and: [
                    { or: [{ gt: [{ field: 'title' }, { value: 'a' }] }, { gte: [{ field: 'title' }, { value: 'b' }] }] },
                    { not: { lt: [{ field: 'title' }, { value: 'c' }] } },
                    { lte: [{ field: 'title' }, { value: 'd' }] },
                    { eq: [{ field: 'owner' }, { value: testId('alice') }] },
                ],
            },
        ])
    })

    it('inArray reaches the server as in, gives the rows in the list and stays live when a row enters the list', async () => {
        const alice = notesFor('alice')
        await mounted(everything(alice)).preload()
        await alice.insert(newNote('n1', 'alice', 'Keep')).when('settled')
        await alice.insert(newNote('n2', 'alice', 'Other')).when('settled')
        const bob = notesFor('bob')
        const listed = mounted(createLiveQueryCollection((q) => q.from({ note: bob }).where(({ note }) => inArray(note.title, ['Keep', 'Also']))))
        await listed.preload()
        expect(subscribed.at(-1)).toEqual({ collection: 'notes/notes', where: { in: [{ field: 'title' }, [{ value: 'Keep' }, { value: 'Also' }]] } })
        await waitFor(() => listed.toArray.length === 1, 'the note in the list')
        expect(listed.toArray.map((row) => row.id)).toEqual([testId('n1')])

        await alice.insert(newNote('n3', 'alice', 'Also')).when('settled')
        await waitFor(() => listed.toArray.length === 2, 'a new note in the list')
        await alice.update(testId('n2'), (draft) => {
            draft.title = 'Keep'
        }).when('settled')
        await waitFor(() => listed.toArray.length === 3, 'a note that enters the list')
        await alice.update(testId('n1'), (draft) => {
            draft.title = 'Gone'
        }).when('settled')
        await waitFor(() => listed.toArray.length === 2, 'a note that leaves the list')
        expect(listed.toArray.map((row) => row.id).sort()).toEqual([testId('n2'), testId('n3')])
    })

    it('inArray with more than 100 values, or with a list that is not a literal, fails with unsupported_expression', async () => {
        const alice = notesFor('alice')
        const hundred = Array.from({ length: 100 }, (_, i) => `t${i}`)
        const atLimit = createLiveQueryCollection((q) => q.from({ note: alice }).where(({ note }) => inArray(note.title, hundred)))
        await atLimit.preload()
        const tooMany = createLiveQueryCollection((q) => q.from({ note: alice }).where(({ note }) => inArray(note.title, [...hundred, 'x'])))
        await expect(tooMany.preload()).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_expression' && /101/.test(error.message)
        )
        const notALiteral = createLiveQueryCollection((q) => q.from({ note: alice }).where(({ note }) => inArray(note.title, note.owner as never)))
        await expect(notALiteral.preload()).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_expression')
        const notAScalar = createLiveQueryCollection((q) => q.from({ note: alice }).where(({ note }) => inArray(note.title, [{}] as never)))
        await expect(notAScalar.preload()).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_expression')
        // only the filter at the limit reached the connection
        expect(subscribed).toHaveLength(1)
    })

    type Word = { user: never; value: never }
    type WordWhere = (word: Word) => IR.BasicExpression<boolean>
    const ids = (list: readonly object[]) => list.map((row) => String((row as { id?: unknown }).id)).sort()

    /**
     * The rows of `kinds/words` (fields named `user` and `value`, some null), stored on the server and in a local
     * TanStack DB copy. `run(where)` gives, for one `where`: the ids that TanStack DB keeps on the local copy, the ids of
     * the rows that the server sent for the subscription of a live query (from its snapshot frames), and the ids that
     * the live query shows.
     */
    async function wordsOnBoth() {
        const words = createCollection(ferrobaseCollection({ connection: connectionFor('alice'), package: 'kinds', collection: kinds.words }))
        const all = createLiveQueryCollection((q) => q.from({ word: words }))
        await all.preload()
        const rows = [
            { id: testId('w1'), user: 'ann', value: 'x' },
            { id: testId('w2'), user: 'ann', value: null },
            { id: testId('w3'), user: null, value: 'x' },
            { id: testId('w4'), user: null, value: null },
            { id: testId('w5'), user: 'bea', value: 'y' },
            { id: testId('w6'), user: 'cat', value: '' },
        ]
        for (const row of rows) {
            await words.insert(row).when('settled')
        }
        const local = createCollection(localOnlyCollectionOptions({ getKey: (row: (typeof rows)[number]) => row.id, initialData: rows }))
        const sent: Row[][] = []
        const real = connectAs(server, testId('bob'))
        connections.push(real)
        const recording: Connection = {
            ...real,
            subscribe: (address, query, handlers) =>
                real.subscribe(address, query, {
                    ...handlers,
                    onSnapshot: (snapshot, until) => {
                        sent.push(snapshot)
                        handlers.onSnapshot(snapshot, until)
                    },
                }),
        }
        // The ids that TanStack DB keeps on the local copy; `null` (no `where`) keeps each row.
        const keep = async (where: WordWhere | null) => {
            if (where === null) {
                return ids(rows)
            }
            const kept = createLiveQueryCollection((q) => q.from({ word: local }).where(({ word }) => where(word as never)))
            await kept.preload()
            return ids(kept.toArray)
        }
        // `pushed` is the part of `where` that TanStack DB gives the collection; `keptPushed` is what it keeps on the local copy.
        return async (where: WordWhere, pushed: WordWhere | null = where) => {
            const kept = await keep(where)
            const keptPushed = pushed === where ? kept : await keep(pushed)
            const fresh = createCollection(ferrobaseCollection({ connection: recording, package: 'kinds', collection: kinds.words }))
            const view = createLiveQueryCollection((q) => q.from({ word: fresh }).where(({ word }) => where(word as never)))
            const before = sent.length
            await view.preload()
            return { kept, keptPushed, fromServer: ids(sent.slice(before).flat()), shown: ids(view.toArray) }
        }
    }

    const wordIds = (keys: string[]) => keys.map((key) => testId(key)).sort()

    // A differential check of the JSON form (spec section 5): for each `where`, the rows that the server sends equal the
    // rows that TanStack DB keeps for the same `where` over a local copy of every row. The forms of the null design are in
    // the next test. A null literal agrees because the client folds it before it sends the filter (fold.ts). The suite has
    // no differential helper, so `wordsOnBoth` reads the rows of each snapshot that reaches the connection.
    it('fields named user and value, isNull, not(isNull) and inArray: the server sends the rows that TanStack DB keeps', async () => {
        const run = await wordsOnBoth()
        const wheres: [string, WordWhere, string[]][] = [
            ['both fields', (word) => and(eq(word.user, 'ann'), eq(word.value, 'x')), ['w1']],
            ['isNull', (word) => isNull(word.value), ['w2', 'w4']],
            ['not(isNull)', (word) => not(isNull(word.value)), ['w1', 'w3', 'w5', 'w6']],
            ['inArray', (word) => inArray(word.value, ['x', 'y']), ['w1', 'w3', 'w5']],
            ['the field user', (word) => or(eq(word.user, 'bea'), isNull(word.user)), ['w3', 'w4', 'w5']],
            ['inArray(f, [v, null])', (word) => inArray(word.value, ['x', null]), ['w1', 'w3']],
            ['eq(f, null)', (word) => eq(word.value, null), []],
            ['not(eq(f, null))', (word) => not(eq(word.value, null)), []],
        ]
        for (const [name, where, expected] of wheres) {
            const { kept, fromServer, shown } = await run(where)
            expect(kept, name).toEqual(wordIds(expected))
            expect(fromServer, name).toEqual(kept)
            expect(shown, name).toEqual(kept)
        }
    })

    // Spec section 9, proof 1 of the null design: for each form of its section 2, the rows of the subscription's
    // snapshot equal the rows that TanStack DB keeps.
    it('on a null field the server sends exactly the rows that TanStack DB keeps, for each form of the null design', async () => {
        const run = await wordsOnBoth()
        const wheres: [string, WordWhere, string[]][] = [
            ['not(eq(f, v))', (word) => not(eq(word.value, 'x')), ['w5', 'w6']],
            ['inArray(f, [v, null])', (word) => inArray(word.value, ['x', null]), ['w1', 'w3']],
            ['not(inArray(f, [..]))', (word) => not(inArray(word.value, ['x', 'y'])), ['w6']],
            ['not(inArray(f, [v, null])): D1', (word) => not(inArray(word.value, ['x', null])), ['w5', 'w6']],
            ['eq(f, null)', (word) => eq(word.value, null), []],
            ['not(eq(f, null))', (word) => not(eq(word.value, null)), []],
            ['eq(f, g), both null', (word) => eq(word.user, word.value), []],
            ['not(eq(f, g))', (word) => not(eq(word.user, word.value)), ['w1', 'w5', 'w6']],
            ['not(gt(f, v))', (word) => not(gt(word.value, 'x')), ['w1', 'w3', 'w6']],
            ['not(and(..)) with an unknown part', (word) => not(and(eq(word.user, 'ann'), eq(word.value, 'x'))), ['w5', 'w6']],
            ['not(or(..)) with an unknown part', (word) => not(or(eq(word.user, 'bea'), eq(word.value, 'x'))), ['w6']],
            ['not(not(eq(f, v)))', (word) => not(not(eq(word.value, 'x'))), ['w1', 'w3']],
            ['isNull', (word) => isNull(word.value), ['w2', 'w4']],
            ['not(isNull)', (word) => not(isNull(word.value)), ['w1', 'w3', 'w5', 'w6']],
            ['or(not(eq), isNull)', (word) => or(not(eq(word.value, 'x')), isNull(word.value)), ['w2', 'w4', 'w5', 'w6']],
        ]
        expect(wheres.length).toBeGreaterThan(0)
        for (const [name, where, expected] of wheres) {
            const { kept, fromServer, shown } = await run(where)
            expect(kept, name).toEqual(wordIds(expected))
            expect(fromServer, name).toEqual(kept)
            expect(shown, name).toEqual(kept)
        }
    })

    // Proofs 1 and 4 of the null design on the real server: random trees with null literals at each polarity
    // (`null-trees.ts`). TanStack DB splits a top `and` into its parts (`splitAndClausesRecursive`) and gives the
    // collection only the parts that touch it (`groupWhereClauses`); a part with no field (only literals) stays in the
    // live query. So the server gets the parts with a field (none: no filter, and each row), and the live query shows the
    // rows that TanStack DB keeps for the whole `where`.
    it('for 40 random where trees with null literals, the server sends exactly the rows that TanStack DB keeps', async () => {
        const run = await wordsOnBoth()
        let notEmpty = 0
        let withNull = 0
        let partly = 0
        for (let seed = 1; seed <= 40; seed++) {
            const { where, text, conjuncts, nullEven, nullOdd } = buildWordWhere(random(seed), 3)
            const touching = conjuncts.filter((part) => JSON.stringify(part.raw).includes('"field"'))
            const [first, second, ...rest] = touching
            const joined: WordWhere | null =
                first === undefined ? null : second === undefined ? first.where : (word) => and(first.where(word), second.where(word), ...rest.map((part) => part.where(word)))
            const { kept, keptPushed, fromServer, shown } = await run(where, touching.length === conjuncts.length ? where : joined)
            expect(fromServer, `seed ${seed}: ${text}`).toEqual(keptPushed)
            expect(shown, `seed ${seed}: ${text}`).toEqual(kept)
            notEmpty += kept.length > 0 ? 1 : 0
            withNull += nullEven + nullOdd > 0 ? 1 : 0
            partly += touching.length === conjuncts.length ? 0 : 1
        }
        expect(notEmpty).toBeGreaterThan(10)
        expect(withNull).toBeGreaterThan(5)
        expect(partly).toBeLessThan(10)
    })

    // A top `and` with a part that has no field: TanStack DB gives the server only `eq(user, 'ann')`, and keeps the
    // folded part (`gte('x', null)`, unknown) in the live query, which then shows no row.
    it('and(gte("x", null), eq(user, "ann")): the server gets only the part with a field', async () => {
        const run = await wordsOnBoth()
        const { kept, fromServer, shown } = await run(
            (word) => and(gte('x' as never, null as never), eq(word.user, 'ann')),
            (word) => eq(word.user, 'ann')
        )
        expect(fromServer).toEqual(wordIds(['w1', 'w2']))
        expect(kept).toEqual([])
        expect(shown).toEqual([])
    })

    // Review Focus 1: a variable that is null or undefined at run time folds to a constant; it gives no row and no error.
    it('a where with a variable that is null or undefined at run time gives no row, and with a value gives its rows', async () => {
        const run = await wordsOnBoth()
        for (const selected of [null, undefined, 'x'] as const) {
            for (const [form, where, expected] of [
                ['eq', (word: Word) => eq(word.value, selected), selected == null ? [] : ['w1', 'w3']],
                ['not(eq)', (word: Word) => not(eq(word.value, selected)), selected == null ? [] : ['w5', 'w6']],
                ['inArray', (word: Word) => inArray(word.value, [selected, 'y']), selected == null ? ['w5'] : ['w1', 'w3', 'w5']],
                ['not(inArray)', (word: Word) => not(inArray(word.value, [selected, 'y'])), selected == null ? ['w1', 'w3', 'w6'] : ['w6']],
            ] as const) {
                const name = `${form} with ${String(selected)}`
                const { kept, fromServer, shown } = await run(where)
                expect(kept, name).toEqual(wordIds([...expected]))
                expect(fromServer, name).toEqual(kept)
                expect(shown, name).toEqual(kept)
            }
        }
        // A list that is undefined is the empty list: no row, and under not each row with a value.
        const { kept, fromServer, shown } = await run((word) => not(inArray(word.value, undefined as never)))
        expect(kept).toEqual(wordIds(['w1', 'w3', 'w5', 'w6']))
        expect(fromServer).toEqual(kept)
        expect(shown).toEqual(kept)
    })

    it('a where that compares a field with a literal of another kind fails its load with kind_mismatch, and sends no sub', async () => {
        const words = createCollection(ferrobaseCollection({ connection: connectionFor('alice'), package: 'kinds', collection: kinds.words }))
        const view = createLiveQueryCollection((q) => q.from({ word: words }).where(({ word }) => eq(word.value, 1 as never)))
        const error = await view.preload().then(
            () => null,
            (failure: unknown) => failure
        )
        expect(error).toBeInstanceOf(FerrobaseError)
        expect((error as FerrobaseError).code).toBe('kind_mismatch')
        expect((error as FerrobaseError).message).toContain('the text field "value"')
        expect(subscribed).toEqual([])
    })

    // A number at or above 2^53 is a whole number, and JSON.stringify writes it with no fraction and no exponent:
    // `4611686018427390976` goes as `4611686018427391000`, which the server reads as an integer. For a real field the
    // server must compare it as the nearest double (the client's number); an int or a date field holds only safe
    // integers, so every comparison with such a literal agrees on both sides.
    it('a whole number at or above 2^53 against a real, an int and a date field: the server sends the rows that TanStack DB keeps', async () => {
        const big = 4611686018427390976
        const things = thingsFor('alice')
        await mounted(createLiveQueryCollection((q) => q.from({ thing: things }))).preload()
        const rows = [
            { id: testId('t1'), title: 'big', owner: testId('alice'), score: big, count: 9007199254740991, due: 8_640_000_000_000_000 },
            { id: testId('t2'), title: 'small', owner: testId('alice'), score: 1.5, count: -9007199254740991, due: -8_640_000_000_000_000 },
        ]
        for (const row of rows) {
            await things.insert(row).when('settled')
        }
        const local = createCollection(localOnlyCollectionOptions({ getKey: (row: (typeof rows)[number]) => row.id, initialData: rows }))
        const sent: Row[][] = []
        const real = connectAs(server, testId('alice'))
        connections.push(real)
        const recording: Connection = {
            ...real,
            subscribe: (address, query, handlers) =>
                real.subscribe(address, query, {
                    ...handlers,
                    onSnapshot: (snapshot, until, expanded, seq) => {
                        sent.push(snapshot)
                        handlers.onSnapshot(snapshot, until, expanded, seq)
                    },
                }),
        }
        type Thing = { score: never; count: never; due: never }
        const run = async (where: (thing: Thing) => IR.BasicExpression<boolean>) => {
            const kept = createLiveQueryCollection((q) => q.from({ thing: local }).where(({ thing }) => where(thing as never)))
            await kept.preload()
            const fresh = createCollection(ferrobaseCollection({ connection: recording, package: 'kinds', collection: kinds.things }))
            const view = createLiveQueryCollection((q) => q.from({ thing: fresh }).where(({ thing }) => where(thing as never)))
            const before = sent.length
            await view.preload()
            return { fromServer: ids(sent.slice(before).flat()), kept: ids(kept.toArray) }
        }
        const both = [testId('t1'), testId('t2')].sort()
        const cases: [string, (thing: Thing) => IR.BasicExpression<boolean>, string[]][] = [
            ['eq real', (thing) => eq(thing.score, big), [testId('t1')]],
            ['lt real', (thing) => lt(thing.score, big), [testId('t2')]],
            ['gte real', (thing) => gte(thing.score, big), [testId('t1')]],
            ['gt real', (thing) => gt(thing.score, big), []],
            ['inArray real', (thing) => inArray(thing.score, [big]), [testId('t1')]],
            ['not eq real', (thing) => not(eq(thing.score, big)), [testId('t2')]],
            ['eq int', (thing) => eq(thing.count, 2 ** 60), []],
            ['lt int', (thing) => lt(thing.count, 2 ** 53), both],
            ['gt int', (thing) => gt(thing.count, -(2 ** 60)), both],
            ['inArray int', (thing) => inArray(thing.count, [2 ** 53, big]), []],
            ['lt date', (thing) => lt(thing.due, 2 ** 60), both],
        ]
        for (const [name, where, expected] of cases) {
            expect(await run(where), name).toEqual({ fromServer: expected, kept: expected })
        }
    })

    // A comparison of two literals in a filter folds by the server's rules (true: `{}`, false: `{ _or: [] }`).
    it('a live query with a comparison of two literals gets the rows of its other condition, or none', async () => {
        const alice = notesFor('alice')
        await everything(alice).preload()
        await alice.insert({ ...newNote('n1', 'alice', 'Public'), private: false }).when('settled')
        await alice.insert({ ...newNote('n2', 'alice', 'Secret'), private: true }).when('settled')
        const isAdmin = true
        const cases: [string, (note: { private: never; title: never }) => IR.BasicExpression<boolean>, string[]][] = [
            ['and with true', (note) => and(eq(note.private, false), eq(isAdmin, true)), ['n1']],
            ['and with false', (note) => and(eq(note.private, false), eq(true, false)), []],
            ['or with false', (note) => or(eq(note.private, false), eq(true, false)), ['n1']],
            ['or with true', (note) => or(eq(note.private, false), eq(1, 1)), ['n1', 'n2']],
        ]
        for (const [name, where, expected] of cases) {
            const view = createLiveQueryCollection((q) => q.from({ note: notesFor('alice') }).where(({ note }) => where(note as never)))
            await view.preload()
            expect(ids(view.toArray), name).toEqual(wordIds(expected))
        }
    })

    it('a filtered view drops a row that leaves the filter while an unfiltered view keeps it', async () => {
        const alice = notesFor('alice')
        const bob = notesFor('bob')
        const alicesView = mounted(everything(alice))
        await alicesView.preload()
        const everyNote = mounted(everything(bob))
        const kept = mounted(createLiveQueryCollection((q) => q.from({ note: bob }).where(({ note }) => eq(note.title, 'Keep'))))
        await everyNote.preload()
        await kept.preload()

        await alice.insert(newNote('n1', 'alice', 'Keep')).when('settled')
        await alice.insert(newNote('n2', 'alice', 'Other')).when('settled')
        await waitFor(() => everyNote.toArray.length === 2, 'both notes in the unfiltered view')
        expect(kept.toArray.map((row) => row.id)).toEqual([testId('n1')])

        await alice.update(testId('n1'), (draft) => {
            draft.title = 'Gone'
        }).when('settled')
        await waitFor(() => kept.toArray.length === 0, 'the note to leave the filtered view')
        expect(everyNote.toArray.map((row) => row.title).sort()).toEqual(['Gone', 'Other'])
    })

    it('after a server restart a view gets the writes that follow', async () => {
        const alice = notesFor('alice')
        const bob = notesFor('bob')
        const alicesView = mounted(everything(alice))
        const bobsView = mounted(everything(bob))
        await alicesView.preload()
        await bobsView.preload()
        await alice.insert(newNote('n1', 'alice')).when('settled')
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see n1')

        await server.restart()
        await waitFor(() => alice.status === 'ready' && connections.every((c) => c.status() === 'open'), 'both to be open again')
        await alice.insert(newNote('n2', 'alice')).when('settled')
        await waitFor(() => bobsView.toArray.length === 2, 'bob to see n2 after the restart')
        expect(bobsView.toArray.map((row) => row.id).sort()).toEqual([testId('n1'), testId('n2')])
    })

    it('a snapshot after a reconnect removes a row that was deleted while the client was offline', async () => {
        const gate = new Gate()
        const alice = notesFor('alice', gate)
        const bob = notesFor('bob')
        const alicesView = mounted(everything(alice))
        await alicesView.preload()
        const bobsView = mounted(everything(bob))
        await bobsView.preload()
        await bob.insert(newNote('A', 'bob')).when('settled')
        await bob.insert(newNote('B', 'bob')).when('settled')
        await waitFor(() => alicesView.toArray.length === 2, 'alice to see A and B')

        gate.offline = true
        gate.current?.close()
        await waitFor(() => connections[0]?.status() === 'closed', 'alice to be closed')
        await bob.delete(testId('B')).when('settled')
        await bob.insert(newNote('C', 'bob')).when('settled')
        expect(alicesView.toArray.map((row) => row.id).sort()).toEqual([testId('A'), testId('B')])

        gate.offline = false
        await waitFor(
            () => alicesView.toArray.map((row) => row.id).sort().join() === [testId('A'), testId('C')].join(),
            'alice to hold exactly A and C after the reconnect'
        )
    })

    it('types the rows from the schema, with a read-only _version, and an insert from InferInsert', () => {
        const unused = () => {
            const things = thingsFor('alice')
            expectTypeOf(things.toArray[0]).toExtend<FerrobaseRow<typeof kinds.things> | undefined>()
            expectTypeOf<FerrobaseRow<typeof kinds.things>>().toEqualTypeOf<{
                id: string
                title: string
                count: number
                score: number | null
                done: boolean
                due: number | null
                state: 'draft' | 'done'
                data: { tags: string[] } | number[] | null
                owner: string
                readonly _version: number
            }>()
            things.insert({ id: testId('t1'), title: 'T', owner: testId('alice') })
            // @ts-expect-error 'nope' is not a value of the enum
            things.insert({ id: testId('t2'), title: 'T', owner: testId('alice'), state: 'nope' })
            // @ts-expect-error title is required
            things.insert({ id: testId('t3'), owner: testId('alice') })
        }
        void unused
    })

    it('a json field round-trips an object and an array through an insert and the snapshot of a second connection', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        await things.insert({ id: testId('t1'), title: 'Object', owner: testId('alice'), data: { tags: ['a', 'b'] } }).when('settled')
        await things.insert({ id: testId('t2'), title: 'Array', owner: testId('alice'), data: [1, 2] }).when('settled')

        const again = thingsFor('alice')
        const fresh = createLiveQueryCollection((q) => q.from({ thing: again }))
        await fresh.preload()
        const byId = new Map(fresh.toArray.map((row) => [row.id, row]))
        expect(byId.get(testId('t1'))?.data).toEqual({ tags: ['a', 'b'] })
        expect(byId.get(testId('t2'))?.data).toEqual([1, 2])
    })

    it('a nullable date round-trips null and a number', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        await things.insert({ id: testId('t1'), title: 'No date', owner: testId('alice'), due: null }).when('settled')
        await things.insert({ id: testId('t2'), title: 'Date', owner: testId('alice'), due: 1_764_460_800_000 }).when('settled')
        await things.update(testId('t1'), (draft) => {
            draft.due = 86_400_000
        }).when('settled')
        await things.update(testId('t2'), (draft) => {
            draft.due = null
        }).when('settled')

        const again = thingsFor('alice')
        const fresh = createLiveQueryCollection((q) => q.from({ thing: again }))
        await fresh.preload()
        const byId = new Map(fresh.toArray.map((row) => [row.id, row]))
        expect(byId.get(testId('t1'))?.due).toBe(86_400_000)
        expect(byId.get(testId('t2'))?.due).toBeNull()
    })

    it('an insert that leaves out defaulted and nullable fields shows the defaults at once and after the server confirms it', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        const expected = { id: testId('t1'), title: 'Defaults', owner: testId('alice'), count: 0, done: false, state: 'draft', score: null, due: null, data: null }

        const transaction = things.insert({ id: testId('t1'), title: 'Defaults', owner: testId('alice') })
        expect(view.toArray[0]).toMatchObject({ ...expected, _version: 0 })
        await transaction.when('settled')
        expect(view.toArray[0]).toMatchObject({ ...expected, _version: 1 })
    })

    it('a row read from the collection can be spread into an update and into an insert: _version is never sent', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()
        await alice.insert(newNote('n1', 'alice')).when('settled')
        const read = view.toArray[0]
        if (!read) throw new Error('no row')
        await alice.update(testId('n1'), (draft) => {
            draft.title = 'Second'
        }).when('settled')
        expect(view.toArray[0]?._version).toBe(2)

        // The spread carries the stale `_version` 1.
        await alice.update(testId('n1'), (draft) => {
            Object.assign(draft, { ...read, title: 'Third' })
        }).when('settled')
        await alice.insert({ ...read, id: testId('n2') }).when('settled')
        expect(view.toArray.map((row) => [row.id, row.title]).sort()).toEqual([
            [testId('n1'), 'Third'],
            [testId('n2'), 'Note n1'],
        ])
        expect(written.flat().some((op) => (op.op === 'insert' ? op.row : op.op === 'update' ? op.set : {})._version !== undefined)).toBe(false)
    })

    it('refuses before the write leaves the client: an unknown field, a derived field, null for a field that cannot hold it, an enum value, a date and an int', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        const base = { id: testId('t1'), title: 'T', owner: testId('alice') }
        const refusals: [object, RegExp][] = [
            [{ ...base, colour: 'red' }, /collection "kinds\/things": field "colour" does not exist/],
            [{ ...base, digest: 'typed' }, /collection "kinds\/things": field "digest" is derived: only the server writes it/],
            [{ ...base, title: null }, /field "title" cannot be null/],
            [{ ...base, count: null }, /field "count" cannot be null/],
            [{ ...base, state: 'nope' }, /field "state" must be one of draft, done/],
            [{ ...base, due: 1.5 }, /field "due" must be a date/],
            [{ ...base, due: 8_640_000_000_000_001 }, /field "due" must be a date/],
            [{ ...base, count: 1.5 }, /field "count" must be an integer from -9007199254740991 to 9007199254740991/],
            [{ ...base, count: 9_007_199_254_740_992 }, /field "count" must be an integer from -9007199254740991 to 9007199254740991/],
            [{ ...base, count: -9_007_199_254_740_992 }, /field "count" must be an integer/],
            [{ ...base, count: '1' }, /field "count" must be an integer/],
            [{ ...base, title: { a: 1 } }, /field "title" must be a string, a finite number, a boolean or null/],
        ]
        for (const [row, message] of refusals) {
            const transaction = things.insert(row as InferInsert<typeof kinds.things>)
            await expect(transaction.when('settled')).rejects.toSatisfy(
                (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_row' && message.test(error.message)
            )
            expect(view.toArray).toHaveLength(0)
        }
        // The last refusal is the connection's: the json fields reach it, and only they take an object.
        expect(written).toHaveLength(1)

        await things.insert({ ...base, data: { tags: [] } }).when('settled')
        const update = things.update(testId('t1'), (draft) => {
            draft.state = 'gone' as 'done'
        })
        await expect(update.when('settled')).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_row' && /field "state" must be one of/.test(error.message)
        )
        expect(view.toArray[0]?.state).toBe('draft')
    })

    it('treats a field whose value is undefined as left out, on insert and on update', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        const form: { due?: number } = {}
        const transaction = things.insert({ id: testId('t1'), title: 'T', owner: testId('alice'), due: form.due, count: undefined })
        expect(view.toArray[0]).toMatchObject({ due: null, count: 0 })
        await transaction.when('settled')
        expect(view.toArray[0]).toMatchObject({ due: null, count: 0, _version: 1 })
        expect(written.at(-1)?.[0]).toMatchObject({ op: 'insert', row: { due: null, count: 0 } })

        await things.update(testId('t1'), (draft) => {
            draft.due = 86_400_000
        }).when('settled')
        await things.update(testId('t1'), (draft) => {
            Object.assign(draft, { title: 'U', due: undefined })
        }).when('settled')
        expect(written.at(-1)).toEqual([{ op: 'update', collection: 'kinds/things', id: testId('t1'), set: { title: 'U' } }])
        const before = written.length
        await things.update(testId('t1'), (draft) => {
            Object.assign(draft, { due: undefined })
        }).when('settled')
        expect(written).toHaveLength(before)
        expect(view.toArray[0]).toMatchObject({ title: 'U', due: 86_400_000, _version: 3 })
    })

    it('puts a copy of a json default into each optimistic row', () => {
        const local = defineSchema({ boxes: collection({ fields: { tags: json<string[]>({ default: [] }), meta: json<{ a?: number }>({ default: {} }) } }) })
        const options = ferrobaseCollection({ connection: connectionFor('alice'), package: 'kinds', collection: local.boxes })
        const validate = options.schema['~standard'].validate
        const first = validate({ id: testId('b1') }).value
        const second = validate({ id: testId('b2') }).value
        first.tags.push('changed')
        first.meta.a = 1
        expect(second.tags).toEqual([])
        expect(second.meta).toEqual({})
        expect(local.boxes.compiled.fields.tags?.default).toEqual([])
        expect(local.boxes.compiled.fields.meta?.default).toEqual({})
    })

    it('an update frame replaces the row: a field that becomes hidden leaves the live row, and one that becomes visible enters it', async () => {
        const alice = cardsFor('alice')
        const bob = cardsFor('bob')
        const alicesView = mounted(createLiveQueryCollection((q) => q.from({ card: alice })))
        const bobsView = mounted(createLiveQueryCollection((q) => q.from({ card: bob })))
        await alicesView.preload()
        await bobsView.preload()

        await alice.insert({ id: testId('c1'), title: 'Card', owner: testId('alice'), note: 'mine' }).when('settled')
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see the card')
        expect(alicesView.toArray[0]).toMatchObject({ note: 'mine' })
        expect('note' in (bobsView.toArray[0] ?? {})).toBe(false)

        await alice.update(testId('c1'), (draft) => {
            draft.owner = testId('bob')
        }).when('settled')
        await waitFor(() => bobsView.toArray[0]?.note === 'mine', 'bob to gain the note')
        await waitFor(() => alicesView.toArray[0]?.owner === testId('bob'), 'alice to see the new owner')
        // TanStack DB's virtual keys start with `$`.
        expect(Object.keys(alicesView.toArray[0] ?? {}).filter((key) => !key.startsWith('$')).sort()).toEqual(['_version', 'id', 'owner', 'title'])
    })

    it('treats a field with a read rule as optional: an insert and an update without it pass the local checks', async () => {
        const alice = cardsFor('alice')
        const bob = cardsFor('bob')
        const bobsView = mounted(createLiveQueryCollection((q) => q.from({ card: bob })))
        await bobsView.preload()
        await alice.insert({ id: testId('c1'), title: 'Card', owner: testId('alice'), note: 'mine' }).when('settled')
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see the card')

        // Bob's row lacks `note`: his update must not put it back, also not as null.
        const update = bob.update(testId('c1'), (draft) => {
            draft.title = 'Renamed'
        })
        expect('note' in (bobsView.toArray[0] ?? {})).toBe(false)
        await update.when('settled')
        expect(written.at(-1)).toEqual([{ op: 'update', collection: 'kinds/cards', id: testId('c1'), set: { title: 'Renamed' } }])
        await bob.insert({ id: testId('c2'), title: 'Other', owner: testId('bob') }).when('settled')
        await waitFor(() => bobsView.toArray.length === 2 && bobsView.toArray.every((card) => card.title !== 'Card'), 'bob to see both cards')
    })

    it('reads the own users row whole and the id and name of another user through the typed core collection, addressed by its name', async () => {
        const users = createCollection(ferrobaseCollection({ connection: connectionFor('alice'), collection: ferrobaseSchema.users }))
        expectTypeOf<FerrobaseRow<typeof ferrobaseSchema.users>>().toEqualTypeOf<{
            id: string
            name: string
            role?: string
            email?: string | null
            username?: string | null
            email_verified?: boolean
            disabled?: boolean
            superuser?: boolean
            deleted: boolean
            demo_package?: string | null
            readonly _version: number
        }>()
        const view = createLiveQueryCollection((q) => q.from({ user: users }))
        await view.preload()
        expect(subscribed.map((s) => s.collection)).toEqual(['users'])
        // The live query adds its own `$` properties to each row; the fields are the rest.
        const fieldsOf = (row: object | undefined) => Object.fromEntries(Object.entries(row ?? {}).filter(([key]) => !key.startsWith('$')))
        const own = fieldsOf(view.toArray.find((row) => row.id === testId('alice')))
        // tests/server.ts makes each user with `ferrobase auth create-user`: an email and a name.
        expect(own).toEqual({
            id: testId('alice'),
            name: 'alice',
            role: 'member',
            email: 'alice@example.test',
            username: null,
            email_verified: false,
            disabled: false,
            superuser: false,
            deleted: false,
            demo_package: null,
            _version: 1,
        })
        // The example app has no manager roles: another user's private fields are not sent; `deleted` is public.
        const other = fieldsOf(view.toArray.find((row) => row.id === testId('bob')))
        expect(other).toEqual({ id: testId('bob'), name: 'bob', deleted: false, _version: 1 })
    })
})

describe('maxBytes of a text field', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    const limited = defineSchema({
        things: collection({ fields: { body: text({ maxBytes: 10 }), tiny: text({ maxBytes: 8 }), data: json({ maxBytes: 10 }) } }),
    })

    function things() {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        const socket = fakes.sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(ready())
        const rows = createCollection(ferrobaseCollection({ connection, package: 'kinds', collection: limited.things }))
        return { socket, rows }
    }

    const writes = (socket: FakeSocket) => socket.frames().filter((frame) => frame.t === 'write')

    it.each([
        ['11 bytes of ASCII', '01234567890', 11],
        ['three characters of 4 bytes each', '😀😀😀', 12],
        ['a lone high surrogate, which counts 3 bytes', '01234567\uD800', 11],
        ['a lone low surrogate, then a character of 2 bytes', '012345\uDC00é', 11],
        ['characters of 3 bytes each', '€€€€', 12],
    ])('refuses %s before a frame is sent', async (_name, body, bytes) => {
        const { socket, rows } = things()
        const transaction = rows.insert({ id: testId('t1'), body })
        // The refusal, or else the frame that must not be sent: the test fails on the first of the two, with no wait.
        const outcome = await Promise.race([
            transaction.when('settled').then(
                () => 'settled',
                (error: unknown) => error
            ),
            socket.sentFrame((frame) => frame.t === 'write').then(() => 'a write frame was sent'),
        ])
        expect(outcome).toBeInstanceOf(FerrobaseError)
        expect(outcome).toMatchObject({ code: 'invalid_row', message: `collection "kinds/things": field "body" is ${bytes} bytes of text; the most is 10` })
        expect(writes(socket)).toEqual([])
    })

    it('refuses a json value of more bytes of JSON text before a frame is sent', async () => {
        const { socket, rows } = things()
        // `["éééé"]`: 8 characters, 12 bytes.
        const transaction = rows.insert({ id: testId('t1'), data: ['éééé'] })
        const outcome = await Promise.race([
            transaction.when('settled').then(
                () => 'settled',
                (error: unknown) => error
            ),
            socket.sentFrame((frame) => frame.t === 'write').then(() => 'a write frame was sent'),
        ])
        expect(outcome).toMatchObject({ code: 'invalid_row', message: 'collection "kinds/things": field "data" is 12 bytes of JSON text; the most is 10' })
        expect(writes(socket)).toEqual([])
    })

    it('refuses an update above the limit before a frame is sent', async () => {
        const { socket, rows } = things()
        rows.insert({ id: testId('t1'), body: 'short' })
        await socket.sentFrame((frame) => frame.t === 'write')
        const sent = socket.sent.length
        const transaction = rows.update(testId('t1'), (row) => {
            row.body = '01234567890'
        })
        const outcome = await Promise.race([
            transaction.when('settled').then(
                () => 'settled',
                (error: unknown) => error
            ),
            socket.sentFrame((frame) => frame.t === 'write', sent).then(() => 'a write frame was sent'),
        ])
        expect(outcome).toBeInstanceOf(FerrobaseError)
        expect(outcome).toMatchObject({ code: 'invalid_row', message: 'collection "kinds/things": field "body" is 11 bytes of text; the most is 10' })
        expect(writes(socket)).toHaveLength(1)
    })

    it.each([
        ['10 bytes of ASCII', { body: '0123456789' }],
        ['two characters of 4 bytes each at a limit of 8', { tiny: '😀😀' }],
        // The count of the client only: the server refuses a frame that holds a lone surrogate (`invalid_message`).
        ['a text that the client check counts at the limit, with a lone surrogate', { body: '0123456\uD800' }],
        ['a surrogate pair after 6 bytes', { body: '012345😀' }],
    ])('sends %s', async (_name, values) => {
        const { socket, rows } = things()
        rows.insert({ id: testId('t1'), ...values })
        await socket.sentFrame((frame) => frame.t === 'write')
        expect(writes(socket)).toHaveLength(1)
    })
})

describe('translateWhere', () => {
    const field = (name: string) => new IR.PropRef([name])
    const refused = (where: IR.BasicExpression) => {
        try {
            translateWhere(where)
        } catch (error) {
            return error instanceof FerrobaseError ? error : undefined
        }
        return undefined
    }

    it('translates in with a literal list, without its nulls, and an empty list', () => {
        const where = new IR.Func('in', [field('title'), new IR.Value(['a', 'b', null])])
        expect(translateWhere(where)).toEqual({ in: [{ field: 'title' }, [{ value: 'a' }, { value: 'b' }]] })
        expect(translateWhere(new IR.Func('not', [new IR.Func('in', [field('title'), new IR.Value([])])]))).toEqual({ not: { in: [{ field: 'title' }, []] } })
    })

    it('refuses in with a first argument that is not a field, a list that is not a literal array, or a value that is not a scalar', () => {
        for (const where of [
            new IR.Func('in', [new IR.Value('x'), new IR.Value(['x'])]),
            new IR.Func('in', [field('title'), new IR.Value('abc')]),
            new IR.Func('in', [field('title'), field('owner')]),
            new IR.Func('in', [field('title'), new IR.Value([['nested']])]),
            new IR.Func('in', [field('title')]),
            new IR.Func('in', [field('title'), new IR.Value(Array.from({ length: 101 }, (_, i) => i))]),
        ]) {
            expect(refused(where)?.code).toBe('unsupported_expression')
        }
        const hundred = Array.from({ length: 100 }, (_, i) => String(i))
        expect(translateWhere(new IR.Func('in', [field('title'), new IR.Value(hundred)]))).toEqual({ in: [{ field: 'title' }, hundred.map((value) => ({ value }))] })
    })

    it('keeps not as it is: not of isNull is not of the isNull node', () => {
        const isNullOf = (name: string) => new IR.Func('isNull', [field(name)])
        expect(translateWhere(new IR.Func('not', [isNullOf('title')]))).toEqual({ not: { isNull: { field: 'title' } } })
        expect(translateWhere(new IR.Func('not', [new IR.Func('isUndefined', [field('title')])]))).toEqual({ not: { isNull: { field: 'title' } } })
        expect(translateWhere(new IR.Func('not', [new IR.Func('eq', [field('title'), new IR.Value('x')])]))).toEqual({ not: { eq: [{ field: 'title' }, { value: 'x' }] } })
        expect(translateWhere(new IR.Func('not', [new IR.Func('or', [isNullOf('title'), isNullOf('owner')])]))).toEqual({
            not: { or: [{ isNull: { field: 'title' } }, { isNull: { field: 'owner' } }] },
        })
    })

    it('folds a comparison of two literals and a comparison with null: true is and of none, false is or of none', () => {
        expect(translateWhere(new IR.Func('eq', [new IR.Value(1), new IR.Value(1)]))).toEqual({ and: [] })
        expect(translateWhere(new IR.Func('eq', [new IR.Value(true), new IR.Value(true)]))).toEqual({ and: [] })
        expect(translateWhere(new IR.Func('not', [new IR.Func('eq', [new IR.Value('a'), new IR.Value('a')])]))).toEqual({ not: { and: [] } })
        expect(translateWhere(new IR.Func('eq', [new IR.Value(null), new IR.Value(null)]))).toEqual({ or: [] })
        expect(translateWhere(new IR.Func('gt', [new IR.Value('a'), new IR.Value(null)]))).toEqual({ or: [] })
        expect(translateWhere(new IR.Func('gt', [field('title'), new IR.Value(null)]))).toEqual({ or: [] })
        expect(translateWhere(new IR.Func('lte', [new IR.Value(null), field('title')]))).toEqual({ or: [] })
        expect(translateWhere(new IR.Func('not', [new IR.Func('lt', [new IR.Value('\u{1F600}'), new IR.Value('\uFFFD')])]))).toEqual({ not: { or: [] } })
    })

    it('refuses what the JSON form of a filter cannot hold: a name that is not a field name, a number that is not finite', () => {
        for (const where of [
            new IR.Func('eq', [field('Title'), new IR.Value('x')]),
            new IR.Func('eq', [field('$synced'), new IR.Value(true)]),
            new IR.Func('eq', [field('title'), new IR.Value(Number.NaN)]),
            new IR.Func('in', [field('title'), new IR.Value([Number.POSITIVE_INFINITY])]),
        ]) {
            expect(refused(where)?.code).toBe('unsupported_expression')
        }
        expect(refused(new IR.Func('eq', [field('Title'), new IR.Value('x')]))?.message).toMatch(/the field "Title"/)
    })
})

describe('translateWhere and null', () => {
    const title = new IR.PropRef(['title'])
    const owner = new IR.PropRef(['owner'])
    const value = (literal: unknown) => new IR.Value(literal)
    const call = (name: string, ...args: IR.BasicExpression[]) => new IR.Func(name, args)
    const titleNode: Expr = { field: 'title' }

    it('translates each null form of a where by its polarity', () => {
        const cases: [string, IR.BasicExpression, Expr][] = [
            ['isNull', call('isNull', title), { isNull: titleNode }],
            ['isUndefined', call('isUndefined', title), { isNull: titleNode }],
            ['not(isNull)', call('not', call('isNull', title)), { not: { isNull: titleNode } }],
            ['eq(f, null)', call('eq', title, value(null)), { or: [] }],
            ['eq(null, f)', call('eq', value(null), title), { or: [] }],
            ['gt(f, null)', call('gt', title, value(null)), { or: [] }],
            ['eq(null, null)', call('eq', value(null), value(null)), { or: [] }],
            ['not(eq(f, null))', call('not', call('eq', title, value(null))), { not: { and: [] } }],
            ['not(not(eq(f, null)))', call('not', call('not', call('eq', title, value(null)))), { not: { not: { or: [] } } }],
            [
                'not(and(eq(f, x), eq(g, null)))',
                call('not', call('and', call('eq', title, value('x')), call('eq', owner, value(null)))),
                { not: { and: [{ eq: [titleNode, { value: 'x' }] }, { and: [] }] } },
            ],
            [
                'not(or(eq(f, x), not(eq(g, null))))',
                call('not', call('or', call('eq', title, value('x')), call('not', call('eq', owner, value(null))))),
                { not: { or: [{ eq: [titleNode, { value: 'x' }] }, { not: { or: [] } }] } },
            ],
            ['inArray(f, [x, null])', call('in', title, value(['x', null])), { in: [titleNode, [{ value: 'x' }]] }],
            ['not(inArray(f, [x, null]))', call('not', call('in', title, value(['x', null]))), { not: { in: [titleNode, [{ value: 'x' }]] } }],
            ['inArray(f, [null])', call('in', title, value([null])), { in: [titleNode, []] }],
            ['not(eq(1, 1))', call('not', call('eq', value(1), value(1))), { not: { and: [] } }],
        ]
        expect(cases.length).toBeGreaterThan(0)
        for (const [name, where, expected] of cases) {
            expect(translateWhere(where), name).toEqual(expected)
        }
    })
})

// Strict kinds: the kind of a field comes from the schema (`kinds.things` has a field of each type). A text, an enum, a
// relation and `id` are text; an int, a real and a date are a number; a bool is a boolean; a json field has no kind.
describe('translateWhere and kinds', () => {
    const things = kinds.things.compiled
    const ref = (name: string) => new IR.PropRef([name])
    const value = (literal: unknown) => new IR.Value(literal)
    const call = (name: string, ...args: IR.BasicExpression[]) => new IR.Func(name, args)
    const refusalOf = (where: IR.BasicExpression) => refusal(() => translateWhere(where, things))
    const FIELD_KINDS: [string, 'text' | 'number' | 'boolean'][] = [
        ['id', 'text'],
        ['title', 'text'],
        ['state', 'text'],
        ['owner', 'text'],
        ['count', 'number'],
        ['score', 'number'],
        ['due', 'number'],
        ['done', 'boolean'],
    ]
    const LITERALS = { text: 'draft', number: 2, boolean: true } as const

    it('accepts a field compared with a literal of its kind, on either side, with each operator', () => {
        for (const [name, kind] of FIELD_KINDS) {
            for (const operator of ['eq', 'gt', 'gte', 'lt', 'lte']) {
                const literal = LITERALS[kind]
                expect(translateWhere(call(operator, ref(name), value(literal)), things), `${operator}(${name}, ${literal})`).toEqual({ [operator]: [{ field: name }, { value: literal }] })
                expect(translateWhere(call(operator, value(literal), ref(name)), things), `${operator}(${literal}, ${name})`).toEqual({ [operator]: [{ value: literal }, { field: name }] })
            }
            expect(translateWhere(call('in', ref(name), value([LITERALS[kind], null])), things)).toEqual({ in: [{ field: name }, [{ value: LITERALS[kind] }]] })
        }
    })

    it('refuses a field compared with a literal of another kind with kind_mismatch, and names the field, the operator and the two kinds', () => {
        let count = 0
        for (const [name, kind] of FIELD_KINDS) {
            for (const [other, literal] of Object.entries(LITERALS).filter(([other]) => other !== kind)) {
                for (const operator of ['eq', 'gt', 'gte', 'lt', 'lte']) {
                    for (const [label, where] of [
                        [`${operator}(${name}, ${literal})`, call(operator, ref(name), value(literal))],
                        [`${operator}(${literal}, ${name})`, call(operator, value(literal), ref(name))],
                        [`not(${operator}(${name}, ${literal}))`, call('not', call(operator, ref(name), value(literal)))],
                        [`or(.., ${operator}(${name}, ${literal}))`, call('or', call('isNull', ref('title')), call(operator, ref(name), value(literal)))],
                    ] as const) {
                        const error = refusalOf(where)
                        expect(error?.code, label).toBe('kind_mismatch')
                        expect(error?.message, label).toContain(`the ${kind} field "${name}"`)
                        expect(error?.message, label).toContain(`a ${other} literal`)
                        expect(error?.message, label).toContain(` ${operator}`)
                        count += 1
                    }
                }
            }
        }
        expect(count).toBe(FIELD_KINDS.length * 2 * 5 * 4)
    })

    it('refuses inArray when an item of the list is of another kind than the field, and accepts null and undefined items', () => {
        const error = refusalOf(call('in', ref('count'), value([1, 2, 'three'])))
        expect(error?.code).toBe('kind_mismatch')
        expect(error?.message).toContain('the number field "count"')
        expect(error?.message).toContain('a text literal')
        expect(error?.message).toContain('inArray')
        expect(refusalOf(call('not', call('in', ref('done'), value([true, 0]))))?.code).toBe('kind_mismatch')
        expect(refusalOf(call('in', ref('title'), value(['a', false])))?.code).toBe('kind_mismatch')
        expect(translateWhere(call('in', ref('count'), value([1, null, undefined, 2])), things)).toEqual({ in: [{ field: 'count' }, [{ value: 1 }, { value: 2 }]] })
    })

    it('refuses two fields of two kinds, and accepts two fields of one kind (text and relation, number and date)', () => {
        for (const [a, b, kindA, kindB] of [
            ['title', 'count', 'text', 'number'],
            ['done', 'score', 'boolean', 'number'],
            ['state', 'done', 'text', 'boolean'],
        ] as const) {
            const error = refusalOf(call('lt', ref(a), ref(b)))
            expect(error?.code, `${a} ${b}`).toBe('kind_mismatch')
            expect(error?.message).toContain(`the ${kindA} field "${a}"`)
            expect(error?.message).toContain(`the ${kindB} field "${b}"`)
        }
        expect(translateWhere(call('eq', ref('title'), ref('owner')), things)).toEqual({ eq: [{ field: 'title' }, { field: 'owner' }] })
        expect(translateWhere(call('gt', ref('due'), ref('count')), things)).toEqual({ gt: [{ field: 'due' }, { field: 'count' }] })
    })

    it('refuses two literals of two kinds, and folds two literals of one kind by the server rules', () => {
        for (const [a, b] of [
            [true, 1],
            ['1', 0],
            [true, ''],
            [0, 'a'],
        ] as const) {
            for (const operator of ['eq', 'gt', 'gte']) {
                const error = refusalOf(call('and', call('eq', ref('title'), value('x')), call(operator, value(a), value(b))))
                expect(error?.code, `${operator}(${a}, ${b})`).toBe('kind_mismatch')
                expect(error?.message).toContain(`a ${typeof a === 'string' ? 'text' : typeof a} literal`)
            }
        }
        expect(translateWhere(call('eq', value(1), value(1)), things)).toEqual({ and: [] })
        expect(translateWhere(call('gt', value(true), value(false)), things)).toEqual({ and: [] })
        expect(translateWhere(call('not', call('lt', value('b'), value('a'))), things)).toEqual({ not: { or: [] } })
    })

    it('refuses a field that the schema does not have, and a json field, with unsupported_expression', () => {
        for (const where of [
            call('eq', ref('missing'), value('x')),
            call('isNull', ref('missing')),
            call('in', ref('missing'), value(['x'])),
            call('eq', ref('title'), ref('missing')),
            call('eq', ref('data'), value(1)),
            call('isNull', ref('data')),
        ]) {
            const error = refusalOf(where)
            expect(error?.code).toBe('unsupported_expression')
            expect(error?.message).toMatch(/"missing"|"data"/)
        }
    })
})

// A run-time `undefined` (a variable with no value) folds as a null literal: by the number of `not` above it.
describe('translateWhere and undefined', () => {
    const title: IR.BasicExpression = new IR.PropRef(['title'])
    const owner: IR.BasicExpression = new IR.PropRef(['owner'])
    const value = (literal: unknown) => new IR.Value(literal)
    const call = (name: string, ...args: IR.BasicExpression[]) => new IR.Func(name, args)
    const titleNode: Expr = { field: 'title' }
    const notes = schema.notes.compiled

    it('folds a comparison with undefined, by each operator and on each side, to false, and under not to true', () => {
        for (const operator of ['eq', 'gt', 'gte', 'lt', 'lte']) {
            for (const [label, where] of [
                ['f, undefined', call(operator, title, value(undefined))],
                ['undefined, f', call(operator, value(undefined), title)],
                ['undefined, undefined', call(operator, value(undefined), value(undefined))],
                ['literal, undefined', call(operator, value('x'), value(undefined))],
                ['null, undefined', call(operator, value(null), value(undefined))],
            ] as const) {
                expect(translateWhere(where, notes), `${operator}(${label})`).toEqual({ or: [] })
                expect(translateWhere(call('not', where), notes), `not(${operator}(${label}))`).toEqual({ not: { and: [] } })
                expect(translateWhere(call('not', call('not', where)), notes), `not(not(${operator}(${label})))`).toEqual({ not: { not: { or: [] } } })
            }
        }
    })

    it('folds undefined inside and and or by the polarity of its place', () => {
        const isX: Expr = { eq: [titleNode, { value: 'x' }] }
        const cases: [string, IR.BasicExpression, Expr][] = [
            ['and(eq(f, x), eq(g, undefined))', call('and', call('eq', title, value('x')), call('eq', owner, value(undefined))), { and: [isX, { or: [] }] }],
            ['or(eq(f, x), eq(g, undefined))', call('or', call('eq', title, value('x')), call('eq', owner, value(undefined))), { or: [isX, { or: [] }] }],
            ['not(and(eq(f, x), eq(g, undefined)))', call('not', call('and', call('eq', title, value('x')), call('eq', owner, value(undefined)))), { not: { and: [isX, { and: [] }] } }],
            ['not(or(eq(f, x), gt(undefined, g)))', call('not', call('or', call('eq', title, value('x')), call('gt', value(undefined), owner))), { not: { or: [isX, { and: [] }] } }],
            ['or(not(eq(f, undefined)), isNull(f))', call('or', call('not', call('eq', title, value(undefined))), call('isNull', title)), { or: [{ not: { and: [] } }, { isNull: titleNode }] }],
        ]
        for (const [name, where, expected] of cases) {
            expect(translateWhere(where, notes), name).toEqual(expected)
        }
    })

    it('drops an undefined item of an inArray list, and reads an undefined or null list as the empty list', () => {
        expect(translateWhere(call('in', title, value(['x', undefined])), notes)).toEqual({ in: [titleNode, [{ value: 'x' }]] })
        expect(translateWhere(call('not', call('in', title, value(['x', undefined, null]))), notes)).toEqual({ not: { in: [titleNode, [{ value: 'x' }]] } })
        expect(translateWhere(call('in', title, value([undefined])), notes)).toEqual({ in: [titleNode, []] })
        for (const list of [undefined, null]) {
            expect(translateWhere(call('in', title, value(list)), notes), String(list)).toEqual({ in: [titleNode, []] })
            expect(translateWhere(call('not', call('in', title, value(list))), notes), `not ${String(list)}`).toEqual({ not: { in: [titleNode, []] } })
        }
    })
})

describe('holds', () => {
    const title = (value: Scalar | undefined): Record<string, Scalar> => (value === undefined ? {} : { title: value })
    const field: Expr = { field: 'title' }

    it('is three-valued: a comparison with a null field is unknown, and not of unknown is not true', () => {
        const notX: Expr = { ne: [field, { value: 'x' }] }
        expect([title('y'), title('x'), title(null), title(undefined)].map((row) => holds(notX, row))).toEqual([true, false, false, false])
        const isX: Expr = { eq: [field, { value: 'x' }] }
        expect([title('y'), title('x'), title(null)].map((row) => holds({ not: isX }, row))).toEqual([true, false, false])
        expect(holds({ not: { gt: [field, { value: 'a' }] } }, title(null))).toBe(false)
        expect(holds({ eq: [field, { field: 'other' }] }, { title: null, other: null })).toBe(false)
        expect(holds({ or: [isX, { isNull: field }] }, title(null))).toBe(true)
        expect(holds({ and: [isX, { or: [] }] }, title(null))).toBe(false)
        expect(holds({ not: { and: [isX, { or: [] }] } }, title(null))).toBe(true)
        expect(holds({ not: { and: [isX, { and: [] }] } }, title(null))).toBe(false)
    })

    it('evaluates isNull as true or false, in, and the folded and and or of none', () => {
        const isNull: Expr = { isNull: field }
        expect([title('a'), title(null), title(undefined)].map((row) => holds(isNull, row))).toEqual([false, true, true])
        expect([title('a'), title(null)].map((row) => holds({ not: isNull }, row))).toEqual([true, false])
        const listed: Expr = { in: [field, [{ value: 'a' }]] }
        expect([title('a'), title(null), title('b')].map((row) => holds(listed, row))).toEqual([true, false, false])
        expect([title('a'), title(null), title('b')].map((row) => holds({ not: listed }, row))).toEqual([false, false, true])
        expect(holds({ not: { in: [field, []] } }, title(null))).toBe(false)
        expect(holds({ not: { in: [field, []] } }, title('a'))).toBe(true)
        expect(holds({ and: [] }, title('a'))).toBe(true)
        expect(holds({ or: [] }, title('a'))).toBe(false)
    })

    it('orders text as the server does, by the bytes of UTF-8, not by the UTF-16 units of JavaScript', () => {
        // U+1F600 is after U+FF5E by code point; its first UTF-16 unit (U+D83D) is before it.
        const throughTilde: Expr = { lte: [field, { value: '\uFF5E' }] }
        expect(holds(throughTilde, title('\u{1F600}'))).toBe(false)
        expect(holds({ gt: [field, { value: '\uFF5E' }] }, title('\u{1F600}'))).toBe(true)
        expect(holds(throughTilde, title('\uFF5E'))).toBe(true)
    })

    it('compares a boolean with a number as the server does: a boolean is the number 0 or 1', () => {
        const flag: Expr = { field: 'flag' }
        expect(holds({ eq: [flag, { value: 1 }] }, { flag: true })).toBe(true)
        expect(holds({ lt: [flag, { value: 1 }] }, { flag: false })).toBe(true)
        expect(holds({ in: [flag, [{ value: 0 }]] }, { flag: false })).toBe(true)
    })
})

// Builders of the IR that core gives `loadSubset` (tests/facts.test.ts records the real loads).
const ref = (name: string) => new IR.PropRef([name])
const val = (value: unknown) => new IR.Value(value)
const fn = (name: string, ...args: IR.BasicExpression[]) => new IR.Func(name, args)
const term = (field: string, direction: 'asc' | 'desc' = 'asc', nulls: 'first' | 'last' = 'first', stringSort?: 'lexical' | 'locale'): IR.OrderByClause => ({
    expression: ref(field),
    compareOptions: stringSort === undefined ? { direction, nulls } : { direction, nulls, stringSort },
})

function refusal(call: () => unknown): FerrobaseError | undefined {
    try {
        call()
    } catch (error) {
        return error instanceof FerrobaseError ? error : undefined
    }
    return undefined
}

describe('translateLoad', () => {
    it('translates an order of one or two plain fields, in both directions and with both nulls', () => {
        expect(translateLoad({ orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 5 })).toEqual({
            where: null,
            orderBy: [{ field: 'title', direction: 'asc', nulls: 'first' }],
            limit: 5,
        })
        expect(translateLoad({ where: fn('eq', ref('private'), val(false)), orderBy: [term('title', 'desc', 'last', 'lexical'), term('owner', 'asc', 'last')], limit: 3 })).toEqual({
            where: { eq: [{ field: 'private' }, { value: false }] },
            orderBy: [
                { field: 'title', direction: 'desc', nulls: 'last' },
                { field: 'owner', direction: 'asc', nulls: 'last' },
            ],
            limit: 3,
        })
        expect(translateLoad({ orderBy: [term('title', 'desc', 'first')] })).toEqual({ where: null, orderBy: [{ field: 'title', direction: 'desc', nulls: 'first' }] })
    })

    it('accepts a term with no stringSort as lexical: core sends one for an order with no limit', () => {
        expect(translateLoad({ orderBy: [term('title')] })).toEqual({ where: null, orderBy: [{ field: 'title', direction: 'asc', nulls: 'first' }] })
    })

    it('refuses a locale or a custom text order with unsupported_order, and names the field', () => {
        const locale = refusal(() => translateLoad({ orderBy: [term('owner'), term('title', 'asc', 'first', 'locale')], limit: 5 }))
        expect(locale?.code).toBe('unsupported_order')
        expect(locale?.message).toContain('"title"')
        const custom: IR.OrderByClause = { expression: ref('title'), compareOptions: { direction: 'asc', nulls: 'first', stringSort: 'custom', compare: (a, b) => a.localeCompare(b) } }
        const refused = refusal(() => translateLoad({ orderBy: [custom], limit: 5 }))
        expect(refused?.code).toBe('unsupported_order')
        expect(refused?.message).toContain('"title"')
    })

    it('refuses a term that is not one field with unsupported_order', () => {
        const upper: IR.OrderByClause = { expression: fn('upper', ref('title')), compareOptions: { direction: 'asc', nulls: 'first', stringSort: 'lexical' } }
        expect(refusal(() => translateLoad({ orderBy: [upper], limit: 5 }))?.code).toBe('unsupported_order')
        const nested: IR.OrderByClause = { expression: new IR.PropRef(['note', 'title']), compareOptions: { direction: 'asc', nulls: 'first' } }
        expect(refusal(() => translateLoad({ orderBy: [nested] }))?.code).toBe('unsupported_order')
    })

    it('an offset with no cursor gives a limit of offset + limit, also above 1000 (a chain of windows serves it)', () => {
        expect(translateLoad({ orderBy: [term('title')], offset: 10, limit: 5 })).toMatchObject({ limit: 15 })
        expect(translateLoad({ orderBy: [term('title')], offset: 0, limit: 1000 })).toMatchObject({ limit: 1000 })
        expect(translateLoad({ orderBy: [term('title')], offset: 996, limit: 5 })).toMatchObject({ limit: 1001 })
        expect(translateLoad({ orderBy: [term('title')], limit: 1001 })).toMatchObject({ limit: 1001 })
    })

    it('a cursor load adds whereFrom (never whereCurrent) to where and keeps its own limit; its offset is ignored', () => {
        const cursor = { whereFrom: fn('gt', ref('title'), val('g')), whereCurrent: fn('eq', ref('title'), val('g')) }
        expect(translateLoad({ orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 5, offset: 5, cursor })).toEqual({
            where: { gt: [{ field: 'title' }, { value: 'g' }] },
            orderBy: [{ field: 'title', direction: 'asc', nulls: 'first' }],
            limit: 5,
        })
        expect(translateLoad({ where: fn('eq', ref('private'), val(false)), orderBy: [term('title')], limit: 7, offset: 900, cursor })).toEqual({
            where: { and: [{ eq: [{ field: 'private' }, { value: false }] }, { gt: [{ field: 'title' }, { value: 'g' }] }] },
            orderBy: [{ field: 'title', direction: 'asc', nulls: 'first' }],
            limit: 7,
        })
    })

    it('a cursor load with no limit gives no limit', () => {
        const cursor = { whereFrom: fn('gt', ref('title'), val('g')), whereCurrent: fn('eq', ref('title'), val('g')) }
        expect(translateLoad({ orderBy: [term('title')], cursor })).toEqual({ where: { gt: [{ field: 'title' }, { value: 'g' }] }, orderBy: [{ field: 'title', direction: 'asc', nulls: 'first' }] })
    })

    it('isNull and isUndefined become the isNull node, also in the cursor of a nulls-last order', () => {
        expect(translateLoad({ where: fn('isNull', ref('title')) })).toEqual({ where: { isNull: { field: 'title' } } })
        expect(translateWhere(fn('isUndefined', ref('title')))).toEqual({ isNull: { field: 'title' } })
        const whereFrom = fn('or', fn('gt', ref('title'), val('g')), fn('or', fn('isNull', ref('title')), fn('isUndefined', ref('title'))))
        expect(translateLoad({ orderBy: [term('title', 'asc', 'last')], limit: 2, cursor: { whereFrom, whereCurrent: fn('eq', ref('title'), val('g')) } }).where).toEqual({
            or: [{ gt: [{ field: 'title' }, { value: 'g' }] }, { or: [{ isNull: { field: 'title' } }, { isNull: { field: 'title' } }] }],
        })
    })

    it('a limit or an offset without orderBy never reaches the wire', () => {
        expect(translateLoad({ where: fn('eq', ref('private'), val(false)), limit: 5, offset: 3 })).toEqual({ where: { eq: [{ field: 'private' }, { value: false }] } })
    })
})

describe('tieOf', () => {
    it('finds eq(f, v) and and(w, eq(f, v)) in a load with no order', () => {
        expect(tieOf({ where: fn('eq', ref('title'), val('e')) })).toEqual({ where: null, field: 'title', value: 'e' })
        expect(tieOf({ where: fn('and', fn('eq', ref('private'), val(false)), fn('eq', ref('title'), val('m'))), refetch: true })).toEqual({
            where: { eq: [{ field: 'private' }, { value: false }] },
            field: 'title',
            value: 'm',
        })
    })

    it('finds nothing else', () => {
        const eqTitle = fn('eq', ref('title'), val('e'))
        for (const options of [
            {},
            { where: fn('gt', ref('title'), val('e')) },
            { where: fn('eq', val('e'), ref('title')) },
            { where: fn('eq', fn('upper', ref('title')), val('E')) },
            { where: fn('eq', ref('title'), ref('owner')) },
            { where: fn('or', eqTitle, eqTitle) },
            { where: fn('and', eqTitle, fn('gt', ref('title'), val('a'))) },
            { where: fn('and', fn('eq', ref('private'), val(false)), fn('eq', ref('owner'), val(testId('alice'))), eqTitle) },
            { where: eqTitle, orderBy: [term('title')] },
            { where: eqTitle, orderBy: [term('title')], limit: 5, cursor: { whereFrom: fn('gt', ref('title'), val('a')), whereCurrent: fn('eq', ref('title'), val('a')) } },
        ]) {
            expect(tieOf(options)).toBeNull()
        }
    })
})

describe('ordered loads on a fake socket', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    type SyncParams = Parameters<ReturnType<typeof ferrobaseCollection<typeof schema.notes>>['sync']['sync']>[0]

    interface Deferred {
        promise: Promise<void>
        resolve(): void
    }

    function deferred(): Deferred {
        let resolve = () => {}
        const promise = new Promise<void>((done) => {
            resolve = done
        })
        return { promise, resolve }
    }

    // The adapter's `sync` called by the test, with a commit whose receipt the test can hold back.
    function adapter(options: { holdCommits?: boolean } = {}) {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        const socket = fakes.sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(ready())
        const receipts: Deferred[] = []
        const written: unknown[] = []
        const storeBase = new Map<string, unknown>()
        const params = {
            // The adapter reads the rows that the store holds (`base`); this store applies each write at once.
            collection: { base: storeBase, _state: { pendingSyncedTransactions: [], optimisticUpserts: new Map(), optimisticDeletes: new Set() } },
            begin: () => {},
            write: (message: unknown) => {
                written.push(message)
                applyToBase(storeBase, message)
            },
            commit: () => {
                if (!options.holdCommits) return true
                const receipt = deferred()
                receipts.push(receipt)
                return receipt.promise
            },
            markReady: () => {},
            reportError: () => {},
            reportHealthy: () => {},
        } as unknown as SyncParams
        const result = ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }).sync.sync(params)
        if (typeof result !== 'object' || result === null || !result.loadSubset || !result.unloadSubset) throw new Error('the adapter returns no loadSubset')
        const { loadSubset, unloadSubset } = result
        const subs = () => socket.frames().filter((frame) => frame.t === 'sub') as unknown as { id: string; where: Condition | null; orderBy?: unknown; limit?: number; until?: unknown }[]
        const unsubs = () => socket.frames().filter((frame) => frame.t === 'unsub').map((frame) => frame.id)
        const load = (load: LoadSubsetOptions) => {
            const outcome = loadSubset(load)
            if (outcome === true) throw new Error('loadSubset returned true')
            // As TanStack DB's core does (`trackLoadPromise`): it observes every load that `loadSubset` returns, so
            // that a load which the test does not wait for (the close of the connection rejects it with `offline`)
            // is not an unhandled rejection. A test that waits for the load still gets its outcome.
            outcome.then(
                () => undefined,
                () => undefined
            )
            return outcome
        }
        return { socket, load, unload: unloadSubset, subs, unsubs, receipts, written }
    }

    // A row named `name`: its id is `testId(name)`.
    const titleRow = (name: string, title: string) => ({ id: testId(name), title, private: false, owner: testId('alice'), _version: 1 })
    const window5 = (): LoadSubsetOptions => ({ orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 5, offset: 0 })
    const tie = (value: string, where?: IR.BasicExpression): LoadSubsetOptions => ({ where: where ? fn('and', where, fn('eq', ref('title'), val(value))) : fn('eq', ref('title'), val(value)) })

    // A window with an end holds at least its limit of rows (the server sends `until` only then): rows with the end value
    // fill it to its limit, else the adapter would ask for the missing rows with a further window of its chain.
    async function liveWindow(a: ReturnType<typeof adapter>, load: LoadSubsetOptions, until: string | null, given = [titleRow('n1', 'a')]) {
        const loaded = a.load(load)
        const sub = a.subs().at(-1)
        if (!sub) throw new Error('no sub')
        const fill = until === null ? [] : Array.from({ length: Math.max(0, (sub.limit ?? 0) - given.length) }, (_, index) => titleRow(`fill${index}`, until))
        const rows = [...given, ...fill]
        a.socket.receive(until === null ? { t: 'snapshot', sub: sub.id, rows, seq: 0 } : { t: 'snapshot', sub: sub.id, rows, seq: 0, until: { value: until } })
        await loaded
        return sub
    }

    it('sends the order and the limit of a window, and no sub for a tie load inside its range', async () => {
        const a = adapter()
        const sub = await liveWindow(a, window5(), 'e')
        expect(sub).toEqual({ t: 'sub', id: sub.id, collection: 'notes/notes', where: null, orderBy: [{ field: 'title', direction: 'asc', nulls: 'first' }], limit: 5 })
        await a.load(tie('e'))
        await a.load(tie('c'))
        await a.load(tie('e'))
        expect(a.subs()).toHaveLength(1)
    })

    it('a tie load past the end of the window, or with another where or another first field, sends its own sub', async () => {
        const a = adapter()
        await liveWindow(a, window5(), 'e')
        void a.load(tie('f'))
        expect(a.subs().at(-1)?.where).toEqual({ title: { _eq: 'f' } })
        void a.load(tie('c', fn('eq', ref('private'), val(false))))
        expect(a.subs().at(-1)?.where).toEqual({ _and: [{ private: { _eq: false } }, { title: { _eq: 'c' } }] })
        void a.load({ where: fn('eq', ref('owner'), val(testId('alice'))) })
        expect(a.subs()).toHaveLength(4)
    })

    it('a tie load at or before the cursor value of a cursor window sends its own sub; one after it and at or before the end does not', async () => {
        const a = adapter()
        const cursor = { whereFrom: fn('gt', ref('title'), val('g')), whereCurrent: fn('eq', ref('title'), val('g')) }
        const sub = await liveWindow(a, { orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 5, offset: 5, cursor }, 'l', [titleRow('n1', 'h')])
        expect(sub.where).toEqual({ title: { _gt: 'g' } })
        expect(sub.limit).toBe(5)
        await a.load(tie('l'))
        await a.load(tie('h'))
        expect(a.subs()).toHaveLength(1)
        void a.load(tie('g'))
        void a.load(tie('b'))
        void a.load(tie('m'))
        expect(a.subs()).toHaveLength(4)
    })

    it('an open window covers a tie load of any value; a descending window covers the values above its end', async () => {
        const a = adapter()
        await liveWindow(a, { orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 5, offset: 0 }, null)
        await a.load(tie('zzz'))
        expect(a.subs()).toHaveLength(1)
        const b = adapter()
        await liveWindow(b, { orderBy: [term('title', 'desc', 'first', 'lexical')], limit: 5, offset: 0 }, 'p')
        await b.load(tie('t'))
        await b.load(tie('p'))
        expect(b.subs()).toHaveLength(1)
        void b.load(tie('o'))
        expect(b.subs()).toHaveLength(2)
    })

    it('a tie load after the end of the window in the server\'s text order sends its own sub, though JavaScript\'s order puts it before the end', async () => {
        const a = adapter()
        await liveWindow(a, window5(), '\uFF5E')
        void a.load(tie('\u{1F600}'))
        expect(a.subs().at(-1)?.where).toEqual({ title: { _eq: '\u{1F600}' } })
        expect(a.subs()).toHaveLength(2)
    })

    it('a tie load resolves when the window\'s first snapshot has applied, not before', async () => {
        const a = adapter({ holdCommits: true })
        const windowLoad = a.load(window5())
        const sub = a.subs()[0]
        const rows = ['a', 'b', 'c', 'd', 'e'].map((title) => titleRow(`n-${title}`, title))
        a.socket.receive({ t: 'snapshot', sub: sub?.id, rows, seq: 0, until: { value: 'e' } })
        let tieDone = false
        const tieLoad = a.load(tie('e')).then(() => {
            tieDone = true
        })
        await Promise.resolve()
        await Promise.resolve()
        expect(tieDone).toBe(false)
        expect(a.subs()).toHaveLength(1)
        a.receipts[0]?.resolve()
        await windowLoad
        await tieLoad
        expect(tieDone).toBe(true)
    })

    it('the tie load holds a reference on the window: the window ends at the last unload; unload is idempotent', async () => {
        const a = adapter()
        const windowLoad = window5()
        const sub = await liveWindow(a, windowLoad, 'e')
        const tieLoad = tie('e')
        await a.load(tieLoad)
        a.unload(windowLoad)
        expect(a.unsubs()).toEqual([])
        a.unload(tieLoad)
        expect(a.unsubs()).toEqual([sub.id])
        a.unload(tieLoad)
        a.unload(windowLoad)
        expect(a.unsubs()).toEqual([sub.id])
    })

    it('equal loads share one window; a refetch load that the live window holds enough rows for takes a reference and sends no sub', async () => {
        const a = adapter()
        const first = window5()
        const second = window5()
        const sub = await liveWindow(a, first, 'e')
        await a.load(second)
        expect(a.subs()).toHaveLength(1)
        const repair: LoadSubsetOptions = { ...window5(), refetch: true }
        await a.load(repair)
        expect(a.subs()).toHaveLength(1)
        a.unload(first)
        a.unload(second)
        expect(a.unsubs()).toEqual([])
        a.unload(repair)
        expect(a.unsubs()).toEqual([sub.id])
    })

    // A chain of two windows (`a`..`e` with the end `e`, then `f`..`j` with the end `j`), from a load of 10 rows.
    async function twoWindows(a: ReturnType<typeof adapter>) {
        const load: LoadSubsetOptions = { orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 10, offset: 0 }
        const loaded = a.load(load)
        const first = a.subs()[0]
        a.socket.receive({ t: 'snapshot', sub: first?.id, rows: ['a', 'b', 'c', 'd', 'e'].map((title) => titleRow(`n-${title}`, title)), seq: 1, until: { value: 'e' } })
        await waitFor(() => a.subs().length === 2, 'the second window of the chain')
        const second = a.subs()[1]
        expect(second?.where).toEqual({ title: { _gt: 'e' } })
        expect(second?.limit).toBe(5)
        return { load, loaded, first, second }
    }

    it('a load above 100,000 rows fails with unsupported_order and sends no sub', async () => {
        const a = adapter()
        const load: LoadSubsetOptions = { orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 100_001, offset: 0 }
        await expect(a.load(load)).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_order')
        expect(a.subs()).toEqual([])
    })

    it('a refused window of a chain rejects its load and ends the windows that the load opened', async () => {
        const a = adapter()
        const { load, loaded, first, second } = await twoWindows(a)
        a.socket.receive({ t: 'error', code: 'too_many_subscriptions', message: 'a connection holds at most 100 subscriptions', id: second?.id })
        await expect(loaded).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'too_many_subscriptions')
        await waitFor(() => a.unsubs().includes(first?.id ?? ''), 'the first window to end')
        // Core's later unload of the failed load does nothing.
        expect(() => a.unload(load)).not.toThrow()
        expect(a.unsubs()).toEqual([first?.id])
    })

    it('an unload while the load waits for a new window ends that window and the ones it took; the load settles', async () => {
        const a = adapter()
        const { load, loaded, first, second } = await twoWindows(a)
        a.unload(load)
        await loaded
        expect([...a.unsubs()].sort()).toEqual([first?.id, second?.id].sort())
    })

    it('a load that waits for a new window keeps the windows it counted: an unload of another load meanwhile ends none', async () => {
        const a = adapter()
        const small: LoadSubsetOptions = { orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 5, offset: 0 }
        const first = await liveWindow(a, small, 'e', ['a', 'b', 'c', 'd', 'e'].map((title) => titleRow(`n-${title}`, title)))
        const big: LoadSubsetOptions = { ...small, limit: 10 }
        const loaded = a.load(big)
        const second = a.subs()[1]
        expect(second?.where).toEqual({ title: { _gt: 'e' } })
        a.unload(small)
        a.socket.receive({ t: 'snapshot', sub: second?.id, rows: ['f', 'g', 'h', 'i', 'j'].map((title) => titleRow(`n-${title}`, title)), seq: 1, until: { value: 'j' } })
        await loaded
        expect(a.unsubs()).toEqual([])
        expect(a.subs().map((frame) => frame.id)).toEqual([first.id, second?.id])
    })

    it('after a pass that throws, the windows of a chain subscribe again with their ends, not their limits', async () => {
        const a = adapter()
        const { loaded, second } = await twoWindows(a)
        a.socket.receive({ t: 'snapshot', sub: second?.id, rows: ['f', 'g', 'h', 'i', 'j'].map((title) => titleRow(`n-${title}`, title)), seq: 1, until: { value: 'j' } })
        await loaded
        const before = a.subs().length
        // A row with no `_version` makes the pass throw: the collection subscribes each subset again.
        const { _version: _, ...noVersion } = titleRow('n-c2', 'c2')
        a.socket.receive({ t: 'change', sub: a.subs()[0]?.id, seq: 2, event: 'insert', row: noVersion })
        a.socket.receive({ t: 'commit', seq: 2 })
        await waitFor(() => a.subs().length === before + 2, 'the two windows to subscribe again')
        const again = a.subs().slice(before)
        expect(again.map((frame) => [frame.where, frame.limit, frame.until])).toEqual([
            [null, undefined, { value: 'e' }],
            [{ title: { _gt: 'e' } }, undefined, { value: 'j' }],
        ])
    })

    it('a load of more rows than the windows hold adds a window after the end of the last one; a load above 1000 rows is a chain of windows of at most 1000', async () => {
        const a = adapter()
        const rows = (from: number, count: number, prefix: string) => Array.from({ length: count }, (_, index) => titleRow(`${prefix}${index}`, `t${String(from + index).padStart(5, '0')}`))
        const big: LoadSubsetOptions = { orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 1500, offset: 0 }
        const loaded = a.load(big)
        const firstSub = a.subs()[0]
        expect(firstSub?.limit).toBe(1000)
        expect(firstSub?.where).toBeNull()
        a.socket.receive({ t: 'snapshot', sub: firstSub?.id, rows: rows(0, 1000, 'a'), seq: 0, until: { value: 't00999' } })
        await waitFor(() => a.subs().length === 2, 'the second window of the chain')
        const secondSub = a.subs()[1]
        expect(secondSub?.limit).toBe(500)
        expect(secondSub?.where).toEqual({ title: { _gt: 't00999' } })
        a.socket.receive({ t: 'snapshot', sub: secondSub?.id, rows: rows(1000, 500, 'b'), seq: 0, until: { value: 't01499' } })
        await loaded
        expect(a.subs()).toHaveLength(2)
        // A page after the end: a cursor load whose rows the chain lacks. It reads ahead by the rows the chain holds, at most 1000.
        const page: LoadSubsetOptions = { orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 50, offset: 1500, cursor: { whereFrom: fn('gt', ref('title'), val('t01499')), whereCurrent: fn('eq', ref('title'), val('t01499')) } }
        const paged = a.load(page)
        const thirdSub = a.subs()[2]
        expect(thirdSub?.limit).toBe(1000)
        expect(thirdSub?.where).toEqual({ title: { _gt: 't01499' } })
        a.socket.receive({ t: 'snapshot', sub: thirdSub?.id, rows: rows(1500, 20, 'c'), seq: 0 })
        // Fewer rows than the limit: the window is open, so the chain holds every later row.
        await paged
        const tail: LoadSubsetOptions = { ...page, cursor: { whereFrom: fn('gt', ref('title'), val('t01510')), whereCurrent: fn('eq', ref('title'), val('t01510')) } }
        await a.load(tail)
        expect(a.subs()).toHaveLength(3)
        // An unordered load of the same where (core's full-source read) is covered by the chain that reaches the end.
        await a.load({})
        expect(a.subs()).toHaveLength(3)
    })

    it('a load whose order cannot be sent rejects with unsupported_order and sends nothing; its unload does nothing', async () => {
        const a = adapter()
        const load: LoadSubsetOptions = { orderBy: [term('title', 'asc', 'first', 'locale')], limit: 5 }
        await expect(a.load(load)).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_order')
        expect(() => a.unload(load)).not.toThrow()
        expect(a.subs()).toEqual([])
    })

    it('a window that the server refuses rejects its load with the server\'s code', async () => {
        const a = adapter()
        const load: LoadSubsetOptions = { orderBy: [term('title'), term('owner'), term('private'), term('id')], limit: 5 }
        const loaded = a.load(load)
        a.socket.receive({ t: 'error', code: 'invalid_order', message: 'invalid order: more than 3 terms', id: a.subs()[0]?.id })
        await expect(loaded).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_order')
        expect(() => a.unload(load)).not.toThrow()
    })

    it('a new load whose equal demand has a failed subset does not join it: it sends its own sub', async () => {
        const a = adapter()
        const first = window5()
        const sub = await liveWindow(a, first, 'e')
        // The server ends the window after its first snapshot: the subset keeps its rows, and it has failed.
        a.socket.receive({ t: 'error', code: 'too_many_rows', message: 'too many rows', id: sub.id })
        const second = a.load(window5())
        expect(a.subs()).toHaveLength(2)
        const fresh = a.subs()[1]
        a.socket.receive({ t: 'snapshot', sub: fresh?.id, rows: ['a', 'b', 'c', 'd', 'e'].map((title) => titleRow(`m-${title}`, title)), seq: 0, until: { value: 'e' } })
        await second
        // The end of the failed subset does not end the new one.
        a.unload(first)
        expect(a.unsubs()).toEqual([])
    })

    it('a load that is unloaded before its first snapshot settles: isLoadingSubset turns false, and a late snapshot writes no row', async () => {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        const socket = fakes.sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(ready())
        const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
        const view = createLiveQueryCollection((q) => q.from({ note: notes }))
        void view.preload()
        await waitFor(() => socket.frames().some((frame) => frame.t === 'sub'), 'the sub frame')
        const sub = socket.frames().find((frame) => frame.t === 'sub')
        expect(notes.isLoadingSubset).toBe(true)
        await view.cleanup()
        await waitFor(() => socket.frames().some((frame) => frame.t === 'unsub'), 'the unsub frame')
        socket.receive({ t: 'snapshot', sub: sub?.id, rows: [{ id: testId('n1'), title: 'a', private: false, owner: testId('alice'), _version: 1 }], seq: 0 })
        await waitFor(() => !notes.isLoadingSubset, 'the abandoned load to settle')
        expect(notes.size).toBe(0)
    })

    it('a query that joins a shared window after a delete inside it reaches the full limit: core asks for the missing row by a cursor load', async () => {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        const socket = fakes.sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(ready())
        const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
        const window5 = () =>
            createLiveQueryCollection((q) =>
                q
                    .from({ note: notes })
                    .orderBy(({ note }) => note.title)
                    .limit(5)
            )
        const titlesOf = (live: ReturnType<typeof window5>) => live.toArray.map((row) => row.title).join(' ')
        const subs = () => socket.frames().filter((frame) => frame.t === 'sub') as unknown as { id: string; where: Condition | null; limit?: number }[]
        const first = window5()
        const second = window5()
        const loading = Promise.all([first.preload(), second.preload()])
        await waitFor(() => subs().length === 1, 'the window sub')
        const shared = subs()[0]
        socket.receive({ t: 'snapshot', sub: shared?.id, rows: ['a', 'b', 'c', 'd', 'e'].map((title) => titleRow(`n-${title}`, title)), seq: 1, until: { value: 'e' } })
        await loading
        expect([titlesOf(first), titlesOf(second)]).toEqual(['a b c d e', 'a b c d e'])
        expect(subs()).toHaveLength(1)

        // A delete inside the window: both queries start a repair (fact E). The live window holds 4 rows, so the first
        // repair adds one window after its end, which reads ahead by the rows the chain holds (4); the second repair
        // waits for it and then needs no sub. The extension gets no answer yet.
        socket.receive({ t: 'change', sub: shared?.id, seq: 2, event: 'delete', id: testId('n-c') })
        socket.receive({ t: 'commit', seq: 2 })
        await waitFor(() => subs().length === 2, 'the sub of the repair')
        const extension = subs()[1]
        expect(extension?.where).toEqual({ title: { _gt: 'e' } })
        expect(extension?.limit).toBe(4)
        const third = window5()
        void third.preload()
        socket.receive({ t: 'snapshot', sub: extension?.id, rows: ['f', 'g', 'h', 'i'].map((title) => titleRow(`n-${title}`, title)), seq: 2, until: { value: 'i' } })
        for (const live of [first, second, third]) {
            await waitFor(() => titlesOf(live) === 'a b d e f', `each query to show "a b d e f" (it shows "${titlesOf(live)}")`)
        }
        expect(subs()).toHaveLength(2)
    })

    describe('after a reconnect', () => {
        const SESSION = 'a'.repeat(32)

        afterEach(() => {
            vi.useRealTimers()
        })

        // The adapter's `sync` with every call to the store in one log, on a connection whose sockets the
        // test opens. Back-off jitter is 0.5: each back-off is its list value.
        function reconnectable() {
            vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
            const fakes = fakeSockets()
            const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, random: () => 0.5 })
            connections.push(connection)
            const socket = (index: number) => {
                const found = fakes.sockets[index]
                if (!found) throw new Error(`no socket ${index}`)
                return found
            }
            socket(0).fireOpen()
            socket(0).receive(ready(0, SESSION))
            const log: unknown[] = []
            const storeBase = new Map<string, unknown>()
            const errors: { reported: unknown[]; healthy: unknown[] } = { reported: [], healthy: [] }
            const params = {
                collection: { base: storeBase, _state: { pendingSyncedTransactions: [], optimisticUpserts: new Map(), optimisticDeletes: new Set() } },
                begin: () => log.push('begin'),
                write: (message: { type: string; key?: string; value?: { id: string } }) => {
                    log.push(`${message.type} ${message.key ?? message.value?.id}`)
                    applyToBase(storeBase, message)
                },
                commit: () => {
                    log.push('commit')
                    return true
                },
                markReady: () => {},
                reportError: (error: unknown) => errors.reported.push(error),
                reportHealthy: (error: unknown) => errors.healthy.push(error),
            } as unknown as SyncParams
            const result = ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }).sync.sync(params)
            if (typeof result !== 'object' || result === null || !result.loadSubset || !result.unloadSubset) throw new Error('the adapter returns no loadSubset')
            const { loadSubset, unloadSubset } = result
            const subsOn = (index: number) => socket(index).frames().filter((frame) => frame.t === 'sub') as unknown as { id: string; where: Condition | null; limit?: number; until?: unknown; since?: number }[]
            const load = (options: LoadSubsetOptions) => {
                const outcome = loadSubset(options)
                if (outcome === true) throw new Error('loadSubset returned true')
                return outcome
            }
            // Closes socket `from` and answers the hello of the next one.
            const reconnect = (from: number, resumed = true, seq = 10) => {
                socket(from).fireClose()
                vi.advanceTimersByTime(250)
                socket(from + 1).fireOpen()
                socket(from + 1).receive(ready(seq, SESSION, resumed))
                return socket(from + 1)
            }
            return { socket, load, unload: unloadSubset, subsOn, reconnect, log, errors }
        }

        // The row named `name` of the user named `owner`: its id is `testId(name)` and its owner `testId(owner)`.
        const owned = (name: string, owner: string, isPrivate = false) => ({ id: testId(name), title: name, private: isPrivate, owner: testId(owner), _version: 1 })

        it('a delta is one begin and commit: its rows upsert, a deleted id leaves only when no other subset holds it', async () => {
            const a = reconnectable()
            const publicLoad: LoadSubsetOptions = { where: fn('eq', ref('private'), val(false)) }
            const aliceLoad: LoadSubsetOptions = { where: fn('eq', ref('owner'), val(testId('alice'))) }
            const loadedPublic = a.load(publicLoad)
            const loadedAlice = a.load(aliceLoad)
            const [publicSub, aliceSub] = a.subsOn(0)
            // n1 is in both subsets; n2 only in the public one; n3 only in alice's.
            a.socket(0).receive({ t: 'snapshot', sub: publicSub?.id, rows: [owned('n1', 'alice'), owned('n2', 'bob')], seq: 2 })
            a.socket(0).receive({ t: 'snapshot', sub: aliceSub?.id, rows: [owned('n1', 'alice'), owned('n3', 'alice', true)], seq: 2 })
            await Promise.all([loadedPublic, loadedAlice])
            a.log.length = 0

            const second = a.reconnect(0)
            const [publicAgain, aliceAgain] = a.subsOn(1)
            expect([publicAgain?.since, aliceAgain?.since]).toEqual([2, 2])
            // n1 became private while the client was away: it leaves the public subset, and stays for alice.
            second.receive({ t: 'delta', sub: publicAgain?.id, since: 2, seq: 5, rows: [owned('n2', 'bob'), owned('n4', 'bob')], deletes: [testId('n1'), testId('n3'), testId('n9')] })
            expect(a.log).toEqual(['begin', `update ${testId('n2')}`, `insert ${testId('n4')}`, 'commit'])
            a.log.length = 0
            second.receive({ t: 'delta', sub: aliceAgain?.id, since: 2, seq: 5, rows: [owned('n1', 'alice', true)], deletes: [testId('n3')] })
            expect(a.log).toEqual(['begin', `update ${testId('n1')}`, `delete ${testId('n3')}`, 'commit'])
            a.log.length = 0
            // n1 now belongs to alice's subset only: its release removes it.
            a.unload(aliceLoad)
            expect(a.log).toEqual(['begin', `delete ${testId('n1')}`, 'commit'])
        })

        it('a load whose first snapshot was pending when the socket closed resolves after the answer on the new socket', async () => {
            const a = reconnectable()
            let done = false
            const loaded = a.load({}).then(() => (done = true))
            const second = a.reconnect(0)
            const again = a.subsOn(1)[0]
            // It never had an answer: no since.
            expect(again).not.toHaveProperty('since')
            await Promise.resolve()
            expect(done).toBe(false)
            second.receive({ t: 'snapshot', sub: again?.id, rows: [owned('n1', 'alice')], seq: 10 })
            await loaded
            expect(a.log).toEqual(['begin', `insert ${testId('n1')}`, 'commit'])
        })

        it('a permanent failure rejects every load whose first snapshot is pending, also one made while the socket was down', async () => {
            const a = reconnectable()
            const pendingLoad = a.load({})
            const pendingRejection = expect(pendingLoad).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_protocol')
            a.socket(0).fireClose()
            const downLoad = a.load({ where: fn('eq', ref('owner'), val(testId('alice'))) })
            const downRejection = expect(downLoad).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'unsupported_protocol')
            vi.advanceTimersByTime(250)
            a.socket(1).fireOpen()
            a.socket(1).receive({ t: 'error', code: 'unsupported_protocol', message: 'this server speaks protocol 2 to 2', supported: { min: 2, max: 2 } })
            await pendingRejection
            await downRejection
        })

        it('a window keeps its until across a reconnect, and its tie loads stay covered: no sub for them, and the tie keeps its reference', async () => {
            const a = reconnectable()
            const windowLoad: LoadSubsetOptions = { orderBy: [term('title', 'asc', 'first', 'lexical')], limit: 5, offset: 0 }
            const loaded = a.load(windowLoad)
            const sub = a.subsOn(0)[0]
            a.socket(0).receive({ t: 'snapshot', sub: sub?.id, rows: ['a', 'b', 'c', 'd', 'e'].map((name) => owned(name, 'alice')), seq: 3, until: { value: 'e' } })
            await loaded
            const tieLoad: LoadSubsetOptions = { where: fn('eq', ref('title'), val('e')) }
            await a.load(tieLoad)
            const second = a.reconnect(0)
            const again = a.subsOn(1)
            expect(again).toHaveLength(1)
            expect(again[0]).toEqual({ t: 'sub', id: again[0]?.id, collection: 'notes/notes', where: null, orderBy: [{ field: 'title', direction: 'asc', nulls: 'first' }], until: { value: 'e' }, since: 3 })
            second.receive({ t: 'delta', sub: again[0]?.id, since: 3, seq: 10, rows: [], deletes: [] })
            // A new tie load inside the range is still covered by the window.
            await a.load({ where: fn('eq', ref('title'), val('c')) })
            expect(a.subsOn(1)).toHaveLength(1)
            // The window ends only when the tie gives its reference back too.
            a.unload(windowLoad)
            expect(second.frames().filter((frame) => frame.t === 'unsub')).toEqual([])
        })

        it('a resumed sub that the server refuses shows in the health as an error, the rows stay, and the end of the demand clears it', async () => {
            const a = reconnectable()
            const plain: LoadSubsetOptions = {}
            const loaded = a.load(plain)
            a.socket(0).receive({ t: 'snapshot', sub: a.subsOn(0)[0]?.id, rows: [owned('n1', 'alice')], seq: 3 })
            await loaded
            a.log.length = 0
            const second = a.reconnect(0)
            const again = a.subsOn(1)[0]
            expect(again?.since).toBe(3)
            second.receive({ t: 'error', code: 'too_many_subscriptions', message: 'a connection holds at most 100 subscriptions', id: again?.id })
            // The health changes in a microtask after the frame.
            await Promise.resolve()
            expect(a.errors.reported.map((error) => (error instanceof FerrobaseError ? error.code : error))).toEqual(['too_many_subscriptions'])
            expect(a.log).toEqual([])
            a.unload(plain)
            await Promise.resolve()
            expect(a.errors.healthy).toEqual(a.errors.reported)
            expect(a.log).toEqual(['begin', `delete ${testId('n1')}`, 'commit'])
        })
    })

    it('the collection options ask core for lexical text order and an eager BasicIndex', () => {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        const options = ferrobaseCollection({ connection, package: 'notes', collection: schema.notes })
        expect(options.defaultStringCollation).toEqual({ stringSort: 'lexical' })
        expect(options.autoIndex).toBe('eager')
        expect(options.defaultIndexType).toBe(BasicIndex)
    })
})

// Applies one sync write to the rows of a fake store, as TanStack DB does at its commit when no mutation persists.
function applyToBase(base: Map<string, unknown>, message: unknown) {
    const change = message as { type: string; key?: string; value?: { id: string } }
    if (change.type === 'delete' && change.key !== undefined) {
        base.delete(change.key)
    } else if (change.value !== undefined) {
        base.set(change.value.id, change.value)
    }
}
