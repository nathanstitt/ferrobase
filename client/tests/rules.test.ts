import { createCollection, createLiveQueryCollection, gt, type IR, inArray, isNull, isUndefined, localOnlyCollectionOptions, not, or } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, expectTypeOf, it } from 'vitest'
import { type Connection, connect, type Expr, ferrobaseCollection, FerrobaseError, type FerrobaseRow, type Row, type WriteOp } from '../src/index.ts'
import { toWire } from '../src/wire.ts'
import rules from './fixtures/rules/schema.ts'
import { mounted, testId, waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

// The rule forms of part 1b from a real client against the real server: `user.role`, `exists`, `inList`,
// and field read and write rules. The users (tests/server.ts): dave is an admin; erin and frank are members.
describe('rules', () => {
    let server: TestServer
    const connections: Connection[] = []
    const subscribed: { collection: string; where: Expr | null }[] = []

    // A connection of the user named `name`: its user id is `testId(name)`.
    function connectionFor(name: string): Connection {
        const real = connect({ url: server.wsUrl, userId: testId(name) })
        connections.push(real)
        return {
            ...real,
            subscribe(collection, query, handlers) {
                subscribed.push({ collection, where: query.where })
                return real.subscribe(collection, query, handlers)
            },
        }
    }

    // One typed collection for each fixture collection; a generic helper would lose the row types.
    const reportsFor = (user: string) => createCollection(ferrobaseCollection({ connection: connectionFor(user), package: 'rules', collection: rules.reports }))
    const projectsFor = (user: string) => createCollection(ferrobaseCollection({ connection: connectionFor(user), package: 'rules', collection: rules.projects }))
    const membersFor = (user: string) => createCollection(ferrobaseCollection({ connection: connectionFor(user), package: 'rules', collection: rules.members }))
    const tasksFor = (user: string) => createCollection(ferrobaseCollection({ connection: connectionFor(user), package: 'rules', collection: rules.tasks }))
    const ticketsFor = (user: string) => createCollection(ferrobaseCollection({ connection: connectionFor(user), package: 'rules', collection: rules.tickets }))
    const staffFor = (user: string) => {
        const connection = connectionFor(user)
        return { connection, rows: createCollection(ferrobaseCollection({ connection, package: 'rules', collection: rules.staff })) }
    }

    const isDenied = (field?: string) => (error: unknown) =>
        error instanceof FerrobaseError && error.code === 'rule_denied' && (field === undefined || error.message.includes(`field "${field}"`))

    beforeEach(async () => {
        subscribed.length = 0
        server = await startServer()
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    it('user.role: a member cannot delete another user\'s report and the row comes back; an admin can, and the delete reaches a second connection', async () => {
        const erin = reportsFor('erin')
        const frank = reportsFor('frank')
        const dave = reportsFor('dave')
        const franksView = mounted(createLiveQueryCollection((q) => q.from({ report: frank })))
        const davesView = mounted(createLiveQueryCollection((q) => q.from({ report: dave })))
        await mounted(createLiveQueryCollection((q) => q.from({ report: erin }))).preload()
        await franksView.preload()
        await davesView.preload()
        await erin.insert({ id: testId('r1'), title: 'Report', owner: testId('erin') }).when('settled')
        await waitFor(() => franksView.toArray.length === 1 && davesView.toArray.length === 1, 'frank and dave to see the report')

        const denied = frank.delete(testId('r1'))
        expect(franksView.toArray).toHaveLength(0)
        await expect(denied.when('settled')).rejects.toSatisfy(isDenied())
        expect(franksView.toArray.map((row) => row.id)).toEqual([testId('r1')])

        await dave.delete(testId('r1')).when('settled')
        await waitFor(() => franksView.toArray.length === 0, 'frank to see the admin\'s delete')
    })

    it('exists: a task enters a member\'s live collection when an admin adds the member row, and leaves when it is deleted', async () => {
        const dave = { projects: projectsFor('dave'), members: membersFor('dave'), tasks: tasksFor('dave') }
        // A collection holds a confirmed row only while a query reads it.
        await mounted(createLiveQueryCollection((q) => q.from({ project: dave.projects }))).preload()
        await mounted(createLiveQueryCollection((q) => q.from({ member: dave.members }))).preload()
        await mounted(createLiveQueryCollection((q) => q.from({ task: dave.tasks }))).preload()
        await dave.projects.insert({ id: testId('p1'), name: 'One' }).when('settled')
        await dave.projects.insert({ id: testId('p2'), name: 'Two' }).when('settled')
        await dave.tasks.insert({ id: testId('t1'), project: testId('p1'), title: 'First' }).when('settled')
        await dave.tasks.insert({ id: testId('t2'), project: testId('p1'), title: 'Second' }).when('settled')
        await dave.tasks.insert({ id: testId('t3'), project: testId('p2'), title: 'Elsewhere' }).when('settled')

        const franksTasks = tasksFor('frank')
        const view = mounted(createLiveQueryCollection((q) => q.from({ task: franksTasks })))
        await view.preload()
        expect(view.toArray).toEqual([])
        const subscriptions = subscribed.filter((s) => s.collection === 'rules/tasks').length

        await dave.members.insert({ id: testId('m1'), project: testId('p1'), user: testId('frank') }).when('settled')
        await waitFor(() => view.toArray.length === 2, 'frank to see the tasks of p1')
        expect(view.toArray.map((row) => row.id).sort()).toEqual([testId('t1'), testId('t2')])

        // A new task of the project reaches the member too.
        await dave.tasks.insert({ id: testId('t4'), project: testId('p1'), title: 'Third' }).when('settled')
        await waitFor(() => view.toArray.length === 3, 'frank to see the new task')

        await dave.members.delete(testId('m1')).when('settled')
        await waitFor(() => view.toArray.length === 0, 'the tasks to leave frank\'s collection')
        // The rows came and went on the one subscription: the client did not subscribe again.
        expect(subscribed.filter((s) => s.collection === 'rules/tasks')).toHaveLength(subscriptions)
    })

    it('types a field with a read rule as optional', () => {
        const unused = () => {
            const staff = staffFor('erin').rows
            expectTypeOf<FerrobaseRow<typeof rules.staff>>().toEqualTypeOf<{
                id: string
                title: string
                owner: string
                salary?: number | null
                readonly _version: number
            }>()
            const row = staff.toArray[0]
            if (row) {
                // @ts-expect-error salary can be absent: a user who fails the read rule does not get it
                const salary: number | null = row.salary
                void salary
            }
        }
        void unused
    })

    it('a field read rule: the owner and an admin get the value, another member does not get the key, a member cannot take the row, and an admin\'s change of owner moves it', async () => {
        const dave = staffFor('dave').rows
        const erin = staffFor('erin').rows
        const frank = staffFor('frank').rows
        const views = {
            dave: mounted(createLiveQueryCollection((q) => q.from({ row: dave }))),
            erin: mounted(createLiveQueryCollection((q) => q.from({ row: erin }))),
            frank: mounted(createLiveQueryCollection((q) => q.from({ row: frank }))),
        }
        await Promise.all(Object.values(views).map((view) => view.preload()))

        await dave.insert({ id: testId('s1'), title: 'Engineer', owner: testId('erin'), salary: 5000 }).when('settled')
        await waitFor(() => views.erin.toArray.length === 1 && views.frank.toArray.length === 1, 'erin and frank to see the row')
        expect(views.dave.toArray[0]?.salary).toBe(5000)
        expect(views.erin.toArray[0]?.salary).toBe(5000)
        expect('salary' in (views.frank.toArray[0] ?? {})).toBe(false)

        // A new connection's snapshot has the same projection.
        const late = createLiveQueryCollection((q) => q.from({ row: staffFor('frank').rows }))
        await late.preload()
        expect(late.toArray).toHaveLength(1)
        expect('salary' in (late.toArray[0] ?? {})).toBe(false)

        // The bypass: a member who sets the owner to herself would then read the salary. The field that
        // the read rule names has its own write rule, so the take is denied and names that field.
        const taken = frank.update(testId('s1'), (draft) => {
            draft.owner = testId('frank')
        })
        await expect(taken.when('settled')).rejects.toSatisfy(isDenied('owner'))
        await waitFor(() => views.frank.toArray[0]?.owner === testId('erin'), 'the take to roll back')
        expect('salary' in (views.frank.toArray[0] ?? {})).toBe(false)

        await dave.update(testId('s1'), (draft) => {
            draft.owner = testId('frank')
        }).when('settled')
        await waitFor(() => views.frank.toArray[0]?.salary === 5000, 'frank to gain the salary')
        await waitFor(() => views.erin.toArray[0]?.owner === testId('frank') && !('salary' in (views.erin.toArray[0] ?? {})), 'the salary to leave erin\'s row')
        await waitFor(() => views.dave.toArray[0]?.owner === testId('frank'), 'the admin\'s own view to show the new owner')
        expect(views.dave.toArray[0]).toMatchObject({ owner: testId('frank'), salary: 5000 })
    })

    it('a field write rule: a member writes back an unchanged salary, cannot change it, and cannot write one that she cannot read; an admin can change it', async () => {
        const dave = staffFor('dave').rows
        const erin = staffFor('erin')
        const frank = staffFor('frank')
        const erinsView = mounted(createLiveQueryCollection((q) => q.from({ row: erin.rows })))
        const franksView = mounted(createLiveQueryCollection((q) => q.from({ row: frank.rows })))
        await mounted(createLiveQueryCollection((q) => q.from({ row: dave }))).preload()
        await erinsView.preload()
        await franksView.preload()
        await dave.insert({ id: testId('s1'), title: 'Engineer', owner: testId('erin'), salary: 5000 }).when('settled')
        await waitFor(() => erinsView.toArray[0]?.salary === 5000 && franksView.toArray.length === 1, 'erin and frank to see the row')

        // The row that erin read, sent back whole with a new title: the salary is unchanged, so it passes.
        const read = erinsView.toArray[0]
        if (!read) throw new Error('no row')
        await erin.rows.update(testId('s1'), (draft) => {
            Object.assign(draft, { ...read, title: 'Senior engineer' })
        }).when('settled')
        const sendBack: WriteOp = { op: 'update', collection: 'rules/staff', id: testId('s1'), set: { title: 'Lead engineer', salary: 5000 } }
        await erin.connection.write([sendBack])
        await waitFor(() => franksView.toArray[0]?.title === 'Lead engineer', 'frank to see the new title')

        const raise = erin.rows.update(testId('s1'), (draft) => {
            draft.salary = 9000
        })
        await expect(raise.when('settled')).rejects.toSatisfy(isDenied('salary'))
        expect(erinsView.toArray[0]?.salary).toBe(5000)

        // Frank cannot read the salary: even its true value is refused, so the write rule tells him nothing.
        const guess: WriteOp = { op: 'update', collection: 'rules/staff', id: testId('s1'), set: { salary: 5000 } }
        await expect(frank.connection.write([guess])).rejects.toSatisfy(isDenied('salary'))

        await dave.update(testId('s1'), (draft) => {
            draft.salary = 6000
        }).when('settled')
        await waitFor(() => erinsView.toArray[0]?.salary === 6000, 'erin to see the admin\'s change')
    })

    it('inList in a read rule and inArray in a live query filter', async () => {
        const erin = ticketsFor('erin')
        const frank = ticketsFor('frank')
        await mounted(createLiveQueryCollection((q) => q.from({ ticket: erin }))).preload()
        await erin.insert({ id: testId('k1'), title: 'Draft', owner: testId('erin') }).when('settled')
        await erin.insert({ id: testId('k2'), title: 'Open', owner: testId('erin'), state: 'open' }).when('settled')
        await erin.insert({ id: testId('k3'), title: 'Closed', owner: testId('erin'), state: 'closed' }).when('settled')

        const all = mounted(createLiveQueryCollection((q) => q.from({ ticket: frank })))
        const open = mounted(createLiveQueryCollection((q) => q.from({ ticket: frank }).where(({ ticket }) => inArray(ticket.state, ['open']))))
        await all.preload()
        await open.preload()
        expect(subscribed.at(-1)).toEqual({ collection: 'rules/tickets', where: { in: [{ field: 'state' }, [{ value: 'open' }]] } })
        await waitFor(() => all.toArray.length === 2 && open.toArray.length === 1, 'frank to see the open and closed tickets')
        expect(all.toArray.map((row) => row.id).sort()).toEqual([testId('k2'), testId('k3')])
        expect(open.toArray.map((row) => row.id)).toEqual([testId('k2')])

        await erin.update(testId('k1'), (draft) => {
            draft.state = 'open'
        }).when('settled')
        await waitFor(() => open.toArray.length === 2 && all.toArray.length === 3, 'the ticket that leaves draft to reach frank')
        await erin.update(testId('k2'), (draft) => {
            draft.state = 'draft'
        }).when('settled')
        await waitFor(() => open.toArray.length === 1 && all.toArray.length === 2, 'the ticket that goes back to draft to leave frank')
        expect(all.toArray.map((row) => row.id).sort()).toEqual([testId('k1'), testId('k3')])
    })

    // Section 4 of the null design, through the builder: `not(eq(row.locked, true))` is unknown for a row where
    // `locked` is null, so the update is denied; the rewritten rule `or(isNull(row.locked), eq(row.locked, false))` allows it.
    it('an update rule not(eq(locked, true)) denies a row whose locked is null, and the rewritten rule allows it', async () => {
        const erin = connectionFor('erin')
        const retitle = (collection: string): WriteOp => ({ op: 'update', collection, id: testId('l1'), set: { title: 'new' } })
        for (const collection of ['rules/locks', 'rules/locks2']) {
            await erin.write([{ op: 'insert', collection, row: { id: testId('l1'), title: 'old' } }])
        }
        await expect(erin.write([retitle('rules/locks')])).rejects.toSatisfy(isDenied())
        await erin.write([retitle('rules/locks2')])
    })

    // A known limit (README, "Known limits"): the server reads a field that the user cannot read as null, but the
    // client's row has no key for it, and TanStack DB's `isNull` is true only for null. So `isNull` and `not(isNull)` on
    // such a field differ between the server and the live query. `or(isNull(x), isUndefined(x))` agrees on each row.
    it('isNull on a field that the user cannot read: the server and TanStack DB differ; or(isNull, isUndefined) agrees', async () => {
        const dave = staffFor('dave').rows
        await createLiveQueryCollection((q) => q.from({ row: dave })).preload()
        // For frank: s1 hides its salary (erin owns it), s2 shows null, s3 shows 300.
        await dave.insert({ id: testId('s1'), title: 'Hidden', owner: testId('erin'), salary: 5000 }).when('settled')
        await dave.insert({ id: testId('s2'), title: 'Null', owner: testId('frank'), salary: null }).when('settled')
        await dave.insert({ id: testId('s3'), title: 'Shown', owner: testId('frank'), salary: 300 }).when('settled')

        const sent: Row[][] = []
        const real = connectionFor('frank')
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
        const ids = (rows: readonly object[]) => rows.map((row) => String((row as { id?: unknown }).id)).sort()
        const franks = createLiveQueryCollection((q) => q.from({ row: createCollection(ferrobaseCollection({ connection: recording, package: 'rules', collection: rules.staff })) }))
        await franks.preload()
        expect(ids(franks.toArray)).toEqual([testId('s1'), testId('s2'), testId('s3')])
        expect('salary' in (franks.toArray.find((row) => row.id === testId('s1')) ?? {})).toBe(false)
        // A local copy of the rows that frank reads, without TanStack DB's virtual keys.
        const rows = franks.toArray.map((row) => Object.fromEntries(Object.entries(row).filter(([key]) => !key.startsWith('$'))) as { id: string })
        const local = createCollection(localOnlyCollectionOptions({ getKey: (row: { id: string }) => row.id, initialData: rows }))

        type Salary = { salary: never }
        const run = async (where: (row: Salary) => IR.BasicExpression<boolean>) => {
            const kept = createLiveQueryCollection((q) => q.from({ row: local }).where(({ row }) => where(row as never)))
            await kept.preload()
            const fresh = createCollection(ferrobaseCollection({ connection: recording, package: 'rules', collection: rules.staff }))
            const view = createLiveQueryCollection((q) => q.from({ row: fresh }).where(({ row }) => where(row as never)))
            const before = sent.length
            await view.preload()
            return { fromServer: ids(sent.slice(before).flat()), kept: ids(kept.toArray), shown: ids(view.toArray) }
        }
        const [s1, s2, s3] = [testId('s1'), testId('s2'), testId('s3')]
        // isNull: the server sends s1, which the live query does not show, and the row counts toward a limit.
        expect(await run((row) => isNull(row.salary))).toEqual({ fromServer: [s1, s2], kept: [s2], shown: [s2] })
        // not(isNull): the server does not send s1, which TanStack DB keeps on the rows that frank holds.
        expect(await run((row) => not(isNull(row.salary)))).toEqual({ fromServer: [s3], kept: [s1, s3], shown: [s3] })
        // The form for a field with a read rule: each side keeps the same rows, and so does its `not`.
        expect(await run((row) => or(isNull(row.salary), isUndefined(row.salary)))).toEqual({ fromServer: [s1, s2], kept: [s1, s2], shown: [s1, s2] })
        const sentWhere = subscribed.at(-1)?.where
        expect(sentWhere).toEqual({ or: [{ isNull: { field: 'salary' } }, { isNull: { field: 'salary' } }] })
        expect(sentWhere ? toWire(sentWhere) : null).toEqual({ _or: [{ salary: { _is_null: true } }, { salary: { _is_null: true } }] })
        expect(await run((row) => not(or(isNull(row.salary), isUndefined(row.salary))))).toEqual({ fromServer: [s3], kept: [s3], shown: [s3] })
        // A comparison agrees: a hidden value is unknown on both sides.
        expect(await run((row) => not(gt(row.salary, 100)))).toEqual({ fromServer: [], kept: [], shown: [] })
    })
})
