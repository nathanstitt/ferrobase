// The facts of the hold as it is without a queue (2a: T1a, T1b), and of the overlay with entries that wait for their
// answer (T2 to T4), on the real Ferrobase adapter against the real server (facts file, T1 to T4; 2c spec section 9).
//
// A write that waits for its answer is made with the gate's `holdWrites`: the client's `write` frame waits on the
// uplink, so the server sends no `writeResult`, and its other frames still come. One server for the file; each test
// uses its own row ids. No test waits on time, but T1b: it waits for the reject of a write at its wait limit (the
// `maxWriteWaitMs` seam), which is an event.

import { type Collection, createLiveQueryCollection, eq, inArray, type Transaction } from '@tanstack/db'
import { afterAll, afterEach, beforeAll, describe, expect, it, onTestFinished } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, createFerrobaseCollection, type FerrobaseCollection, type Row, type WriteOp } from '../src/index.ts'
import type { CollectionHandle } from '../src/schema.ts'
import { FrameGate } from './frame-gate.ts'
import { connectAs, mounted, testId, untilChanged, untilLoaded } from './helpers.ts'
import { dropOverlay, type ProbeMutation, refuseOverlay, showOverlay } from './overlay-kit.ts'
import { startServer, type TestServer } from './server.ts'

const NOTES = 'notes/notes'
const AUTHORS = 'notes/authors'
const ALICE = testId('alice')
const BOB = testId('bob')

/** A note row as the server stores it (no `_version`). A type alias, so that it is a `Row`. */
type NoteRow = { id: string; title: string; private: boolean; owner: string; author: string | null }
const noteRow = (name: string, owner: string, author: string | null = null): NoteRow => ({ id: testId(name), title: `Note ${name}`, private: false, owner, author })
const insertOp = (collection: string, row: Row): WriteOp => ({ op: 'insert', collection, row })

// The one cast of the file: the overlay takes a collection as TanStack DB's general type.
function general<C extends CollectionHandle>(collection: FerrobaseCollection<C>): Collection {
    return collection as unknown as Collection
}

interface Listing {
    readonly toArray: readonly object[]
}
function rowOf(list: Listing, id: string): Record<string, unknown> | undefined {
    const found = list.toArray.find((row) => 'id' in row && row.id === id)
    return found === undefined ? undefined : { ...found }
}
const has = (list: Listing, id: string) => rowOf(list, id) !== undefined
const titleOf = (list: Listing, id: string) => rowOf(list, id)?.title

const insertOf = (row: NoteRow): ProbeMutation => ({ type: 'insert', key: row.id, modified: row, original: {}, changes: row })
const updateOf = (row: Record<string, unknown> & { id: string }, set: Record<string, unknown>): ProbeMutation => ({ type: 'update', key: row.id, modified: { ...row, ...set }, original: row, changes: set })
const deleteOf = (row: NoteRow): ProbeMutation => ({ type: 'delete', key: row.id, modified: row, original: row, changes: row })

const overlay = (collection: Collection, mutation: ProbeMutation): Transaction => showOverlay([{ ...mutation, collection }])

/** Ends the overlay with the answer of the server: `ok` drops it, a refusal ends it and gives the code. */
function settleWith(transaction: Transaction, written: Promise<unknown>): Promise<string> {
    return written.then(
        () => {
            dropOverlay(transaction)
            return 'ok'
        },
        (error: unknown) => {
            refuseOverlay(transaction)
            return typeof error === 'object' && error !== null && 'code' in error ? String(error.code) : 'error'
        }
    )
}

describe('facts: the hold without a queue, and the overlay, with the Ferrobase adapter and the real server', () => {
    let server: TestServer
    const connections: Connection[] = []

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

    /**
     * Alice's connection through a frame gate, with the example's two collections. With `held`, every frame of the
     * server waits in the gate until `openGate`. With `holdWrites`, each `write` frame of alice waits on the uplink
     * until `answer`.
     */
    function open(options: { held: boolean; holdWrites?: boolean; maxWriteWaitMs?: number }) {
        let passing = !options.held
        const gate = new FrameGate({ pass: () => passing, holdWrites: options.holdWrites ?? false })
        const connection = connect({
            url: server.wsUrl,
            auth: (reason) => server.tokenFor(ALICE, reason === 'refused'),
            webSocketFactory: gate.factory,
            pingAfterMs: 1e9,
            ...(options.maxWriteWaitMs === undefined ? {} : { maxWriteWaitMs: options.maxWriteWaitMs }),
        })
        connections.push(connection)
        const notes = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
        const authors = createFerrobaseCollection({ connection, package: 'notes', collection: schema.authors })
        const openGate = () => {
            passing = true
            gate.releaseAll()
        }
        const closeGate = () => {
            passing = false
        }
        // Sends the writes that wait on the uplink, and gives the client every frame of the answers. The gate sees an
        // answer only in a frame that it holds, so it holds the frames for that time.
        const answer = async () => {
            passing = false
            await gate.flushUplink()
            openGate()
        }
        // Gives the client `ready` and then the first snapshot, and holds every other frame.
        const deliverSnapshot = async () => {
            await gate.next((frame) => frame.t === 'ready')
            gate.releaseUntil((frame) => frame.t === 'ready')
            await gate.next((frame) => frame.t === 'snapshot')
            gate.releaseUntil((frame) => frame.t === 'snapshot')
        }
        return { gate, connection, notes, authors, openGate, closeGate, deliverSnapshot, answer }
    }
    type Alice = ReturnType<typeof open>
    type Notes = Alice['notes']

    /** The collection holds a committed sync transaction back. */
    const holdsSync = (notes: Notes) => notes._state.pendingSyncedTransactions.some((transaction) => transaction.committed)

    /** No optimistic state is left on the row `id`: it shows as the synced row, or both are absent. */
    function settledRow(collection: { get(id: string): object | undefined; has(id: string): boolean; base: { has(id: string): boolean } }, id: string): boolean {
        const shown = collection.get(id)
        const pending = shown !== undefined && '$hasPendingWrites' in shown && shown.$hasPendingWrites === true
        return !pending && collection.has(id) === collection.base.has(id)
    }

    /** A connection of `user` with no gate, that changes rows on the server. */
    function writer(user = BOB) {
        const connection = connectAs(server, user, { pingAfterMs: 1e9 })
        connections.push(connection)
        return connection
    }
    const notesWithIds = (notes: Notes, ids: readonly string[]) => mounted(createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => inArray(note.id, [...ids]))))

    /** The titles that `id` showed in `query`, in order, with no repeat; `(gone)` when it left the query. */
    function titles(query: ReturnType<typeof notesWithIds>, id: string): unknown[] {
        const seen: unknown[] = []
        const subscription = query.subscribeChanges(
            (changes) => {
                for (const change of changes) {
                    const title = change.type === 'delete' ? '(gone)' : change.value.title
                    if (change.key === id && seen.at(-1) !== title) {
                        seen.push(title)
                    }
                }
            },
            { includeInitialState: true }
        )
        onTestFinished(() => subscription.unsubscribe())
        return seen
    }

    /** Bob adds `row`; its `change` frame reaches alice's client, and the gate is open again after it. */
    async function changeOfBobReaches(alice: Alice, row: NoteRow) {
        alice.closeGate()
        await writer().write([insertOp(NOTES, row)])
        await alice.gate.next((frame) => frame.t === 'change')
        alice.openGate()
    }

    it('T1a without a queue (2a): an online write with no answer holds the changes of other users of its collection until it is answered', async () => {
        const x = noteRow('t1x', ALICE)
        const other = noteRow('t1other', BOB)
        await writer(ALICE).write([insertOp(NOTES, x)])
        const alice = open({ held: false, holdWrites: true })
        const query = notesWithIds(alice.notes, [x.id, other.id])
        await untilChanged([query], () => has(query, x.id))
        const transaction = alice.notes.update(x.id, (row) => {
            row.title = 'edited'
        })
        expect(transaction.state).toBe('persisting')
        await changeOfBobReaches(alice, other)
        expect(holdsSync(alice.notes)).toBe(true)
        expect(alice.notes.base.has(other.id)).toBe(false)
        expect(has(query, other.id)).toBe(false)
        // The answer comes: the hold ends.
        await alice.answer()
        await transaction.when('settled')
        await untilChanged([query], () => has(query, other.id))
        expect(titleOf(query, x.id)).toBe('edited')
    })

    it('T1b without a queue (2a): the hold ends at the wait limit of the write (60 s in the product), with a reject', async () => {
        const x = noteRow('t1bx', ALICE)
        const other = noteRow('t1bother', BOB)
        await writer(ALICE).write([insertOp(NOTES, x)])
        const alice = open({ held: false, holdWrites: true, maxWriteWaitMs: 300 })
        const query = notesWithIds(alice.notes, [x.id, other.id])
        await untilChanged([query], () => has(query, x.id))
        const transaction = alice.notes.update(x.id, (row) => {
            row.title = 'edited'
        })
        await changeOfBobReaches(alice, other)
        expect(holdsSync(alice.notes)).toBe(true)
        await expect(transaction.when('settled')).rejects.toMatchObject({ code: 'unknown_outcome' })
        await untilChanged([query], () => has(query, other.id))
        expect(titleOf(query, x.id)).toBe(x.title)
    })

    it('T2 overlay: the changes show before any frame; the snapshot and live changes are not held while the entries wait; no old value at the answers', async () => {
        const x = noteRow('t2upd', ALICE)
        const gone = noteRow('t2del', ALICE)
        const made = noteRow('t2ins', ALICE)
        const marker = noteRow('t2mark', BOB)
        const later = noteRow('t2later', BOB)
        const second = writer(ALICE)
        await second.write([insertOp(NOTES, x), insertOp(NOTES, gone)])
        await writer().write([insertOp(NOTES, marker)])
        const alice = open({ held: true, holdWrites: true })
        const query = notesWithIds(alice.notes, [x.id, gone.id, made.id, marker.id, later.id])
        const seen = titles(query, x.id)
        const waiting = [overlay(general(alice.notes), updateOf(x, { title: 'queued' })), overlay(general(alice.notes), insertOf(made)), overlay(general(alice.notes), deleteOf(gone))] as const
        await untilChanged([query], () => titleOf(query, x.id) === 'queued' && has(query, made.id))
        expect(alice.gate.delivered).toHaveLength(0)
        // The snapshot is not held: the row of bob shows, and the subset load ends.
        await alice.deliverSnapshot()
        await untilChanged([query], () => has(query, marker.id))
        expect(holdsSync(alice.notes)).toBe(false)
        await untilLoaded(alice.notes)
        expect(alice.notes.base.has(gone.id)).toBe(true)
        expect([titleOf(query, x.id), has(query, made.id), has(query, gone.id)]).toEqual(['queued', true, false])
        alice.openGate()
        // The queue sends the three entries; they wait on the uplink (no answer).
        const answers = [
            settleWith(waiting[0], alice.connection.write([{ op: 'update', collection: NOTES, id: x.id, set: { title: 'queued' } }])),
            settleWith(waiting[1], alice.connection.write([insertOp(NOTES, made)])),
            settleWith(waiting[2], alice.connection.write([{ op: 'delete', collection: NOTES, id: gone.id }])),
        ]
        // While they wait: a change of `x` by another session is applied below the overlay, and a new note of bob shows.
        // (The change of `x` makes no event of the query: the overlay hides it. So it goes first, and the test waits for
        // the note of bob, which the stream brings after it.)
        await second.write([{ op: 'update', collection: NOTES, id: x.id, set: { private: true } }])
        await writer().write([insertOp(NOTES, later)])
        await untilChanged([query], () => has(query, later.id))
        expect(alice.notes.base.get(x.id)).toMatchObject({ private: true, _version: 2 })
        expect(rowOf(query, x.id)).toMatchObject({ title: 'queued', private: false })
        expect(waiting.map((transaction) => transaction.state)).toEqual(['pending', 'pending', 'pending'])
        // The answers.
        await alice.answer()
        expect(await Promise.all(answers)).toEqual(['ok', 'ok', 'ok'])
        await untilChanged([query], () => rowOf(query, x.id)?._version === 3 && rowOf(query, made.id)?._version === 1)
        expect(rowOf(query, x.id)).toMatchObject({ title: 'queued', private: true })
        expect(has(query, gone.id)).toBe(false)
        expect([x.id, made.id, gone.id].map((id) => settledRow(alice.notes, id))).toEqual([true, true, true])
        // `x` showed only the queued title, from the first frame to the end.
        expect(seen).toEqual(['queued'])
    })

    it('T3 overlay: a refused entry leaves the screen, and the server row shows; a later overlay on the row stays', async () => {
        const theirs = noteRow('t3theirs', BOB)
        await writer().write([insertOp(NOTES, theirs)])
        const alice = open({ held: false, holdWrites: true })
        const query = notesWithIds(alice.notes, [theirs.id])
        await untilChanged([query], () => has(query, theirs.id))
        const waiting = overlay(general(alice.notes), updateOf(theirs, { title: 'mine now' }))
        const stays = overlay(general(alice.notes), updateOf({ ...theirs, title: 'mine now' }, { private: true }))
        await untilChanged([query], () => titleOf(query, theirs.id) === 'mine now')
        const answer = settleWith(waiting, alice.connection.write([{ op: 'update', collection: NOTES, id: theirs.id, set: { title: 'mine now' } }]))
        await alice.answer()
        expect(await answer).toBe('rule_denied')
        expect(waiting.state).toBe('failed')
        expect(stays.state).toBe('pending')
        refuseOverlay(stays)
        await untilChanged([query], () => titleOf(query, theirs.id) === theirs.title)
        expect(settledRow(alice.notes, theirs.id)).toBe(true)
    })

    it('T4 overlay: a row that a key set holds is kept after an overlay of it ends, by ok and by a refusal', async () => {
        // The example's guard (server/index.ts) refuses a note whose author is not the writer's own: Alice writes the
        // notes of her author on a second connection.
        const other = writer(ALICE)
        await other.write([insertOp(AUTHORS, { id: ALICE, name: 'Alice', user: ALICE })])
        const first = noteRow('t4n1', ALICE, ALICE)
        await other.write([insertOp(NOTES, first)])
        const alice = open({ held: false })
        // The example's query: the notes with their author, through the key set of the authors.
        const query = mounted(
            createLiveQueryCollection((q) =>
                q
                    .from({ note: alice.notes.fetchRelations('author') })
                    .join({ author: alice.authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                    .select(({ note, author }) => ({ id: note.id, authorName: author?.name }))
            )
        )
        const nameIn = (id: string) => rowOf(query, id)?.authorName
        await untilChanged([query], () => nameIn(first.id) === 'Alice')
        const accepted = overlay(general(alice.authors), updateOf({ ...alice.authors.base.get(ALICE), id: ALICE }, { name: 'Alice R' }))
        await untilChanged([query], () => nameIn(first.id) === 'Alice R')
        expect(await settleWith(accepted, alice.connection.write([{ op: 'update', collection: AUTHORS, id: ALICE, set: { name: 'Alice R' } }]))).toBe('ok')
        const refused = overlay(general(alice.authors), updateOf({ ...alice.authors.base.get(ALICE), id: ALICE }, { name: 'Alice X' }))
        await untilChanged([query], () => nameIn(first.id) === 'Alice X')
        refuseOverlay(refused)
        // A later change of the server is the event after which the sweep of the ended overlays has run.
        const after = noteRow('t4n2', ALICE, ALICE)
        await other.write([insertOp(NOTES, after)])
        await untilChanged([query], () => has(query, after.id))
        expect(nameIn(first.id)).toBe('Alice R')
        expect(alice.authors.base.get(ALICE)?.name).toBe('Alice R')
        expect(settledRow(alice.authors, ALICE)).toBe(true)
    })
})
