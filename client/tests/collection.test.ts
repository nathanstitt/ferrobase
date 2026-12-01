import { and, createCollection, createLiveQueryCollection, eq, gt, gte, IR, inArray, lt, lte, not, or, upper } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, expectTypeOf, it } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, type Expr, ferrobaseCollection, FerrobaseError, type FerrobaseRow, translateWhere, type WriteOp } from '../src/index.ts'
import { collection, coreSchema, defineSchema, type InferInsert, json } from '../src/schema.ts'
import kinds from './fixtures/kinds/schema.ts'
import { waitFor } from './helpers.ts'
import { Gate } from './sockets.ts'
import { startServer, type TestServer } from './server.ts'

type Note = InferInsert<typeof schema.notes>

describe('ferrobaseCollection', () => {
    let server: TestServer
    const connections: Connection[] = []
    const subscribed: { collection: string; where: Expr | null }[] = []
    // The writes that reached the connection, so that a test can tell a refusal of the client from one of the server.
    const written: WriteOp[][] = []

    function connectionFor(userId: string, gate?: Gate): Connection {
        const real = connect({ url: server.wsUrl, userId, webSocketFactory: gate?.factory })
        connections.push(real)
        return {
            ...real,
            subscribe(collection, where, handlers) {
                subscribed.push({ collection, where })
                return real.subscribe(collection, where, handlers)
            },
            write: (ops, options) => {
                written.push(ops)
                return real.write(ops, options)
            },
            status: () => real.status(),
            close: () => real.close(),
        }
    }

    function notesFor(userId: string, gate?: Gate) {
        return createCollection(ferrobaseCollection({ connection: connectionFor(userId, gate), package: 'notes', collection: schema.notes }))
    }

    function thingsFor(userId: string) {
        return createCollection(ferrobaseCollection({ connection: connectionFor(userId), package: 'kinds', collection: kinds.things }))
    }

    function cardsFor(userId: string) {
        return createCollection(ferrobaseCollection({ connection: connectionFor(userId), package: 'kinds', collection: kinds.cards }))
    }

    function everything(notes: ReturnType<typeof notesFor>) {
        return createLiveQueryCollection((q) => q.from({ note: notes }))
    }

    function newNote(id: string, owner: string, title = `Note ${id}`): Note {
        return { id, title, private: false, owner }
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
        const bobsView = everything(bob)
        const alicesView = everything(alice)
        await bobsView.preload()
        await alicesView.preload()
        expect(bobsView.toArray).toEqual([])

        await alice.insert(newNote('n1', 'alice')).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see the note')
        expect(bobsView.toArray[0]).toMatchObject({ id: 'n1', owner: 'alice' })

        await alice.update('n1', (draft) => {
            draft.title = 'Renamed'
        }).isPersisted.promise
        await waitFor(() => bobsView.toArray[0]?.title === 'Renamed', 'bob to see the new title')

        await alice.delete('n1').isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 0, 'bob to see the delete')
    })

    it('an optimistic insert shows at once and stays after the server confirms it', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert(newNote('n1', 'alice'))
        expect(view.toArray.map((row) => row.id)).toEqual(['n1'])

        await transaction.isPersisted.promise
        expect(view.toArray).toHaveLength(1)
        expect(view.toArray[0]).toMatchObject({ id: 'n1', title: 'Note n1' })
        // The row now comes from the server, so it carries the server's version.
        expect(view.toArray[0]).toHaveProperty('_version')
    })

    it('an insert that the hook rejects leaves the collection', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert(newNote('n1', 'alice', '   '))
        expect(view.toArray).toHaveLength(1)
        await expect(transaction.isPersisted.promise).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'hook_rejected'
        )
        expect(view.toArray).toHaveLength(0)
    })

    it('an insert with a value that is not a scalar rejects with invalid_row and leaves the collection', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert({ ...newNote('n1', 'alice'), title: [] as unknown as string })
        expect(view.toArray).toHaveLength(1)
        await expect(transaction.isPersisted.promise).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_row'
        )
        expect(view.toArray).toHaveLength(0)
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
                    eq(note.owner, 'alice')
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
                    { eq: [{ field: 'owner' }, { value: 'alice' }] },
                ],
            },
        ])
    })

    it('inArray reaches the server as in, gives the rows in the list and stays live when a row enters the list', async () => {
        const alice = notesFor('alice')
        await everything(alice).preload()
        await alice.insert(newNote('n1', 'alice', 'Keep')).isPersisted.promise
        await alice.insert(newNote('n2', 'alice', 'Other')).isPersisted.promise
        const bob = notesFor('bob')
        const listed = createLiveQueryCollection((q) => q.from({ note: bob }).where(({ note }) => inArray(note.title, ['Keep', 'Also'])))
        await listed.preload()
        expect(subscribed.at(-1)).toEqual({ collection: 'notes/notes', where: { in: [{ field: 'title' }, [{ value: 'Keep' }, { value: 'Also' }]] } })
        await waitFor(() => listed.toArray.length === 1, 'the note in the list')
        expect(listed.toArray.map((row) => row.id)).toEqual(['n1'])

        await alice.insert(newNote('n3', 'alice', 'Also')).isPersisted.promise
        await waitFor(() => listed.toArray.length === 2, 'a new note in the list')
        await alice.update('n2', (draft) => {
            draft.title = 'Keep'
        }).isPersisted.promise
        await waitFor(() => listed.toArray.length === 3, 'a note that enters the list')
        await alice.update('n1', (draft) => {
            draft.title = 'Gone'
        }).isPersisted.promise
        await waitFor(() => listed.toArray.length === 2, 'a note that leaves the list')
        expect(listed.toArray.map((row) => row.id).sort()).toEqual(['n2', 'n3'])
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

    it('a filtered view drops a row that leaves the filter while an unfiltered view keeps it', async () => {
        const alice = notesFor('alice')
        const bob = notesFor('bob')
        const alicesView = everything(alice)
        await alicesView.preload()
        const everyNote = everything(bob)
        const kept = createLiveQueryCollection((q) =>
            q.from({ note: bob }).where(({ note }) => eq(note.title, 'Keep'))
        )
        await everyNote.preload()
        await kept.preload()

        await alice.insert(newNote('n1', 'alice', 'Keep')).isPersisted.promise
        await alice.insert(newNote('n2', 'alice', 'Other')).isPersisted.promise
        await waitFor(() => everyNote.toArray.length === 2, 'both notes in the unfiltered view')
        expect(kept.toArray.map((row) => row.id)).toEqual(['n1'])

        await alice.update('n1', (draft) => {
            draft.title = 'Gone'
        }).isPersisted.promise
        await waitFor(() => kept.toArray.length === 0, 'the note to leave the filtered view')
        expect(everyNote.toArray.map((row) => row.title).sort()).toEqual(['Gone', 'Other'])
    })

    it('after a server restart a view gets the writes that follow', async () => {
        const alice = notesFor('alice')
        const bob = notesFor('bob')
        const alicesView = everything(alice)
        const bobsView = everything(bob)
        await alicesView.preload()
        await bobsView.preload()
        await alice.insert(newNote('n1', 'alice')).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see n1')

        await server.restart()
        await waitFor(() => alice.status === 'ready' && connections.every((c) => c.status() === 'open'), 'both to be open again')
        await alice.insert(newNote('n2', 'alice')).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 2, 'bob to see n2 after the restart')
        expect(bobsView.toArray.map((row) => row.id).sort()).toEqual(['n1', 'n2'])
    })

    it('a snapshot after a reconnect removes a row that was deleted while the client was offline', async () => {
        const gate = new Gate()
        const alice = notesFor('alice', gate)
        const bob = notesFor('bob')
        const alicesView = everything(alice)
        await alicesView.preload()
        const bobsView = everything(bob)
        await bobsView.preload()
        await bob.insert(newNote('A', 'bob')).isPersisted.promise
        await bob.insert(newNote('B', 'bob')).isPersisted.promise
        await waitFor(() => alicesView.toArray.length === 2, 'alice to see A and B')

        gate.offline = true
        gate.current?.close()
        await waitFor(() => connections[0]?.status() === 'closed', 'alice to be closed')
        await bob.delete('B').isPersisted.promise
        await bob.insert(newNote('C', 'bob')).isPersisted.promise
        expect(alicesView.toArray.map((row) => row.id).sort()).toEqual(['A', 'B'])

        gate.offline = false
        await waitFor(
            () => alicesView.toArray.map((row) => row.id).sort().join() === 'A,C',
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
            things.insert({ id: 't1', title: 'T', owner: 'alice' })
            // @ts-expect-error 'nope' is not a value of the enum
            things.insert({ id: 't2', title: 'T', owner: 'alice', state: 'nope' })
            // @ts-expect-error title is required
            things.insert({ id: 't3', owner: 'alice' })
        }
        void unused
    })

    it('a json field round-trips an object and an array through an insert and the snapshot of a second connection', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        await things.insert({ id: 't1', title: 'Object', owner: 'alice', data: { tags: ['a', 'b'] } }).isPersisted.promise
        await things.insert({ id: 't2', title: 'Array', owner: 'alice', data: [1, 2] }).isPersisted.promise

        const again = thingsFor('alice')
        const fresh = createLiveQueryCollection((q) => q.from({ thing: again }))
        await fresh.preload()
        const byId = new Map(fresh.toArray.map((row) => [row.id, row]))
        expect(byId.get('t1')?.data).toEqual({ tags: ['a', 'b'] })
        expect(byId.get('t2')?.data).toEqual([1, 2])
    })

    it('a nullable date round-trips null and a number', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        await things.insert({ id: 't1', title: 'No date', owner: 'alice', due: null }).isPersisted.promise
        await things.insert({ id: 't2', title: 'Date', owner: 'alice', due: 1_764_460_800_000 }).isPersisted.promise
        await things.update('t1', (draft) => {
            draft.due = 86_400_000
        }).isPersisted.promise
        await things.update('t2', (draft) => {
            draft.due = null
        }).isPersisted.promise

        const again = thingsFor('alice')
        const fresh = createLiveQueryCollection((q) => q.from({ thing: again }))
        await fresh.preload()
        const byId = new Map(fresh.toArray.map((row) => [row.id, row]))
        expect(byId.get('t1')?.due).toBe(86_400_000)
        expect(byId.get('t2')?.due).toBeNull()
    })

    it('an insert that leaves out defaulted and nullable fields shows the defaults at once and after the server confirms it', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        const expected = { id: 't1', title: 'Defaults', owner: 'alice', count: 0, done: false, state: 'draft', score: null, due: null, data: null }

        const transaction = things.insert({ id: 't1', title: 'Defaults', owner: 'alice' })
        expect(view.toArray[0]).toMatchObject({ ...expected, _version: 0 })
        await transaction.isPersisted.promise
        expect(view.toArray[0]).toMatchObject({ ...expected, _version: 1 })
    })

    it('a row read from the collection can be spread into an update and into an insert: _version is never sent', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()
        await alice.insert(newNote('n1', 'alice')).isPersisted.promise
        const read = view.toArray[0]
        if (!read) throw new Error('no row')
        await alice.update('n1', (draft) => {
            draft.title = 'Second'
        }).isPersisted.promise
        expect(view.toArray[0]?._version).toBe(2)

        // The spread carries the stale `_version` 1.
        await alice.update('n1', (draft) => {
            Object.assign(draft, { ...read, title: 'Third' })
        }).isPersisted.promise
        await alice.insert({ ...read, id: 'n2' }).isPersisted.promise
        expect(view.toArray.map((row) => [row.id, row.title]).sort()).toEqual([
            ['n1', 'Third'],
            ['n2', 'Note n1'],
        ])
        expect(written.flat().some((op) => (op.op === 'insert' ? op.row : op.op === 'update' ? op.set : {})._version !== undefined)).toBe(false)
    })

    it('refuses before the write leaves the client: an unknown field, null for a field that cannot hold it, an enum value, a date and an int', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        const base = { id: 't1', title: 'T', owner: 'alice' }
        const refusals: [object, RegExp][] = [
            [{ ...base, colour: 'red' }, /collection "kinds\/things": field "colour" does not exist/],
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
            await expect(transaction.isPersisted.promise).rejects.toSatisfy(
                (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_row' && message.test(error.message)
            )
            expect(view.toArray).toHaveLength(0)
        }
        // The last refusal is the connection's: the json fields reach it, and only they take an object.
        expect(written).toHaveLength(1)

        await things.insert({ ...base, data: { tags: [] } }).isPersisted.promise
        const update = things.update('t1', (draft) => {
            draft.state = 'gone' as 'done'
        })
        await expect(update.isPersisted.promise).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_row' && /field "state" must be one of/.test(error.message)
        )
        expect(view.toArray[0]?.state).toBe('draft')
    })

    it('treats a field whose value is undefined as left out, on insert and on update', async () => {
        const things = thingsFor('alice')
        const view = createLiveQueryCollection((q) => q.from({ thing: things }))
        await view.preload()
        const form: { due?: number } = {}
        const transaction = things.insert({ id: 't1', title: 'T', owner: 'alice', due: form.due, count: undefined })
        expect(view.toArray[0]).toMatchObject({ due: null, count: 0 })
        await transaction.isPersisted.promise
        expect(view.toArray[0]).toMatchObject({ due: null, count: 0, _version: 1 })
        expect(written.at(-1)?.[0]).toMatchObject({ op: 'insert', row: { due: null, count: 0 } })

        await things.update('t1', (draft) => {
            draft.due = 86_400_000
        }).isPersisted.promise
        await things.update('t1', (draft) => {
            Object.assign(draft, { title: 'U', due: undefined })
        }).isPersisted.promise
        expect(written.at(-1)).toEqual([{ op: 'update', collection: 'kinds/things', id: 't1', set: { title: 'U' } }])
        const before = written.length
        await things.update('t1', (draft) => {
            Object.assign(draft, { due: undefined })
        }).isPersisted.promise
        expect(written).toHaveLength(before)
        expect(view.toArray[0]).toMatchObject({ title: 'U', due: 86_400_000, _version: 3 })
    })

    it('puts a copy of a json default into each optimistic row', () => {
        const local = defineSchema({ boxes: collection({ fields: { tags: json<string[]>({ default: [] }), meta: json<{ a?: number }>({ default: {} }) } }) })
        const options = ferrobaseCollection({ connection: connectionFor('alice'), package: 'kinds', collection: local.boxes })
        const validate = options.schema['~standard'].validate
        const first = validate({ id: 'b1' }).value
        const second = validate({ id: 'b2' }).value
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
        const alicesView = createLiveQueryCollection((q) => q.from({ card: alice }))
        const bobsView = createLiveQueryCollection((q) => q.from({ card: bob }))
        await alicesView.preload()
        await bobsView.preload()

        await alice.insert({ id: 'c1', title: 'Card', owner: 'alice', note: 'mine' }).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see the card')
        expect(alicesView.toArray[0]).toMatchObject({ note: 'mine' })
        expect('note' in (bobsView.toArray[0] ?? {})).toBe(false)

        await alice.update('c1', (draft) => {
            draft.owner = 'bob'
        }).isPersisted.promise
        await waitFor(() => bobsView.toArray[0]?.note === 'mine', 'bob to gain the note')
        await waitFor(() => alicesView.toArray[0]?.owner === 'bob', 'alice to see the new owner')
        // TanStack DB's virtual keys start with `$`.
        expect(Object.keys(alicesView.toArray[0] ?? {}).filter((key) => !key.startsWith('$')).sort()).toEqual(['_version', 'id', 'owner', 'title'])
    })

    it('treats a field with a read rule as optional: an insert and an update without it pass the local checks', async () => {
        const alice = cardsFor('alice')
        const bob = cardsFor('bob')
        const bobsView = createLiveQueryCollection((q) => q.from({ card: bob }))
        await bobsView.preload()
        await alice.insert({ id: 'c1', title: 'Card', owner: 'alice', note: 'mine' }).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see the card')

        // Bob's row lacks `note`: his update must not put it back, also not as null.
        const update = bob.update('c1', (draft) => {
            draft.title = 'Renamed'
        })
        expect('note' in (bobsView.toArray[0] ?? {})).toBe(false)
        await update.isPersisted.promise
        expect(written.at(-1)).toEqual([{ op: 'update', collection: 'kinds/cards', id: 'c1', set: { title: 'Renamed' } }])
        await bob.insert({ id: 'c2', title: 'Other', owner: 'bob' }).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 2 && bobsView.toArray.every((card) => card.title !== 'Card'), 'bob to see both cards')
    })

    it('reads the own users row with its role through the typed core collection, addressed by its name', async () => {
        const users = createCollection(ferrobaseCollection({ connection: connectionFor('alice'), collection: coreSchema.users }))
        expectTypeOf<FerrobaseRow<typeof coreSchema.users>>().toEqualTypeOf<{ id: string; role: string; readonly _version: number }>()
        const view = createLiveQueryCollection((q) => q.from({ user: users }))
        await view.preload()
        expect(subscribed.map((s) => s.collection)).toEqual(['users'])
        expect(view.toArray).toHaveLength(1)
        expect(view.toArray[0]).toMatchObject({ id: 'alice', role: 'member', _version: 1 })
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

    it('translates in with a literal list, nulls and an empty list included', () => {
        const where = new IR.Func('in', [field('title'), new IR.Value(['a', 1, true, null])])
        expect(translateWhere(where)).toEqual({ in: [{ field: 'title' }, [{ value: 'a' }, { value: 1 }, { value: true }, { value: null }]] })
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
        const hundred = Array.from({ length: 100 }, (_, i) => i)
        expect(translateWhere(new IR.Func('in', [field('title'), new IR.Value(hundred)]))).toEqual({ in: [{ field: 'title' }, hundred.map((value) => ({ value }))] })
    })
})
