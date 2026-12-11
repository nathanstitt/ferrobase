// The restore of the queue against the real server (sync 2c spec section 9, "Start" and "How a change stays on the
// screen"; plan Task 15): a stored change shows again after a restart before any frame of the server comes, the
// snapshot shows under it, and each restored write is applied one time. A `FrameGate` in front of each connection of
// alice holds the server's frames; bob (no gate) reads and changes the server's rows. Each wait is a change of a
// collection or a query, `whenIdle()`, a storage step or a gate event. A test that hangs fails at vitest's time-out with
// the name of its wait (`at`).

import { createLiveQueryCollection, createTransaction, eq } from '@tanstack/db'
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, onTestFailed } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { writeMutations } from '../src/collection.ts'
import { queueLinkOf } from '../src/connection.ts'
import { type Connection, connect, createFerrobaseCollection, type Row, type WriteOp } from '../src/index.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import type { WriteQueue } from '../src/queue.ts'
import type { QueueStorage, StoredMutation } from '../src/queue-storage.ts'
import { faulty } from './faulty-storage.ts'
import { FrameGate } from './frame-gate.ts'
import { mounted, testId, untilChanged } from './helpers.ts'
import { observed } from './queue-kit.ts'
import { startServer, type TestServer } from './server.ts'

const NOTES = 'notes/notes'

/** A note row as the server stores it (no `_version`). A type alias, so that it is a `Row`. */
type NoteRow = { id: string; title: string; private: boolean; owner: string; author: string | null }

const noteRow = (name: string, owner: string, author: string | null = null): NoteRow => ({ id: testId(name), title: `Note ${name}`, private: false, owner: testId(owner), author })
const insertOp = (collection: string, row: Row): WriteOp => ({ op: 'insert', collection, row })

interface Listing {
    readonly toArray: readonly object[]
}
function rowOf(list: Listing, id: string): Record<string, unknown> | undefined {
    const found = list.toArray.find((row) => 'id' in row && row.id === id)
    return found === undefined ? undefined : { ...found }
}
const has = (list: Listing, id: string) => rowOf(list, id) !== undefined
const titleOf = (list: Listing, id: string) => rowOf(list, id)?.title

// The wait that a test is in: a test that hangs fails at vitest's time-out, and its message then names this wait.
let waitingAt = ''

/** Awaits `promise` as the wait `label`: a hang fails with that name. */
async function at<T>(label: string, promise: Promise<T>): Promise<T> {
    waitingAt = label
    const value = await promise
    waitingAt = ''
    return value
}

function queueOf(connection: Connection): WriteQueue {
    const queue = connection.queue
    if (queue === undefined) throw new Error('the connection has no queue')
    return queue
}

describe('the restore of the queue with the real server', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeAll(async () => {
        server = await startServer()
    })

    beforeEach(() => {
        waitingAt = ''
        onTestFailed(({ task }) => {
            const error = task.result?.errors?.[0]
            if (error !== undefined && waitingAt !== '') error.message = `${error.message} (the test waited at: ${waitingAt})`
        })
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) connection.close()
    })

    afterAll(async () => {
        await server.stop()
    })

    /** A connection of `user` with no gate, that reads and changes the server's rows. */
    function writer(user: string) {
        const connection = connect({ url: server.wsUrl, userId: testId(user), pingAfterMs: 1e9 })
        connections.push(connection)
        return connection
    }

    /** A mounted live query of all notes on bob's own connection: the rows of the server. */
    function serverNotes() {
        const notes = createFerrobaseCollection({ connection: writer('bob'), package: 'notes', collection: schema.notes })
        return mounted(createLiveQueryCollection((q) => q.from({ note: notes })))
    }

    /**
     * A connection of `user` with a queue over `inner` (through `faulty` and `observed`), through a gate that holds every
     * frame of the server until `openGate`. `register` names the collections that it makes (both when left out).
     */
    function run(user: string, inner: QueueStorage, options: { register?: readonly ('notes' | 'authors')[]; holdWrites?: boolean } = {}) {
        let passing = false
        const gate = new FrameGate({ pass: () => passing, holdWrites: options.holdWrites ?? false })
        const { storage: failing, faults } = faulty(inner)
        const watch = observed(failing)
        const connection = connect({ url: server.wsUrl, userId: testId(user), webSocketFactory: gate.factory, pingAfterMs: 1e9, queue: watch.storage })
        connections.push(connection)
        const register = options.register ?? ['notes', 'authors']
        const notes = register.includes('notes') ? createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes }) : null
        const authors = register.includes('authors') ? createFerrobaseCollection({ connection, package: 'notes', collection: schema.authors }) : null
        const openGate = () => {
            passing = true
            gate.releaseAll()
        }
        const closeGate = () => {
            passing = false
        }
        // Gives the client `ready` and the first snapshot, and holds every other frame.
        const deliverSnapshot = async () => {
            await at('ready', gate.next((frame) => frame.t === 'ready'))
            gate.releaseUntil((frame) => frame.t === 'ready')
            await at('the snapshot', gate.next((frame) => frame.t === 'snapshot'))
            gate.releaseUntil((frame) => frame.t === 'snapshot')
        }
        const notesOf = () => {
            if (notes === null) throw new Error('the run registered no notes')
            return notes
        }
        const authorsOf = () => {
            if (authors === null) throw new Error('the run registered no authors')
            return authors
        }
        const allNotes = () => mounted(createLiveQueryCollection((q) => q.from({ note: notesOf() })))
        return { gate, connection, queue: queueOf(connection), faults, watch, notes: notesOf, authors: authorsOf, allNotes, openGate, closeGate, deliverSnapshot }
    }

    type Run = ReturnType<typeof run>

    /** A first run that saw `seen` in its first snapshot and then lost its socket for good: the gate holds every later frame. */
    async function offlineRun(user: string, inner: QueueStorage, seen: readonly NoteRow[] = []) {
        const first = run(user, inner)
        const query = first.allNotes()
        await first.deliverSnapshot()
        await at('the rows of the first snapshot', untilChanged([query], () => seen.every((row) => has(query, row.id))))
        first.gate.drop()
        return { ...first, query }
    }

    /** The process of `first` dies after its `count` adds completed. */
    async function die(first: Run, count: number) {
        await at('the adds of the first run', first.faults.untilDone('add', count))
        first.faults.kill()
        first.connection.close()
    }

    /** The stored mutations of each `add` of `target`. */
    const addedMutations = (target: Run) => target.watch.added.map((entry) => JSON.parse(entry.mutations) as StoredMutation[])

    /** The write frames that the gate's connection sent. */
    const writesOf = (target: Run) => target.gate.sent.filter((held) => held.frame.t === 'write').map((held) => held.frame)

    it('the handler gives the queue the mutations of its transaction', async () => {
        const first = run('alice', memoryQueue())
        const row = noteRow('hmnote', 'alice')
        await at('the insert', first.notes().insert(row).when('settled'))
        await at('the update', first.notes().update(row.id, (draft) => {
            draft.title = 'changed'
        }).when('settled'))
        const [inserted, updated] = addedMutations(first)
        expect(inserted).toEqual([{ collection: NOTES, type: 'insert', key: row.id, modified: expect.objectContaining(row), original: {}, changes: expect.objectContaining(row) }])
        expect(updated).toEqual([
            {
                collection: NOTES,
                type: 'update',
                key: row.id,
                modified: expect.objectContaining({ ...row, title: 'changed' }),
                original: expect.objectContaining(row),
                changes: { title: 'changed' },
            },
        ])
        const keys = [...(inserted ?? []), ...(updated ?? [])].flatMap((mutation) => [...Object.keys(mutation.modified), ...Object.keys(mutation.original), ...Object.keys(mutation.changes)])
        expect(keys.length).toBeGreaterThan(0)
        expect(keys.filter((key) => key.startsWith('$'))).toEqual([])
    })

    /** Bob's notes B and C; a first run of alice saw them, inserted A, changed the title of B and deleted C, and died. */
    async function restartedWithThreeWrites(prefix: string, inner: QueueStorage) {
        const user = 'alice'
        const a = noteRow(`${prefix}a`, user)
        // Another session of alice makes B and C (the brief says bob: only the owner of a note can change or delete it,
        // so alice's stored update and delete need notes of alice).
        const ownB = noteRow(`${prefix}b`, user)
        const c = noteRow(`${prefix}c`, user)
        await at('the rows of the server', writer(user).write([insertOp(NOTES, ownB), insertOp(NOTES, c)]))
        const first = await offlineRun(user, inner, [ownB, c])
        first.notes().insert(a)
        first.notes().update(ownB.id, (draft) => {
            draft.title = 'new title'
        })
        first.notes().delete(c.id)
        await die(first, 3)
        return { user, a, b: ownB, c, first }
    }

    it('after a restart the stored insert, update and delete show before any frame comes', async () => {
        const inner = memoryQueue()
        const { user, a, b, c } = await restartedWithThreeWrites('rs1', inner)
        const second = run(user, inner)
        const query = second.allNotes()
        await at('the restored rows', untilChanged([query], () => has(query, a.id) && titleOf(query, b.id) === 'new title'))
        expect(has(query, c.id)).toBe(false)
        expect(second.gate.delivered).toEqual([])
    })

    it('after the release each restored write is applied one time and no optimistic state is left', async () => {
        const inner = memoryQueue()
        const { user, a, b, c } = await restartedWithThreeWrites('rs2', inner)
        const second = run(user, inner)
        const query = second.allNotes()
        await at('the restored rows', untilChanged([query], () => has(query, a.id) && titleOf(query, b.id) === 'new title'))
        second.openGate()
        await at('whenIdle', second.queue.whenIdle())
        const bobs = serverNotes()
        await at("bob's rows", untilChanged([bobs], () => has(bobs, a.id) && titleOf(bobs, b.id) === 'new title' && !has(bobs, c.id)))
        await at("alice's rows", untilChanged([query], () => [a, b, c].every((row) => titleOf(query, row.id) === titleOf(bobs, row.id))))
        const notes = second.notes()
        for (const row of [a, b, c]) {
            expect(notes.get(row.id)?.$hasPendingWrites ?? false).toBe(false)
            expect(notes.has(row.id)).toBe(notes.base.has(row.id))
        }
        expect(writesOf(second)).toHaveLength(3)
    })

    it('after a restart the snapshot shows while the restored entries wait for their answers', async () => {
        const inner = memoryQueue()
        const d = noteRow('rs3d', 'bob')
        await at("bob's note", writer('bob').write([insertOp(NOTES, d)]))
        const { user, a, b, c } = await restartedWithThreeWrites('rs3', inner)
        const second = run(user, inner, { holdWrites: true })
        const query = second.allNotes()
        await at('the restored rows', untilChanged([query], () => has(query, a.id) && titleOf(query, b.id) === 'new title'))
        await second.deliverSnapshot()
        await at("bob's note in alice's query", untilChanged([query], () => has(query, d.id)))
        expect(has(query, a.id)).toBe(true)
        expect(titleOf(query, b.id)).toBe('new title')
        expect(has(query, c.id)).toBe(false)
        expect(second.notes()._state.pendingSyncedTransactions.some((sync) => sync.committed)).toBe(false)
        // The writes wait on the uplink until now: the server answered none.
        expect(second.gate.uplinkCount()).toBeGreaterThan(0)
        expect([...second.gate.delivered, ...second.gate.held()].some((held) => held.frame.t === 'writeResult')).toBe(false)
        await at('the writes on the uplink', second.gate.flushUplink())
        second.openGate()
        await at('whenIdle', second.queue.whenIdle())
        expect(titleOf(query, b.id)).toBe('new title')
    })

    it('a restored write that the server refuses leaves the screen and is in the refused list', async () => {
        const inner = memoryQueue()
        const user = 'alice'
        const x = noteRow('rfx', user)
        const owner = writer(user)
        await at('the note', owner.write([insertOp(NOTES, x)]))
        const first = await offlineRun(user, inner, [x])
        first.notes().update(x.id, (draft) => {
            draft.title = 'too late'
        })
        await die(first, 1)
        await at('the delete on the server', owner.write([{ op: 'delete', collection: NOTES, id: x.id }]))
        const second = run(user, inner)
        const query = second.allNotes()
        await at('the restored row', untilChanged([query], () => titleOf(query, x.id) === 'too late'))
        second.openGate()
        await at('whenIdle', second.queue.whenIdle())
        expect(has(query, x.id)).toBe(false)
        const refused = await at('refused', second.queue.refused())
        expect(refused.map((write) => write.code)).toEqual(['not_found'])
    })

    it('a collection that registers after the load gets its restored entries', async () => {
        const inner = memoryQueue()
        const user = 'alice'
        const x = noteRow('latex', user)
        const first = await offlineRun(user, inner)
        first.notes().insert(x)
        await die(first, 1)
        const second = run(user, inner, { register: [] })
        await at('the load', second.faults.untilDone('load', 1))
        const notes = createFerrobaseCollection({ connection: second.connection, package: 'notes', collection: schema.notes })
        const query = mounted(createLiveQueryCollection((q) => q.from({ note: notes })))
        await at('the restored insert', untilChanged([query], () => has(query, x.id)))
        expect(second.gate.delivered).toEqual([])
    })

    it('a transaction of writeMutations over two collections is one entry, one frame, and shows again in both', async () => {
        const inner = memoryQueue()
        // The only test that makes alice's author row (one row for each user).
        const user = 'alice'
        const authorId = testId('wmauthor')
        // The note has no author: the example's guard (server/index.ts) reads the author row before the transaction, so
        // it refuses a note that names an author row of the same transaction.
        const x = noteRow('wmnote', user)
        const first = await offlineRun(user, inner)
        const transaction = createTransaction({ mutationFn: writeMutations(first.connection) })
        transaction.mutate(() => {
            first.authors().insert({ id: authorId, name: 'Wanda', user: testId(user) })
            first.notes().insert(x)
        })
        await at('the transaction', transaction.when('settled'))
        expect(first.watch.added).toHaveLength(1)
        await die(first, 1)
        const second = run(user, inner)
        const notes = second.allNotes()
        const authors = mounted(createLiveQueryCollection((q) => q.from({ author: second.authors() })))
        await at('both restored rows', untilChanged([notes, authors], () => has(notes, x.id) && has(authors, authorId)))
        second.openGate()
        await at('whenIdle', second.queue.whenIdle())
        const writes = writesOf(second)
        expect(writes).toHaveLength(1)
        expect(writes[0]?.ops).toMatchObject([
            { op: 'insert', collection: 'notes/authors' },
            { op: 'insert', collection: NOTES },
        ])
        expect(await at('refused', second.queue.refused())).toEqual([])
        const bob = writer('bob')
        const bobNotes = createFerrobaseCollection({ connection: bob, package: 'notes', collection: schema.notes })
        const bobAuthors = createFerrobaseCollection({ connection: bob, package: 'notes', collection: schema.authors })
        const theNote = mounted(createLiveQueryCollection((q) => q.from({ note: bobNotes }).where(({ note }) => eq(note.id, x.id))))
        const theAuthor = mounted(createLiveQueryCollection((q) => q.from({ author: bobAuthors }).where(({ author }) => eq(author.id, authorId))))
        await at("bob's reads", untilChanged([theNote, theAuthor], () => has(theNote, x.id) && rowOf(theAuthor, authorId)?.name === 'Wanda'))
    })

    it('writeMutations rejects a mutation of a collection of another connection and sends nothing', async () => {
        const inner = memoryQueue()
        const first = run('alice', inner)
        const other = run('alice', memoryQueue())
        const transaction = createTransaction({ mutationFn: writeMutations(first.connection) })
        transaction.mutate(() => {
            other.notes().insert(noteRow('wrnote', 'alice'))
        })
        await expect(at('the reject', transaction.when('settled'))).rejects.toMatchObject({ code: 'unregistered_collection' })
        // The positive control: a write of the connection's own collection is stored.
        await at('a write of its own', first.notes().insert(noteRow('wrown', 'alice')).when('settled'))
        expect(first.watch.added).toHaveLength(1)
        expect(addedMutations(first)[0]?.[0]?.key).toBe(testId('wrown'))
    })

    it('a direct connection.write is stored and sent, and is not shown after a restart', async () => {
        const inner = memoryQueue()
        const user = 'alice'
        const direct = noteRow('dwdirect', user)
        const shown = noteRow('dwshown', user)
        const first = await offlineRun(user, inner)
        first.connection.write([insertOp(NOTES, direct)]).catch(() => {})
        await at('the direct add', first.faults.untilDone('add', 1))
        first.notes().insert(shown)
        await die(first, 2)
        const second = run(user, inner)
        const query = second.allNotes()
        // The positive control: the restore ran, and the write of the collection shows.
        await at('the restored insert', untilChanged([query], () => has(query, shown.id)))
        expect(has(query, direct.id)).toBe(false)
        second.openGate()
        await at('whenIdle', second.queue.whenIdle())
        await at('the direct row from the server', untilChanged([query], () => rowOf(query, direct.id)?._version === 1))
        expect(writesOf(second)).toHaveLength(2)
    })

    it('an entry of a collection that the app does not register is sent and not shown', async () => {
        const inner = memoryQueue()
        // Erin: alice's author row is made by another test (one author row for each user).
        const user = 'erin'
        const authorId = testId('nrauthor')
        const first = await offlineRun(user, inner)
        await at('the author insert', first.authors().insert({ id: authorId, name: 'Nora', user: testId(user) }).when('settled'))
        await die(first, 1)
        const second = run(user, inner, { register: ['notes'] })
        await at('the load', second.faults.untilDone('load', 1))
        second.openGate()
        await at('whenIdle', second.queue.whenIdle())
        expect(writesOf(second)).toHaveLength(1)
        const authors = createFerrobaseCollection({ connection: writer('bob'), package: 'notes', collection: schema.authors })
        const query = mounted(createLiveQueryCollection((q) => q.from({ author: authors }).where(({ author }) => eq(author.id, authorId))))
        await at("bob's author row", untilChanged([query], () => rowOf(query, authorId)?.name === 'Nora'))
    })

    it('the app can change a restored row, and both writes arrive in order', async () => {
        const inner = memoryQueue()
        const user = 'alice'
        const x = noteRow('chx', user)
        const first = await offlineRun(user, inner)
        first.notes().insert(x)
        await die(first, 1)
        const second = run(user, inner)
        const query = second.allNotes()
        await at('the restored insert', untilChanged([query], () => has(query, x.id)))
        await at('the update', second.notes().update(x.id, (draft) => {
            draft.title = 'edited'
        }).when('settled'))
        expect(titleOf(query, x.id)).toBe('edited')
        second.openGate()
        await at('whenIdle', second.queue.whenIdle())
        const keys = writesOf(second).map((frame) => frame.key)
        expect(keys).toEqual([first.watch.added[0]?.key, second.watch.added[0]?.key])
        const bobs = serverNotes()
        await at("bob's row", untilChanged([bobs], () => titleOf(bobs, x.id) === 'edited'))
    })

    it('an adopted entry shows in the connection that adopts it', async () => {
        const inner = memoryQueue()
        const user = 'alice'
        const x = noteRow('adx', user)
        const living = run(user, inner)
        const query = living.allNotes()
        await at('the load of the living connection', living.faults.untilDone('load', 1))
        const dying = await offlineRun(user, inner)
        dying.notes().insert(x)
        await die(dying, 1)
        await at('the adopted row', untilChanged([query], () => has(query, x.id)))
        expect(living.gate.delivered).toEqual([])
    })

    it('an adopted entry above the number of a live write shows above that write, as the server applies them', async () => {
        const inner = memoryQueue()
        const user = 'alice'
        const x = noteRow('abx', user)
        await at('the row of the server', writer(user).write([insertOp(NOTES, x)]))
        const living = run(user, inner)
        const query = living.allNotes()
        await living.deliverSnapshot()
        await at('the row in the living run', untilChanged([query], () => has(query, x.id)))
        const dying = await offlineRun(user, inner, [x])
        // The live write gets the smaller number; the entry of the run that dies is sent after it, so it wins on the server.
        living.notes().update(x.id, (draft) => {
            draft.title = 'from the living run'
        })
        await at('the add of the living run', living.faults.untilDone('add', 1))
        dying.notes().update(x.id, (draft) => {
            draft.title = 'from the dead run'
        })
        const link = queueLinkOf(living.connection)
        if (link === undefined) throw new Error('the living run has a queue')
        const adopted = new Promise<void>((resolve) => link.restored.subscribe(() => resolve()))
        await die(dying, 1)
        await at('the adoption', adopted)
        await at('the adopted change on top (the adoption came)', untilChanged([query], () => titleOf(query, x.id) === 'from the dead run'))
    })
})
