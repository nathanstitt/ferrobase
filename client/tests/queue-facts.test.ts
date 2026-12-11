// The facts of spike S1 (2c spec section 5, fact 11; plan Task 1): a stored change shows again as an overlay, a
// TanStack DB transaction that is never committed (state `pending`), made with the calls that
// `@tanstack/offline-transactions` uses, on the real Ferrobase adapter against the real server. `restoreProbe`
// (tests/overlay-kit.ts, over client/src/restore.ts) is the restore; the tests prove that its change shows before any frame of the server, stays
// over a snapshot that is NOT held back, goes at a reject, goes at a resolve when the stream reached the commit, keeps
// a row of a key set, and stays when a later transaction on the row fails. S1.10 to S1.13 pin what the queue reads
// from a mutation handler and from a transaction.
//
// One server for the file. Each test uses its own row ids, so no test depends on the rows of another. Alice reads
// through a frame gate; bob (no gate) changes rows on the server. No test waits on time: each waits for a change of a
// collection or a query, or for a promise of a write. S1.9 uses fake timers (the garbage collection of TanStack DB).
//
// The tests read the synced rows through `collection.base` (public) and the optimistic state through the row's
// `$hasPendingWrites`: the names of `collection._state` for them are mangled in a newer build of TanStack DB.

import { type Collection, createCollection, createLiveQueryCollection, createTransaction, eq, inArray, type Transaction } from '@tanstack/db'
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, createFerrobaseCollection, type FerrobaseCollection, ferrobaseCollection, type Row, type WriteOp } from '../src/index.ts'
import type { CollectionHandle } from '../src/schema.ts'
import { FrameGate } from './frame-gate.ts'
import { mounted, testId, untilChanged } from './helpers.ts'
import { type ProbeMutation, restoreProbe, testOverlay } from './overlay-kit.ts'
import { startServer, type TestServer } from './server.ts'

const NOTES = 'notes/notes'
const AUTHORS = 'notes/authors'
const ALICE = testId('alice')
const BOB = testId('bob')

/** A note row as the server stores it (no `_version`). A type alias, so that it is a `Row`. */
type NoteRow = { id: string; title: string; private: boolean; owner: string; author: string | null }

function noteRow(name: string, owner: string, author: string | null = null): NoteRow {
    return { id: testId(name), title: `Note ${name}`, private: false, owner, author }
}

const insertOp = (collection: string, row: Row): WriteOp => ({ op: 'insert', collection, row })

/** A promise that the test settles. */
function deferred() {
    let resolve: () => void = () => {}
    let reject: (error: Error) => void = () => {}
    const promise = new Promise<void>((resolvePromise, rejectPromise) => {
        resolve = resolvePromise
        reject = rejectPromise
    })
    return { promise, resolve, reject }
}

// The one cast of the file (the plan permits it): the probe takes a collection as TanStack DB's general type.
function general<C extends CollectionHandle>(collection: FerrobaseCollection<C>): Collection {
    return collection as unknown as Collection
}

/** The rows of a query or a collection whose state can be read as a list. */
interface Listing {
    readonly toArray: readonly object[]
}

function rowOf(list: Listing, id: string): Record<string, unknown> | undefined {
    const found = list.toArray.find((row) => 'id' in row && row.id === id)
    return found === undefined ? undefined : { ...found }
}

const has = (list: Listing, id: string) => rowOf(list, id) !== undefined
const titleOf = (list: Listing, id: string) => rowOf(list, id)?.title

describe('spike S1: a restored change with the Ferrobase adapter and the real server', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeAll(async () => {
        server = await startServer()
    })

    afterEach(() => {
        vi.useRealTimers()
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    afterAll(async () => {
        await server.stop()
    })

    /**
     * Alice's connection through a frame gate, with the example's two collections. With `held`, every frame of the
     * server waits in the gate until `openGate`; after it, each frame goes to the client at once.
     */
    function open(options: { held: boolean }) {
        let passing = !options.held
        const gate = new FrameGate({ pass: () => passing })
        const connection = connect({ url: server.wsUrl, userId: ALICE, webSocketFactory: gate.factory, pingAfterMs: 1e9 })
        connections.push(connection)
        const notes = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
        const authors = createFerrobaseCollection({ connection, package: 'notes', collection: schema.authors })
        const openGate = () => {
            passing = true
            gate.releaseAll()
        }
        // Gives the client `ready` and then the first snapshot, and holds every other frame.
        const deliverSnapshot = async () => {
            await gate.next((frame) => frame.t === 'ready')
            gate.releaseUntil((frame) => frame.t === 'ready')
            await gate.next((frame) => frame.t === 'snapshot')
            gate.releaseUntil((frame) => frame.t === 'snapshot')
        }
        return { gate, connection, notes, authors, openGate, deliverSnapshot }
    }

    /** The collection holds a committed sync transaction back (a `persisting` transaction does this; an overlay must not). */
    function holdsSync(notes: Notes): boolean {
        return notes._state.pendingSyncedTransactions.some((transaction) => transaction.committed)
    }

    /** No optimistic state is left on the row `id`: it shows as the synced row, or both are absent. */
    function settledRow(collection: { get(id: string): object | undefined; has(id: string): boolean; base: { has(id: string): boolean } }, id: string): boolean {
        const shown = collection.get(id)
        const pending = shown !== undefined && '$hasPendingWrites' in shown && shown.$hasPendingWrites === true
        return !pending && collection.has(id) === collection.base.has(id)
    }

    /** A connection of `user` with no gate, that changes rows on the server. */
    function writer(user = BOB) {
        const connection = connect({ url: server.wsUrl, userId: user, pingAfterMs: 1e9 })
        connections.push(connection)
        return connection
    }

    type Notes = ReturnType<typeof open>['notes']

    /** A mounted live query of the notes with these ids. */
    function notesWithIds(notes: Notes, ids: readonly string[]) {
        return mounted(createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => inArray(note.id, [...ids]))))
    }

    const insertOf = (row: NoteRow): ProbeMutation => ({ type: 'insert', key: row.id, modified: row, original: {}, changes: row })
    const updateOf = (row: Record<string, unknown> & { id: string }, set: Record<string, unknown>): ProbeMutation => ({
        type: 'update',
        key: row.id,
        modified: { ...row, ...set },
        original: row,
        changes: set,
    })
    const deleteOf = (row: NoteRow): ProbeMutation => ({ type: 'delete', key: row.id, modified: row, original: row, changes: row })
    const never = () => new Promise<void>(() => {})

    // An overlay is `pending`, so it holds no sync transaction back (facts file, S1.0: a transaction in the state
    // `persisting` holds every sync transaction of its collections). Tests S1.1 to S1.4 have the form of the brief: the
    // snapshot shows, also for other rows, while the restored change waits for its answer.

    it('S1.1 a restored insert shows before the first frame and stays after the snapshot', async () => {
        const x = noteRow('s1ins', ALICE)
        const marker = noteRow('s1mark', BOB)
        await writer().write([insertOp(NOTES, marker)])
        const alice = open({ held: true })
        const all = mounted(createLiveQueryCollection((q) => q.from({ note: alice.notes })))
        const settle = deferred()
        const restored = restoreProbe(general(alice.notes), [insertOf(x)], settle.promise)
        await untilChanged([all], () => has(all, x.id))
        expect(alice.gate.delivered).toHaveLength(0)
        await alice.deliverSnapshot()
        // The snapshot is not held back: the row of bob is the event.
        await untilChanged([all], () => has(all, marker.id))
        expect(holdsSync(alice.notes)).toBe(false)
        expect(restored.state).toBe('pending')
        expect(titleOf(all, x.id)).toBe(x.title)
        alice.openGate()
        // The server applies the insert; the overlay goes when the stream reached its commit.
        alice.connection.write([insertOp(NOTES, x)]).then(settle.resolve, settle.reject)
        await untilChanged([all], () => rowOf(all, x.id)?._version === 1)
        expect(restored.state).toBe('completed')
        expect(titleOf(all, x.id)).toBe(x.title)
    })

    it('S1.2 a restored update of a row that the store does not hold shows the new value', async () => {
        const x = noteRow('s2upd', ALICE)
        const marker = noteRow('s2mark', BOB)
        await writer(ALICE).write([insertOp(NOTES, x)])
        await writer().write([insertOp(NOTES, marker)])
        const alice = open({ held: true })
        const query = notesWithIds(alice.notes, [x.id, marker.id])
        const settle = deferred()
        restoreProbe(general(alice.notes), [updateOf(x, { title: 'restored' })], settle.promise)
        await untilChanged([query], () => titleOf(query, x.id) === 'restored')
        expect(alice.gate.delivered).toHaveLength(0)
        await alice.deliverSnapshot()
        await untilChanged([query], () => has(query, marker.id))
        // After the snapshot the server's row is in the synced rows, and the row shows the new title, not the server's.
        expect(alice.notes.base.get(x.id)?.title).toBe(x.title)
        expect(titleOf(query, x.id)).toBe('restored')
        alice.openGate()
        alice.connection.write([{ op: 'update', collection: NOTES, id: x.id, set: { title: 'restored' } }]).then(settle.resolve, settle.reject)
        await untilChanged([query], () => rowOf(query, x.id)?._version === 2)
        expect(titleOf(query, x.id)).toBe('restored')
    })

    it('S1.3 a restored delete of a row that the store does not hold hides the row after the snapshot', async () => {
        const x = noteRow('s3del', ALICE)
        const marker = noteRow('s3mark', BOB)
        await writer(ALICE).write([insertOp(NOTES, x)])
        await writer().write([insertOp(NOTES, marker)])
        const alice = open({ held: true })
        const query = notesWithIds(alice.notes, [x.id, marker.id])
        const settle = deferred()
        const restored = restoreProbe(general(alice.notes), [deleteOf(x)], settle.promise)
        await alice.deliverSnapshot()
        await untilChanged([query], () => has(query, marker.id))
        // The server's row came with the snapshot, and the overlay hides it.
        expect(alice.notes.base.has(x.id)).toBe(true)
        expect(has(query, x.id)).toBe(false)
        alice.openGate()
        alice.connection.write([{ op: 'delete', collection: NOTES, id: x.id }]).then(settle.resolve, settle.reject)
        await restored.when('settled')
        expect(has(query, x.id)).toBe(false)
        expect(alice.notes.base.has(x.id)).toBe(false)
        expect(settledRow(alice.notes, x.id)).toBe(true)
    })

    it('S1.4 a reject removes the restored changes', async () => {
        const inserted = noteRow('s4ins', ALICE)
        const updated = noteRow('s4upd', BOB)
        const deleted = noteRow('s4del', BOB)
        const marker = noteRow('s4mark', BOB)
        await writer().write([insertOp(NOTES, updated), insertOp(NOTES, deleted), insertOp(NOTES, marker)])
        const alice = open({ held: true })
        const query = notesWithIds(alice.notes, [inserted.id, updated.id, deleted.id, marker.id])
        const settles = [deferred(), deferred(), deferred()] as const
        const transactions = [
            restoreProbe(general(alice.notes), [insertOf(inserted)], settles[0].promise),
            restoreProbe(general(alice.notes), [updateOf(updated, { title: 'restored' })], settles[1].promise),
            restoreProbe(general(alice.notes), [deleteOf(deleted)], settles[2].promise),
        ]
        await alice.deliverSnapshot()
        await untilChanged([query], () => has(query, marker.id))
        expect(has(query, inserted.id)).toBe(true)
        expect(titleOf(query, updated.id)).toBe('restored')
        expect(has(query, deleted.id)).toBe(false)
        alice.openGate()
        for (const settle of settles) {
            settle.reject(new Error('refused'))
        }
        await untilChanged([query], () => !has(query, inserted.id) && titleOf(query, updated.id) === updated.title && has(query, deleted.id))
        expect(transactions.map((transaction) => transaction.state)).toEqual(['failed', 'failed', 'failed'])
    })

    it('S1.5 a resolve after the stream reached the commit leaves no optimistic state', async () => {
        const x = noteRow('s5ins', ALICE)
        const alice = open({ held: false })
        const query = notesWithIds(alice.notes, [x.id])
        const written = alice.connection.write([insertOp(NOTES, x)])
        const transaction = restoreProbe(general(alice.notes), [insertOf(x)], written)
        await untilChanged([query], () => has(query, x.id))
        await transaction.when('settled')
        await untilChanged([query], () => rowOf(query, x.id)?._version === 1)
        expect(transaction.state).toBe('completed')
        expect(titleOf(query, x.id)).toBe(x.title)
        expect(alice.notes.base.has(x.id)).toBe(true)
        expect(settledRow(alice.notes, x.id)).toBe(true)
    })

    it('S1.6 a row that a key set holds is kept after a restored update of it settles, by resolve and by reject', async () => {
        // The example's guard (server/index.ts) refuses a note whose author is not the writer's own: Alice writes the
        // notes of her author on a second connection.
        const other = writer(ALICE)
        await other.write([insertOp(AUTHORS, { id: ALICE, name: 'Alice', user: ALICE })])
        const first = noteRow('s6n1', ALICE, ALICE)
        const second = noteRow('s6n2', ALICE, ALICE)
        await other.write([insertOp(NOTES, first), insertOp(NOTES, second)])

        // The example's query: the notes with their author, through the key set of the authors.
        function joined(alice: ReturnType<typeof open>) {
            return mounted(
                createLiveQueryCollection((q) =>
                    q
                        .from({ note: alice.notes.fetchRelations('author') })
                        .join({ author: alice.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                        .select(({ note, author }) => ({ id: note.id, authorName: author?.name }))
                )
            )
        }
        const nameIn = (list: Listing, id: string) => rowOf(list, id)?.authorName

        // By resolve: the probe's update is written to the server, and settles when the stream reached the commit.
        const one = open({ held: false })
        const query = joined(one)
        await untilChanged([query], () => nameIn(query, first.id) === 'Alice')
        const stored = one.authors.base.get(ALICE)
        expect(stored?.name).toBe('Alice')
        const resolved = restoreProbe(
            general(one.authors),
            [updateOf({ ...stored, id: ALICE }, { name: 'Alice R' })],
            one.connection.write([{ op: 'update', collection: AUTHORS, id: ALICE, set: { name: 'Alice R' } }])
        )
        await untilChanged([query], () => nameIn(query, first.id) === 'Alice R')
        await resolved.when('settled')
        // A later change of the server is the event after which the sweep of the settled transaction has run.
        const after = noteRow('s6m1', ALICE, ALICE)
        await other.write([insertOp(NOTES, after)])
        await untilChanged([query], () => has(query, after.id))
        expect(nameIn(query, first.id)).toBe('Alice R')
        expect(one.authors.base.get(ALICE)?.name).toBe('Alice R')
        expect(settledRow(one.authors, ALICE)).toBe(true)

        // By reject: a second run, on a connection of its own.
        const two = open({ held: false })
        const again = joined(two)
        await untilChanged([again], () => nameIn(again, second.id) === 'Alice R')
        const settle = deferred()
        const rejected = restoreProbe(general(two.authors), [updateOf({ ...two.authors.base.get(ALICE), id: ALICE }, { name: 'Alice X' })], settle.promise)
        await untilChanged([again], () => nameIn(again, second.id) === 'Alice X')
        settle.reject(new Error('refused'))
        await untilChanged([again], () => nameIn(again, second.id) === 'Alice R')
        expect(rejected.state).toBe('failed')
        const later = noteRow('s6m2', ALICE, ALICE)
        await other.write([insertOp(NOTES, later)])
        await untilChanged([again], () => has(again, later.id))
        expect(nameIn(again, second.id)).toBe('Alice R')
        expect(two.authors.base.get(ALICE)?.name).toBe('Alice R')
    })

    it('S1.7 a restored transaction stays when a later transaction on the same row fails', async () => {
        // The later update is of a note of bob: the server refuses it (`rule_denied`). The example's hook refuses a
        // title of only spaces at create only, so an update with such a title would be applied. The overlay is
        // `pending`: it stays because it is in a scope of its own (tests/overlay-facts.test.ts, O5, proves both scopes).
        const x = noteRow('s7upd', BOB)
        await writer().write([insertOp(NOTES, x)])
        const alice = open({ held: false })
        const query = notesWithIds(alice.notes, [x.id])
        await untilChanged([query], () => titleOf(query, x.id) === x.title)
        const restored = restoreProbe(general(alice.notes), [updateOf(x, { title: 'restored' })], never())
        await untilChanged([query], () => titleOf(query, x.id) === 'restored')
        const later = alice.notes.update(x.id, (draft) => {
            draft.title = 'later'
        })
        await untilChanged([query], () => titleOf(query, x.id) === 'later')
        await expect(later.when('settled')).rejects.toMatchObject({ code: 'rule_denied' })
        await untilChanged([query], () => titleOf(query, x.id) !== 'later')
        expect(titleOf(query, x.id)).toBe('restored')
        expect(restored.state).toBe('pending')
    })

    it('S1.8 the app can change a row that only a restored insert holds', async () => {
        const x = noteRow('s8ins', ALICE)
        const alice = open({ held: true })
        const query = notesWithIds(alice.notes, [x.id])
        // The insert waits in the connection before the app's change, as a restored entry does (spec section 9).
        const restored = restoreProbe(general(alice.notes), [insertOf(x)], alice.connection.write([insertOp(NOTES, x)]))
        await untilChanged([query], () => has(query, x.id))
        const edit = alice.notes.update(x.id, (draft) => {
            draft.title = 'edited'
        })
        await untilChanged([query], () => titleOf(query, x.id) === 'edited')
        expect(alice.gate.delivered).toHaveLength(0)
        alice.openGate()
        await edit.when('settled')
        await untilChanged([query], () => rowOf(query, x.id)?._version === 2)
        expect(restored.state).toBe('completed')
        expect(titleOf(query, x.id)).toBe('edited')
    })

    // A collection with no `gcTime` in its config is cleaned up 5 minutes after its last subscriber left (DB
    // `collection/lifecycle.ts`, `DEFAULT_GC_TIME_MS`). The guard of the garbage collection counts only `persisting`
    // transactions, so an overlay does not keep its collection. The two tests are one fact: without a subscription the
    // collection and the overlay go; with a subscription that the queue holds, both stay.
    const PAST_GC_MS = 6 * 60_000

    /** Alice's notes after a query ran on them and lost its subscriber, with fake timers on: the garbage collection is due. */
    async function unsubscribedNotes(markerName: string) {
        const marker = noteRow(markerName, BOB)
        await writer().write([insertOp(NOTES, marker)])
        const alice = open({ held: false })
        const first = createLiveQueryCollection((q) => q.from({ note: alice.notes }).where(({ note }) => eq(note.id, marker.id)))
        const subscription = first.subscribeChanges(() => {})
        await first.toArrayWhenReady()
        expect(has(first, marker.id)).toBe(true)
        // TanStack DB's cleanup queue reads `performance.now()`.
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date', 'performance'] })
        return { alice, leave: () => subscription.unsubscribe() }
    }

    it('S1.9a a collection with an overlay and no subscriber is cleaned up, and the overlay is lost', async () => {
        const x = noteRow('s9ains', ALICE)
        const { alice, leave } = await unsubscribedNotes('s9amark')
        // The first probe: the queue's overlay holds a subscription of its collection (S1.9b), so it cannot show this fact.
        const restored = testOverlay([{ ...insertOf(x), collection: general(alice.notes) }], { order: 0 })
        expect(alice.notes.has(x.id)).toBe(true)
        leave()
        // The async form: the cleanup queue sets its timer in a microtask.
        await vi.advanceTimersByTimeAsync(PAST_GC_MS)
        expect(alice.notes.status).toBe('cleaned-up')
        vi.useRealTimers()
        // A new query starts the collection again. The overlay is not shown again: the row of the snapshot shows, the
        // restored row does not.
        const other = noteRow('s9aother', BOB)
        await writer().write([insertOp(NOTES, other)])
        const query = notesWithIds(alice.notes, [x.id, other.id])
        await untilChanged([query], () => has(query, other.id))
        expect(has(query, x.id)).toBe(false)
        expect(restored.state).toBe('pending')
    })

    it('S1.9b a subscription that the queue holds keeps the collection and the overlay until a query mounts', async () => {
        const x = noteRow('s9bins', ALICE)
        const { alice, leave } = await unsubscribedNotes('s9bmark')
        const settle = deferred()
        const restored = restoreProbe(general(alice.notes), [insertOf(x)], settle.promise)
        const hold = alice.notes.subscribeChanges(() => {}, { includeInitialState: false })
        leave()
        await vi.advanceTimersByTimeAsync(PAST_GC_MS)
        expect(alice.notes.status).toBe('ready')
        vi.useRealTimers()
        const query = notesWithIds(alice.notes, [x.id])
        await untilChanged([query], () => has(query, x.id))
        expect(titleOf(query, x.id)).toBe(x.title)
        alice.connection.write([insertOp(NOTES, x)]).then(settle.resolve, settle.reject)
        await untilChanged([query], () => rowOf(query, x.id)?._version === 1)
        expect(restored.state).toBe('completed')
        hold.unsubscribe()
    })

    describe('what a mutation handler and a transaction give', () => {
        interface Recorded {
            type: string
            key: unknown
            globalKey: string
            original: object
            modified: object
            changes: object
        }

        /** A collection of alice's notes, made with `ferrobaseCollection`, whose handlers record each mutation. */
        function recording(connection: Connection) {
            const calls: Recorded[][] = []
            const record = ({ transaction }: { transaction: { mutations: readonly Recorded[] } }) => {
                calls.push(transaction.mutations.map(({ type, key, globalKey, original, modified, changes }) => ({ type, key, globalKey, original, modified, changes })))
                return Promise.resolve()
            }
            const collection = createCollection({
                ...ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }),
                onInsert: record,
                onUpdate: record,
                onDelete: record,
            })
            return { collection, calls }
        }

        it('S1.10 the global key of a real mutation has the form of the probe', async () => {
            const alice = open({ held: false })
            const { collection, calls } = recording(alice.connection)
            const x = noteRow('s10ins', ALICE)
            await collection.insert(x).when('settled')
            expect(calls).toHaveLength(1)
            expect(calls[0]?.[0]?.globalKey).toBe(`KEY::${JSON.stringify([collection.id, 'string', x.id])}`)

            // A view of `fetchRelations`: the key holds the id of the base collection, not the view's.
            const view = alice.notes.fetchRelations('author')
            expect(view.id).not.toBe(alice.notes.id)
            const y = noteRow('s10view', ALICE)
            const transaction = createTransaction({ autoCommit: false, mutationFn: () => Promise.resolve() })
            transaction.mutate(() => {
                view.insert(y)
            })
            expect(transaction.mutations.map((mutation) => mutation.globalKey)).toEqual([`KEY::${JSON.stringify([alice.notes.id, 'string', y.id])}`])
            transaction.rollback()
        })

        it('S1.11 a mutation handler gets original, modified and changes', async () => {
            const x = noteRow('s11upd', BOB)
            await writer().write([insertOp(NOTES, x)])
            const alice = open({ held: false })
            const { collection, calls } = recording(alice.connection)
            const query = mounted(createLiveQueryCollection((q) => q.from({ note: collection }).where(({ note }) => eq(note.id, x.id))))
            await untilChanged([query], () => has(query, x.id))
            await collection
                .update(x.id, (draft) => {
                    draft.title = 'changed'
                })
                .when('settled')
            const y = noteRow('s11ins', ALICE)
            await collection.insert(y).when('settled')
            expect(calls).toHaveLength(2)
            const [update] = calls[0] ?? []
            expect(update?.type).toBe('update')
            expect(update?.original).toMatchObject({ ...x, _version: 1 })
            expect(update?.modified).toMatchObject({ ...x, title: 'changed', _version: 1 })
            expect(update?.changes).toEqual({ title: 'changed' })
            const [insert] = calls[1] ?? []
            expect(insert?.type).toBe('insert')
            expect(insert?.original).toEqual({})
            expect(insert?.modified).toMatchObject(y)
        })

        it('S1.12 a config key utils.ferrobase is readable as mutation.collection.utils.ferrobase', async () => {
            const alice = open({ held: false })
            const addresses: unknown[] = []
            const collection = createCollection({
                ...ferrobaseCollection({ connection: alice.connection, package: 'notes', collection: schema.notes }),
                utils: { ferrobase: { address: NOTES } },
                onInsert: ({ transaction }) => {
                    for (const mutation of transaction.mutations) {
                        const utils: Record<string, unknown> = mutation.collection.utils
                        const info = utils.ferrobase
                        addresses.push(typeof info === 'object' && info !== null && 'address' in info ? info.address : undefined)
                    }
                    return Promise.resolve()
                },
            })
            await collection.insert(noteRow('s12ins', ALICE)).when('settled')
            expect(addresses).toEqual([NOTES])
        })

        it('S1.13 createTransaction with a mutation function over two collections calls it one time with the mutations of both, in the order of the calls', async () => {
            const alice = open({ held: false })
            const calls: string[][] = []
            const transaction: Transaction = createTransaction({
                autoCommit: false,
                mutationFn: ({ transaction: running }) => {
                    calls.push(running.mutations.map((mutation) => `${mutation.type}:${String(mutation.key)}`))
                    return Promise.resolve()
                },
            })
            const author = { id: testId('s13auth'), name: 'Someone', user: ALICE }
            const n = noteRow('s13note', ALICE)
            transaction.mutate(() => {
                alice.authors.insert(author)
                alice.notes.insert(n)
            })
            await transaction.commit()
            expect(calls).toEqual([[`insert:${author.id}`, `insert:${n.id}`]])
        })
    })
})
