import { createCollection, createLiveQueryCollection, inArray } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, expectTypeOf, it } from 'vitest'
import { type Connection, connect, type Expr, ferrobaseCollection, FerrobaseError, type FerrobaseRow, type WriteOp } from '../src/index.ts'
import rules from './fixtures/rules/schema.ts'
import { waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

// The rule forms of part 1b from a real client against the real server: `user.role`, `exists`, `inList`,
// and field read and write rules. The users (tests/server.ts): dave is an admin; erin and frank are members.
describe('rules', () => {
    let server: TestServer
    const connections: Connection[] = []
    const subscribed: { collection: string; where: Expr | null }[] = []

    function connectionFor(userId: string): Connection {
        const real = connect({ url: server.wsUrl, userId })
        connections.push(real)
        return {
            ...real,
            subscribe(collection, where, handlers) {
                subscribed.push({ collection, where })
                return real.subscribe(collection, where, handlers)
            },
        }
    }

    // One typed collection for each fixture collection; a generic helper would lose the row types.
    const reportsFor = (userId: string) => createCollection(ferrobaseCollection({ connection: connectionFor(userId), package: 'rules', collection: rules.reports }))
    const projectsFor = (userId: string) => createCollection(ferrobaseCollection({ connection: connectionFor(userId), package: 'rules', collection: rules.projects }))
    const membersFor = (userId: string) => createCollection(ferrobaseCollection({ connection: connectionFor(userId), package: 'rules', collection: rules.members }))
    const tasksFor = (userId: string) => createCollection(ferrobaseCollection({ connection: connectionFor(userId), package: 'rules', collection: rules.tasks }))
    const ticketsFor = (userId: string) => createCollection(ferrobaseCollection({ connection: connectionFor(userId), package: 'rules', collection: rules.tickets }))
    const staffFor = (userId: string) => {
        const connection = connectionFor(userId)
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
        const franksView = createLiveQueryCollection((q) => q.from({ report: frank }))
        const davesView = createLiveQueryCollection((q) => q.from({ report: dave }))
        await createLiveQueryCollection((q) => q.from({ report: erin })).preload()
        await franksView.preload()
        await davesView.preload()
        await erin.insert({ id: 'r1', title: 'Report', owner: 'erin' }).isPersisted.promise
        await waitFor(() => franksView.toArray.length === 1 && davesView.toArray.length === 1, 'frank and dave to see the report')

        const denied = frank.delete('r1')
        expect(franksView.toArray).toHaveLength(0)
        await expect(denied.isPersisted.promise).rejects.toSatisfy(isDenied())
        expect(franksView.toArray.map((row) => row.id)).toEqual(['r1'])

        await dave.delete('r1').isPersisted.promise
        await waitFor(() => franksView.toArray.length === 0, 'frank to see the admin\'s delete')
    })

    it('exists: a task enters a member\'s live collection when an admin adds the member row, and leaves when it is deleted', async () => {
        const dave = { projects: projectsFor('dave'), members: membersFor('dave'), tasks: tasksFor('dave') }
        // A collection holds a confirmed row only while a query reads it.
        await createLiveQueryCollection((q) => q.from({ project: dave.projects })).preload()
        await createLiveQueryCollection((q) => q.from({ member: dave.members })).preload()
        await createLiveQueryCollection((q) => q.from({ task: dave.tasks })).preload()
        await dave.projects.insert({ id: 'p1', name: 'One' }).isPersisted.promise
        await dave.projects.insert({ id: 'p2', name: 'Two' }).isPersisted.promise
        await dave.tasks.insert({ id: 't1', project: 'p1', title: 'First' }).isPersisted.promise
        await dave.tasks.insert({ id: 't2', project: 'p1', title: 'Second' }).isPersisted.promise
        await dave.tasks.insert({ id: 't3', project: 'p2', title: 'Elsewhere' }).isPersisted.promise

        const franksTasks = tasksFor('frank')
        const view = createLiveQueryCollection((q) => q.from({ task: franksTasks }))
        await view.preload()
        expect(view.toArray).toEqual([])
        const subscriptions = subscribed.filter((s) => s.collection === 'rules/tasks').length

        await dave.members.insert({ id: 'm1', project: 'p1', user: 'frank' }).isPersisted.promise
        await waitFor(() => view.toArray.length === 2, 'frank to see the tasks of p1')
        expect(view.toArray.map((row) => row.id).sort()).toEqual(['t1', 't2'])

        // A new task of the project reaches the member too.
        await dave.tasks.insert({ id: 't4', project: 'p1', title: 'Third' }).isPersisted.promise
        await waitFor(() => view.toArray.length === 3, 'frank to see the new task')

        await dave.members.delete('m1').isPersisted.promise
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
            dave: createLiveQueryCollection((q) => q.from({ row: dave })),
            erin: createLiveQueryCollection((q) => q.from({ row: erin })),
            frank: createLiveQueryCollection((q) => q.from({ row: frank })),
        }
        await Promise.all(Object.values(views).map((view) => view.preload()))

        await dave.insert({ id: 's1', title: 'Engineer', owner: 'erin', salary: 5000 }).isPersisted.promise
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
        const taken = frank.update('s1', (draft) => {
            draft.owner = 'frank'
        })
        await expect(taken.isPersisted.promise).rejects.toSatisfy(isDenied('owner'))
        await waitFor(() => views.frank.toArray[0]?.owner === 'erin', 'the take to roll back')
        expect('salary' in (views.frank.toArray[0] ?? {})).toBe(false)

        await dave.update('s1', (draft) => {
            draft.owner = 'frank'
        }).isPersisted.promise
        await waitFor(() => views.frank.toArray[0]?.salary === 5000, 'frank to gain the salary')
        await waitFor(() => views.erin.toArray[0]?.owner === 'frank' && !('salary' in (views.erin.toArray[0] ?? {})), 'the salary to leave erin\'s row')
        await waitFor(() => views.dave.toArray[0]?.owner === 'frank', 'the admin\'s own view to show the new owner')
        expect(views.dave.toArray[0]).toMatchObject({ owner: 'frank', salary: 5000 })
    })

    it('a field write rule: a member writes back an unchanged salary, cannot change it, and cannot write one that she cannot read; an admin can change it', async () => {
        const dave = staffFor('dave').rows
        const erin = staffFor('erin')
        const frank = staffFor('frank')
        const erinsView = createLiveQueryCollection((q) => q.from({ row: erin.rows }))
        const franksView = createLiveQueryCollection((q) => q.from({ row: frank.rows }))
        await createLiveQueryCollection((q) => q.from({ row: dave })).preload()
        await erinsView.preload()
        await franksView.preload()
        await dave.insert({ id: 's1', title: 'Engineer', owner: 'erin', salary: 5000 }).isPersisted.promise
        await waitFor(() => erinsView.toArray[0]?.salary === 5000 && franksView.toArray.length === 1, 'erin and frank to see the row')

        // The row that erin read, sent back whole with a new title: the salary is unchanged, so it passes.
        const read = erinsView.toArray[0]
        if (!read) throw new Error('no row')
        await erin.rows.update('s1', (draft) => {
            Object.assign(draft, { ...read, title: 'Senior engineer' })
        }).isPersisted.promise
        const sendBack: WriteOp = { op: 'update', collection: 'rules/staff', id: 's1', set: { title: 'Lead engineer', salary: 5000 } }
        await erin.connection.write([sendBack])
        await waitFor(() => franksView.toArray[0]?.title === 'Lead engineer', 'frank to see the new title')

        const raise = erin.rows.update('s1', (draft) => {
            draft.salary = 9000
        })
        await expect(raise.isPersisted.promise).rejects.toSatisfy(isDenied('salary'))
        expect(erinsView.toArray[0]?.salary).toBe(5000)

        // Frank cannot read the salary: even its true value is refused, so the write rule tells him nothing.
        const guess: WriteOp = { op: 'update', collection: 'rules/staff', id: 's1', set: { salary: 5000 } }
        await expect(frank.connection.write([guess])).rejects.toSatisfy(isDenied('salary'))

        await dave.update('s1', (draft) => {
            draft.salary = 6000
        }).isPersisted.promise
        await waitFor(() => erinsView.toArray[0]?.salary === 6000, 'erin to see the admin\'s change')
    })

    it('inList in a read rule and inArray in a live query filter', async () => {
        const erin = ticketsFor('erin')
        const frank = ticketsFor('frank')
        await createLiveQueryCollection((q) => q.from({ ticket: erin })).preload()
        await erin.insert({ id: 'k1', title: 'Draft', owner: 'erin' }).isPersisted.promise
        await erin.insert({ id: 'k2', title: 'Open', owner: 'erin', state: 'open' }).isPersisted.promise
        await erin.insert({ id: 'k3', title: 'Closed', owner: 'erin', state: 'closed' }).isPersisted.promise

        const all = createLiveQueryCollection((q) => q.from({ ticket: frank }))
        const open = createLiveQueryCollection((q) => q.from({ ticket: frank }).where(({ ticket }) => inArray(ticket.state, ['open'])))
        await all.preload()
        await open.preload()
        expect(subscribed.at(-1)).toEqual({ collection: 'rules/tickets', where: { in: [{ field: 'state' }, [{ value: 'open' }]] } })
        await waitFor(() => all.toArray.length === 2 && open.toArray.length === 1, 'frank to see the open and closed tickets')
        expect(all.toArray.map((row) => row.id).sort()).toEqual(['k2', 'k3'])
        expect(open.toArray.map((row) => row.id)).toEqual(['k2'])

        await erin.update('k1', (draft) => {
            draft.state = 'open'
        }).isPersisted.promise
        await waitFor(() => open.toArray.length === 2 && all.toArray.length === 3, 'the ticket that leaves draft to reach frank')
        await erin.update('k2', (draft) => {
            draft.state = 'draft'
        }).isPersisted.promise
        await waitFor(() => open.toArray.length === 1 && all.toArray.length === 2, 'the ticket that goes back to draft to leave frank')
        expect(all.toArray.map((row) => row.id).sort()).toEqual(['k1', 'k3'])
    })
})
