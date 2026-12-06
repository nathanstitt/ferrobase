// The relation tests of key subscriptions against the real server (2b spec section 16, Task 10): the two queries of the
// 2b expand spec's section 7.6, a join over 300 keys, a link change, a resumed reconnect asserted on the frames, a
// membership added while mounted (lesson 10 of section 21), a mutation handler that waits for acceptance (lesson 8), and
// an optimistic related row with and without a live value.
//
// The tests use the test package `keyprop` (tests/fixtures/keyprop/schema.ts) in place of the example's notes: boards
// (as notes) have cards (as comments, `cards_via_board`), and cards have an assignee (as the author) in `people`. Every
// row has the `run` of its test, and every query reads only its own run, so no test depends on the rows of another
// test or on an empty database. The membership tests use the package `rules` (tests/fixtures/rules/schema.ts), where a
// member row makes the tasks of a project readable.
//
// No test waits on time: each waits for a change event of a collection or for a frame of the frame gate.

import { createLiveQueryCollection, eq, toArray } from '@tanstack/db'
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, type WriteOp } from '../src/index.ts'
import schema from './fixtures/keyprop/schema.ts'
import rules from './fixtures/rules/schema.ts'
import { FrameGate, type HeldFrame } from './frame-gate.ts'
import { mounted, nameOf, testId } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

const PEOPLE = 'keyprop/people'
const BOARDS = 'keyprop/boards'
const CARDS = 'keyprop/cards'
const BOB = testId('bob')

type Changing = { subscribeChanges(callback: () => void, options: { includeInitialState: boolean }): { unsubscribe(): void } }

/**
 * Resolves when `check` is true: at once, or at the first change of one of `collections` after which it is. It waits
 * on the change events of the collections, with no timer.
 */
function until(collections: readonly Changing[], check: () => boolean): Promise<void> {
    if (check()) {
        return Promise.resolve()
    }
    return new Promise((resolve) => {
        const subscriptions: { unsubscribe(): void }[] = []
        for (const collection of collections) {
            subscriptions.push(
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

const macrotask = () => new Promise<void>((resolve) => setImmediate(resolve))

describe('relations against the real server', () => {
    let server: TestServer
    const connections: Connection[] = []
    let runs = 0

    beforeAll(async () => {
        server = await startServer()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    afterAll(async () => {
        await server.stop()
    })

    /** A run of its own for each test: the `run` of its rows, and ids that no other test makes. */
    function newRun() {
        runs += 1
        const run = `rel${runs}`
        return { run, id: (name: string) => testId(`${run}${name}`) }
    }

    /**
     * A connection of `user` through a frame gate that lets every frame through and records them; `frame(match)`
     * resolves at the first delivered frame (from `from` on) for which `match` is true.
     */
    function open(user: string, options: { alwaysFetchAssignee?: boolean; hold?: boolean } = {}) {
        const waiters: { match: (frame: Record<string, unknown>) => boolean; resolve: (held: HeldFrame) => void; from: number }[] = []
        // With `hold`, every frame of the server waits in the gate until the test releases it.
        const gate = new FrameGate(options.hold === true ? {} : { pass: () => true })
        gate.transform = (frame) => {
            // The frame is delivered after this call: it is pushed first, so that `frame` sees it at its index.
            queueMicrotask(() => {
                for (const waiter of [...waiters]) {
                    const found = gate.delivered.slice(waiter.from).find((held) => waiter.match(held.frame))
                    if (found) {
                        waiters.splice(waiters.indexOf(waiter), 1)
                        waiter.resolve(found)
                    }
                }
            })
            return frame
        }
        const frame = (match: (frame: Record<string, unknown>) => boolean, from = 0): Promise<HeldFrame> => {
            const found = gate.delivered.slice(from).find((held) => match(held.frame))
            if (found) {
                return Promise.resolve(found)
            }
            return new Promise((resolve) => waiters.push({ match, resolve, from }))
        }
        const connection = connect({ url: server.wsUrl, userId: testId(user), webSocketFactory: gate.factory, random: () => 0.5, pingAfterMs: 1e9 })
        connections.push(connection)
        const people = createFerrobaseCollection({ connection, package: 'keyprop', collection: schema.people })
        const boards = createFerrobaseCollection({ connection, package: 'keyprop', collection: schema.boards })
        const cards = createFerrobaseCollection({
            connection,
            package: 'keyprop',
            collection: schema.cards,
            alwaysFetchRelations: options.alwaysFetchAssignee === true ? ['assignee'] : [],
        })
        /** The `sub` frames that the client sent for `collection`: plain ones (no `keys`) and key ones. */
        const subs = (collection: string) => gate.sent.filter((held) => held.frame.t === 'sub' && held.frame.collection === collection).map((held) => held.frame)
        return { connection, gate, frame, people, boards, cards, subs }
    }

    function writer() {
        const connection = connect({ url: server.wsUrl, userId: BOB })
        connections.push(connection)
        return connection
    }

    const person = (run: string, id: string, name: string): WriteOp => ({ op: 'insert', collection: PEOPLE, row: { id, run, private: false, owner: BOB, name } })
    const board = (run: string, id: string, title: string, lead: string | null = null): WriteOp => ({ op: 'insert', collection: BOARDS, row: { id, run, private: false, owner: BOB, title, lead } })
    const card = (run: string, id: string, title: string, boardId: string | null, assignee: string | null, owner = BOB): WriteOp => ({
        op: 'insert',
        collection: CARDS,
        row: { id, run, private: false, owner, title, board: boardId, assignee },
    })

    describe("the two queries of the 2b spec's section 7.6", () => {
        it('a forward relation through a left join: the names show from the expansion; the client sends one plain sub, for the cards, and none for the people', async () => {
            const { run, id } = newRun()
            await writer().write([
                person(run, id('ann'), 'Ann'),
                person(run, id('bo'), 'Bo'),
                board(run, id('b'), 'board'),
                card(run, id('c1'), 'one', id('b'), id('ann')),
                card(run, id('c2'), 'two', id('b'), id('bo')),
                card(run, id('c3'), 'three', id('b'), null),
            ])
            const alice = open('alice', { alwaysFetchAssignee: true })
            const query = createLiveQueryCollection((q) =>
                q
                    .from({ card: alice.cards })
                    .where(({ card }) => eq(card.run, run))
                    .join({ person: alice.people }, ({ card, person }) => eq(card.assignee, person.id), 'left')
                    .orderBy(({ card }) => card.title)
                    .select(({ card, person }) => ({ id: card.id, title: card.title, assigneeName: person?.name }))
            )
            await query.preload()
            // A missing person reads as undefined in a select: null here.
            const shown = () => query.toArray.map((row) => [row.title, row.assigneeName ?? null])
            // The frames that had reached the client when the names first showed.
            let atShow = -1
            await until([query], () => {
                const done = shown().every(([title, name]) => title === 'three' || name !== null)
                if (done && atShow < 0) atShow = alice.gate.delivered.length
                return done
            })
            // The names came from the expansion (the `expanded` of the cards' snapshot): no frame of a key subscription
            // of the people had brought a row yet.
            const peopleKeySubs = new Set(alice.subs(PEOPLE).filter((frame) => frame.keys !== undefined).map((frame) => frame.id))
            const keyRows = alice.gate.delivered.slice(0, atShow).filter((held) => peopleKeySubs.has(held.frame.sub) && Array.isArray(held.frame.rows) && held.frame.rows.length > 0)
            expect(peopleKeySubs.size).toBeGreaterThan(0)
            expect(keyRows).toEqual([])
            expect(shown()).toEqual([
                ['one', 'Ann'],
                ['three', null],
                ['two', 'Bo'],
            ])
            expect(alice.subs(CARDS).map((frame) => [frame.keys === undefined, frame.expand])).toEqual([[true, ['assignee']]])
            expect(alice.subs(PEOPLE).filter((frame) => frame.keys === undefined)).toEqual([])
            await query.cleanup()
        })

        it('a back relation through an include: the cards of one board and their assignees show; no plain sub for the cards or the people', async () => {
            const { run, id } = newRun()
            await writer().write([
                person(run, id('ann'), 'Ann'),
                board(run, id('b1'), 'first'),
                board(run, id('b2'), 'second'),
                card(run, id('c1'), 'one', id('b1'), id('ann')),
                card(run, id('c2'), 'two', id('b1'), null),
                card(run, id('c3'), 'other', id('b2'), id('ann')),
            ])
            const alice = open('alice')
            const boardId = id('b1')
            const query = createLiveQueryCollection((q) =>
                q
                    .from({ board: alice.boards.fetchRelations('cards_via_board', 'cards_via_board.assignee') })
                    .where(({ board }) => eq(board.id, boardId))
                    .select(({ board }) => ({
                        id: board.id,
                        title: board.title,
                        // Correlated on the parent's id: the load `inArray(board, [boardId])` is covered by the back node.
                        cards: toArray(q.from({ card: alice.cards }).where(({ card }) => eq(card.board, board.id))),
                    }))
            )
            await query.preload()
            const shown = () => query.toArray.map((row) => [row.title, row.cards.map((item) => nameOf(String(item.id))).sort()])
            await until([query], () => shown()[0]?.[1]?.length === 2)
            expect(shown()).toEqual([['first', [`${run}c1`, `${run}c2`]]])
            expect(alice.people.get(id('ann'))?.name).toBe('Ann')
            expect(alice.subs(BOARDS).map((frame) => [frame.keys === undefined, frame.expand])).toEqual([[true, ['cards_via_board', 'cards_via_board.assignee']]])
            expect(alice.subs(CARDS).filter((frame) => frame.keys === undefined)).toEqual([])
            expect(alice.subs(PEOPLE).filter((frame) => frame.keys === undefined)).toEqual([])
            await query.cleanup()
        })
    })

    it('a join over 300 keys (above the old limit of 100 values): every name shows, through key subscriptions of the people and no plain sub', async () => {
        const { run, id } = newRun()
        const bob = writer()
        const count = 300
        for (let start = 0; start < count; start += 100) {
            const ops: WriteOp[] = []
            for (let index = start; index < start + 100; index += 1) {
                ops.push(person(run, id(`p${index}`), `name ${index}`))
                ops.push(card(run, id(`c${index}`), `card ${index}`, null, id(`p${index}`)))
            }
            await bob.write(ops)
        }
        const alice = open('alice')
        const query = createLiveQueryCollection((q) =>
            q
                .from({ card: alice.cards })
                .where(({ card }) => eq(card.run, run))
                .join({ person: alice.people }, ({ card, person }) => eq(card.assignee, person.id), 'left')
                .select(({ card, person }) => ({ id: card.id, name: person?.name }))
        )
        await query.preload()
        await until([query], () => query.toArray.length === count && query.toArray.every((row) => typeof row.name === 'string'))
        const keyValues = new Set(
            alice.gate.sent
                .filter((held) => held.frame.collection === PEOPLE || (held.frame.t === 'keys' && alice.subs(PEOPLE).some((sub) => sub.id === held.frame.sub)))
                .flatMap((held) => {
                    const keys = held.frame.keys as { values?: string[] } | undefined
                    return [...(keys?.values ?? []), ...((held.frame.add as string[] | undefined) ?? [])]
                })
        )
        expect(keyValues.size).toBe(count)
        expect(alice.subs(PEOPLE).filter((frame) => frame.keys === undefined)).toEqual([])
        await query.cleanup()
    })

    it('a link change with the relation fetched (the 7.6 notes, alwaysFetchRelations): the new related row shows, and no result ever shows a card with an assignee but without its person', async () => {
        const { run, id } = newRun()
        const bob = writer()
        await bob.write([person(run, id('ann'), 'Ann'), person(run, id('bo'), 'Bo'), card(run, id('c'), 'card', null, id('ann'))])
        const alice = open('alice', { alwaysFetchAssignee: true })
        const query = createLiveQueryCollection((q) =>
            q
                .from({ card: alice.cards })
                .where(({ card }) => eq(card.run, run))
                .join({ person: alice.people }, ({ card, person }) => eq(card.assignee, person.id), 'left')
                .select(({ card, person }) => ({ id: card.id, assignee: card.assignee, name: person?.name }))
        )
        await query.preload()
        await until([query], () => query.toArray[0]?.name === 'Ann')
        // Every result of the query from here on: a row with an assignee and no name would be a row without its relation.
        const results: (string | null)[][] = []
        const subscription = query.subscribeChanges(
            () => {
                results.push(...query.toArray.map((row) => [row.assignee ?? null, row.name ?? null]))
            },
            { includeInitialState: true }
        )
        await bob.write([{ op: 'update', collection: CARDS, id: id('c'), set: { assignee: id('bo') } }])
        await until([query], () => query.toArray[0]?.name === 'Bo')
        subscription.unsubscribe()
        expect(results.filter(([assignee, name]) => assignee !== null && name === null)).toEqual([])
        expect(results.at(-1)).toEqual([id('bo'), 'Bo'])
        // Ann is not needed any more: she leaves the store.
        await until([alice.people], () => !alice.people.has(id('ann')))
        await query.cleanup()
    })

    it('a resumed reconnect sends since for every subscription and gets no snapshot (asserted on the frames)', async () => {
        const { run, id } = newRun()
        const bob = writer()
        await bob.write([person(run, id('ann'), 'Ann'), board(run, id('b'), 'board', id('ann')), card(run, id('c'), 'card', id('b'), id('ann'))])
        const alice = open('alice')
        const boardId = id('b')
        const query = mounted(
            createLiveQueryCollection((q) =>
                q
                    .from({ board: alice.boards.fetchRelations('lead', 'cards_via_board') })
                    .where(({ board }) => eq(board.id, boardId))
                    .select(({ board }) => ({
                        id: board.id,
                        cards: toArray(q.from({ card: alice.cards }).where(({ card }) => eq(card.board, board.id))),
                    }))
            )
        )
        await query.preload()
        const cardsQuery = mounted(
            createLiveQueryCollection((q) =>
                q
                    .from({ card: alice.cards })
                    .where(({ card }) => eq(card.run, run))
                    .join({ person: alice.people }, ({ card, person }) => eq(card.assignee, person.id), 'left')
                    .select(({ card, person }) => ({ id: card.id, name: person?.name }))
            )
        )
        await cardsQuery.preload()
        await until([query, cardsQuery], () => query.toArray[0]?.cards.length === 1 && cardsQuery.toArray[0]?.name === 'Ann')
        // Every subscription that is live now has its answer: the frames of the first socket end here.
        const before = alice.gate.sent.filter((held) => held.frame.t === 'sub' || held.frame.t === 'unsub')
        const live = before.filter((held) => held.frame.t === 'sub' && !before.some((other) => other.frame.t === 'unsub' && other.frame.id === held.frame.id))

        vi.useFakeTimers({ toFake: ['setTimeout'] })
        try {
            alice.gate.drop()
            // The back-off timer of the reconnect.
            vi.runOnlyPendingTimers()
        } finally {
            vi.useRealTimers()
        }
        const ready = await alice.frame((frame) => frame.t === 'ready' && frame.resumed === true)
        const fromReady = alice.gate.delivered.indexOf(ready)
        // Each subscription sends its sub again on the new socket; wait for every answer.
        const resent = () => alice.gate.sent.filter((held) => held.socket === ready.socket && held.frame.t === 'sub')
        let from = 0
        for (let index = 0; index < live.length; index += 1) {
            const next = await alice.gate.nextSent((frame, socket) => socket === ready.socket && frame.t === 'sub', from)
            from = alice.gate.sent.indexOf(next) + 1
        }
        for (const held of resent()) {
            await alice.frame((frame) => (frame.t === 'delta' || frame.t === 'snapshot' || frame.t === 'keyed' || frame.t === 'error') && frame.sub === held.frame.id, fromReady)
        }
        const sorted = (list: string[][]) => list.sort((a, b) => (a.join() < b.join() ? -1 : 1))
        expect(sorted(resent().map((held) => [String(held.frame.collection), typeof held.frame.since]))).toEqual(sorted(live.map((held) => [String(held.frame.collection), 'number'])))
        const answers = alice.gate.delivered.slice(fromReady).filter((held) => resent().some((sub) => sub.frame.id === held.frame.sub && held.frame.t !== 'change'))
        expect(answers.map((held) => held.frame.t)).toEqual(resent().map(() => 'delta'))
        expect(query.toArray[0]?.cards.length).toBe(1)
        expect(cardsQuery.toArray[0]?.name).toBe('Ann')
        await query.cleanup()
        await cardsQuery.cleanup()
    })

    describe('a membership added while mounted (lesson 10): the left join shows the rows that the membership makes readable, in both mount orders', () => {
        // dave is an admin (tests/server.ts); erin is a member.
        async function membership(order: 'tasks first' | 'join first') {
            const { run, id } = newRun()
            const daveConnection = connect({ url: server.wsUrl, userId: testId('dave') })
            connections.push(daveConnection)
            await daveConnection.write([
                { op: 'insert', collection: 'rules/projects', row: { id: id('p1'), name: `${run} one` } },
                { op: 'insert', collection: 'rules/projects', row: { id: id('p2'), name: `${run} two` } },
                { op: 'insert', collection: 'rules/tasks', row: { id: id('t1'), project: id('p1'), title: `${run} first` } },
                { op: 'insert', collection: 'rules/tasks', row: { id: id('t2'), project: id('p2'), title: `${run} second` } },
                { op: 'insert', collection: 'rules/members', row: { id: id('m1'), project: id('p1'), user: testId('erin') } },
            ])
            const erin = connect({ url: server.wsUrl, userId: testId('erin') })
            connections.push(erin)
            const members = createFerrobaseCollection({ connection: erin, package: 'rules', collection: rules.members })
            const tasks = createFerrobaseCollection({ connection: erin, package: 'rules', collection: rules.tasks })
            const erinId = testId('erin')
            const mine = new Set([id('t1'), id('t2')])
            // Every task that erin reads: it makes the store of tasks the larger one.
            const allTasks = createLiveQueryCollection((q) => q.from({ task: tasks }))
            const join = createLiveQueryCollection((q) =>
                q
                    .from({ member: members })
                    .where(({ member }) => eq(member.user, erinId))
                    .join({ task: tasks }, ({ member, task }) => eq(member.project, task.project), 'left')
                    .select(({ member, task }) => ({ member: member.id, task: task?.id ?? null }))
            )
            const first = order === 'tasks first' ? allTasks : join
            const second = order === 'tasks first' ? join : allTasks
            // Each query is mounted in its turn: a subscriber starts its sync.
            await mounted(first).preload()
            await mounted(second).preload()
            const shown = () =>
                join.toArray
                    .map((row) => row.task)
                    .filter((task): task is string => typeof task === 'string' && mine.has(task))
                    .sort()
            await until([join], () => shown().length === 1)
            expect(shown()).toEqual([id('t1')])

            await daveConnection.write([{ op: 'insert', collection: 'rules/members', row: { id: id('m2'), project: id('p2'), user: erinId } }])
            await until([join, allTasks], () => shown().length === 2 && allTasks.has(id('t2')))
            expect(shown()).toEqual([id('t1'), id('t2')])
            await join.cleanup()
            await allTasks.cleanup()
        }

        it('the query of all tasks mounts first, then the join', async () => {
            await membership('tasks first')
        })

        it('the join mounts first, then the query of all tasks', async () => {
            await membership('join first')
        })
    })

    it('a mutation handler waits for acceptance, not for visibility (lesson 8): the write resolves while TanStack DB still holds the sync write of its own row', async () => {
        const { run, id } = newRun()
        const gate = new FrameGate({ pass: () => true })
        const real = connect({ url: server.wsUrl, userId: testId('alice'), webSocketFactory: gate.factory })
        connections.push(real)
        const cardId = id('c')
        // What the store showed when the handler's write resolved: the synced row, and a sync write that waits.
        const atAcceptance: { synced: boolean; held: boolean }[] = []
        const connection: Connection = {
            ...real,
            write: (ops, options) =>
                real.write(ops, options).then((result) => {
                    atAcceptance.push({
                        synced: cards._state.syncedData.has(cardId),
                        held: cards._state.pendingSyncedTransactions.some((transaction) => transaction.operations.some((operation) => operation.key === cardId)),
                    })
                    return result
                }),
        }
        const cards = createFerrobaseCollection({ connection, package: 'keyprop', collection: schema.cards })
        const query = createLiveQueryCollection((q) => q.from({ card: cards }).where(({ card }) => eq(card.run, run)))
        await query.preload()
        const transaction = cards.insert({ id: cardId, run, private: false, owner: testId('alice'), title: 'mine', board: null, assignee: null })
        await transaction.when('settled')
        // The write was accepted while its row was not yet visible: a handler that waited for the row would wait for itself.
        expect(atAcceptance).toEqual([{ synced: false, held: true }])
        expect(cards._state.syncedData.get(cardId)?._version).toBe(1)
        await query.cleanup()
    })

    /** Releases the frames that wait in the gate of `alice`, as they come, until `check` is true. */
    async function pumpUntil(alice: ReturnType<typeof open>, check: () => boolean) {
        while (!check()) {
            alice.gate.releaseAll()
            await macrotask()
            if (!check() && alice.gate.held().length === 0) {
                await alice.gate.next()
            }
        }
    }

    /** Waits for `promise` and releases the frames of the gate of `alice` while it waits. */
    async function pumping<T>(alice: ReturnType<typeof open>, promise: Promise<T>): Promise<T> {
        let done = false
        const result = promise.finally(() => {
            done = true
        })
        while (!done) {
            alice.gate.releaseAll()
            await Promise.race([result, alice.gate.next()])
        }
        return result
    }

    describe('an optimistic insert of a related row (Task 2, item 12)', () => {
        /**
         * A log of every change of the card `cardId` in Alice's store. With no initial state: a change subscription with
         * it loads the whole collection (a plain sub that would hold the card itself). It sees the card from its
         * optimistic insert on, so it also gets its delete.
         */
        function watchCard(alice: ReturnType<typeof open>, cardId: string) {
            const log: string[] = []
            alice.cards.subscribeChanges(
                (changes) => {
                    for (const change of changes) {
                        if (change.key === cardId) {
                            log.push(change.type)
                        }
                    }
                },
                { includeInitialState: false }
            )
            return log
        }

        /** Alice's view of one board with its cards (an include), and whether each result showed the card `cardId`. */
        async function mountBoard(alice: ReturnType<typeof open>, boardId: string, cardId: string) {
            const query = createLiveQueryCollection((q) =>
                q
                    .from({ board: alice.boards.fetchRelations('cards_via_board') })
                    .where(({ board }) => eq(board.id, boardId))
                    .select(({ board }) => ({
                        id: board.id,
                        cards: toArray(q.from({ card: alice.cards }).where(({ card }) => eq(card.board, board.id))),
                    }))
            )
            const shown: boolean[] = []
            query.subscribeChanges(
                () => {
                    shown.push(query.toArray[0]?.cards.some((item) => item.id === cardId) === true)
                },
                { includeInitialState: true }
            )
            await query.preload()
            return { query, shown }
        }

        it('with the value of its parent live, the row never leaves the store or the result: from the optimistic insert through the settle and the change', async () => {
            const { run, id } = newRun()
            await writer().write([board(run, id('b'), 'board')])
            const alice = open('alice')
            const cardId = id('c')
            const log = watchCard(alice, cardId)
            const { query, shown } = await mountBoard(alice, id('b'), cardId)
            await until([query], () => query.toArray.length === 1)
            // The answer of the key subscription of the board's cards: the value is live.
            await alice.frame((frame) => frame.t === 'snapshot' && alice.subs(CARDS).some((sub) => sub.id === frame.sub && sub.keys !== undefined))
            const transaction = alice.cards.insert({ id: cardId, run, private: false, owner: testId('alice'), title: 'mine', board: id('b'), assignee: null })
            await transaction.when('settled')
            // The change of the card on the key subscription: it is in the same commit as the write.
            await until([alice.cards], () => alice.cards._state.syncedData.has(cardId))
            expect(log[0]).toBe('insert')
            expect(log.filter((type) => type === 'delete')).toEqual([])
            const first = shown.indexOf(true)
            expect(first).toBeGreaterThanOrEqual(0)
            expect(shown.slice(first)).not.toContain(false)
            expect(query.toArray[0]?.cards.map((item) => item.id)).toEqual([cardId])
            await query.cleanup()
        })

        it('the known limit (spec section 20): when the key subscription of its value does not get the row before the commit of the write, the row leaves at the settle for one round trip, then comes back', async () => {
            const { run, id } = newRun()
            await writer().write([board(run, id('b'), 'board')])
            // Every frame of the server to Alice waits in the gate, with no expanded (prefetch off): the row comes only
            // through the key subscription of its value.
            const alice = open('alice', { hold: true })
            const record = alice.gate.transform
            alice.gate.transform = (frame, socket) => {
                const given = Object.fromEntries(Object.entries(frame).filter(([key]) => key !== 'expanded'))
                return record === null ? given : record(given, socket)
            }
            await alice.gate.next((frame) => frame.t === 'ready')
            alice.gate.releaseAll()
            const cardId = id('c')
            const boardId = id('b')
            // The write commits before the key subscription of the board's cards exists on the server, so its commit has
            // no change of the card. The board's view mounts only when the commit's frame is in the gate: the server reads
            // the next frame of the socket while the writer commits, so a view that mounts as soon as the write is sent can
            // have its subscription in place before the commit. The client has the answer of neither yet.
            const log = watchCard(alice, cardId)
            const transaction = alice.cards.insert({ id: cardId, run, private: false, owner: testId('alice'), title: 'mine', board: boardId, assignee: null })
            await alice.gate.nextSent((frame) => frame.t === 'write')
            const result = await alice.gate.next((frame) => frame.t === 'writeResult')
            await alice.gate.next((frame) => frame.t === 'commit' && Number(frame.seq) >= Number(result.frame.seq))
            const mounted = mountBoard(alice, boardId, cardId)
            expect(alice.gate.held().filter((held) => held.frame.t === 'change')).toEqual([])
            alice.gate.releaseUntil((frame) => frame.t === 'commit' && Number(frame.seq) >= Number(result.frame.seq))
            await transaction.when('settled')
            const { query } = await pumping(alice, mounted)
            await pumpUntil(alice, () => query.toArray[0]?.cards.some((item) => item.id === cardId) === true && alice.cards._state.syncedData.has(cardId))
            // Pinned: the optimistic row left at the settle and came back with the answer of the value.
            expect(log).toEqual(['insert', 'delete', 'insert'])
            await query.cleanup()
        })
    })
})

