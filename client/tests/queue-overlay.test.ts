// The overlay of a queued write on fake sockets (sync 2c spec section 9, "How a change stays on the screen"; plan
// Task 15): the transaction of a collection write completes when the entry is stored, and the change stays on the
// screen as an overlay until the answer. The test gives each frame of the server by hand, so each step is an event.
// No test waits on time; the rows that say so use fake timers. A test that hangs fails at vitest's time-out with the
// name of its wait (`at`).

import { createLiveQueryCollection, createTransaction, eq, inArray, type Transaction } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it, onTestFailed, vi } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { writeMutations } from '../src/collection.ts'
import { type Connection, connect, createFerrobaseCollection, newWriteKey, type Row } from '../src/index.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import { MAX_QUEUE_BYTES, transientDelay, type WriteQueue } from '../src/queue.ts'
import type { QueueStorage, QueueStore } from '../src/queue-storage.ts'
import { type FakeSocket, fakeSockets, fakeToken, readyFor } from './fake-socket.ts'
import { faulty } from './faulty-storage.ts'
import { mounted, testId, untilChanged, untilServerShown } from './helpers.ts'
import { authOf, newEntry, observed, pending, seed, storedEntries, URL, USER } from './queue-kit.ts'

/** A row of `notes/notes` as the server sends it. A type alias, so that it is a `Row`. */
type NoteRow = { id: string; title: string; private: boolean; owner: string; author: string | null; _version: number }
type AuthorRow = { id: string; name: string; user: string; _version: number }

const noteRow = (name: string, owner: string, title = `Note ${name}`): NoteRow => ({ id: testId(name), title, private: false, owner: testId(owner), author: null, _version: 1 })

/** What the app inserts for `row`: the row with no `_version`. */
const insertOf = ({ _version, ...row }: NoteRow) => row

const NOTE_1 = noteRow('note1', 'alice')
const NOTE_2 = noteRow('note2', 'bob')

const connections: Connection[] = []

// The wait that a test is in: a test that hangs fails at vitest's time-out, and its message then names this wait.
let waitingAt = ''

beforeEach(() => {
    waitingAt = ''
    onTestFailed(({ task }) => {
        const error = task.result?.errors?.[0]
        if (error !== undefined && waitingAt !== '') error.message = `${error.message} (the test waited at: ${waitingAt})`
    })
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
    vi.useRealTimers()
})

/** Awaits `promise` as the wait `label`: a hang fails with that name. */
async function at<T>(label: string, promise: Promise<T>): Promise<T> {
    waitingAt = label
    const value = await promise
    waitingAt = ''
    return value
}

/** The queue of a connection that has one. */
function queueOf(connection: Connection): WriteQueue {
    const queue = connection.queue
    if (queue === undefined) throw new Error('the connection has no queue')
    return queue
}

/** The socket of index `index`; the test fails when the connection did not make it. */
function socketAt(sockets: readonly FakeSocket[], index: number): FakeSocket {
    const socket = sockets[index]
    if (socket === undefined) throw new Error(`the connection made no socket ${index}`)
    return socket
}

/**
 * A connection with a queue on fake sockets (the storage through `faulty`, then `observed`), and the collections
 * `notes/notes` and `notes/authors`. With `open` (the default) its first socket is open, with no `ready` yet.
 */
function openedWithNotes(inner: QueueStorage, options: { open?: boolean } = {}) {
    const fakes = fakeSockets()
    const { storage: failing, faults } = faulty(inner)
    const watch = observed(failing)
    const connection = connect({ url: URL, auth: authOf(USER), webSocketFactory: fakes.factory, queue: watch.storage, random: () => 0.5 })
    connections.push(connection)
    const notes = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
    const authors = createFerrobaseCollection({ connection, package: 'notes', collection: schema.authors })
    if (options.open !== false) socketAt(fakes.sockets, 0).fireOpen()
    return { connection, queue: queueOf(connection), sockets: fakes.sockets, faults, watch, notes, authors }
}

type Opened = ReturnType<typeof openedWithNotes>

/** `ready` (protocol and time of Task 5) at `seq`, then the snapshot of the first `sub` frame with `rows` at `seq`. */
async function snapshotOf(socket: FakeSocket, rows: Row[], seq = 1): Promise<void> {
    socket.receive(readyFor(socket, seq === 1 ? 0 : seq))
    const sub = await at('the sub frame', socket.sentFrame((frame) => frame.t === 'sub'))
    socket.receive({ t: 'snapshot', sub: sub.id, rows, seq, expanded: [] })
}

/** A `change` frame of the first `sub` with `row` (or the id of a delete), and the `commit` of `seq`. */
function changeOf(socket: FakeSocket, event: 'insert' | 'update' | 'delete', row: Row, seq: number): void {
    const sub = socket.frames().find((frame) => frame.t === 'sub')
    if (sub === undefined) throw new Error('no sub frame')
    socket.receive(event === 'delete' ? { t: 'change', sub: sub.id, seq, event, id: row.id } : { t: 'change', sub: sub.id, seq, event, row })
    socket.receive({ t: 'commit', seq })
}

/** The `ok` of the write frame `frame` at `seq`. */
function ok(socket: FakeSocket, frame: Record<string, unknown>, seq: number): void {
    socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq })
}

/** The failed `writeResult` of the write frame `frame` with `code`. */
function refuse(socket: FakeSocket, frame: Record<string, unknown>, code: string): void {
    socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code, message: `the server said ${code}` } })
}

/** The `index`-th write frame (from 0) that `socket` sent: at once, or when the client sends it. */
async function writeFrame(socket: FakeSocket, index: number): Promise<Record<string, unknown>> {
    let seen = -1
    return at(
        `write frame ${index}`,
        socket.sentFrame((frame) => {
            if (frame.t !== 'write') return false
            seen += 1
            return seen === index
        })
    )
}

/** The titles that the row `id` showed in `query`, from now, with no repeat of the one before. */
function titlesOf(
    query: { subscribeChanges(listener: (changes: { key: unknown; type: string; value: { title?: unknown } }[]) => void, options: { includeInitialState: boolean }): unknown },
    id: string
): string[] {
    const seen: string[] = []
    query.subscribeChanges(
        (changes) => {
            for (const change of changes) {
                const title = change.type === 'delete' ? '<deleted>' : String(change.value.title)
                if (change.key === id && seen.at(-1) !== title) seen.push(title)
            }
        },
        { includeInitialState: true }
    )
    return seen
}

/** A mounted live query of all notes of `opened`. */
const allNotes = (opened: Opened) => mounted(createLiveQueryCollection((q) => q.from({ note: opened.notes })))

/** The row `id` of a live query or a collection, as a plain object. */
function rowIn(list: { readonly toArray: readonly object[] }, id: string): Record<string, unknown> | undefined {
    const found = list.toArray.find((row) => 'id' in row && row.id === id)
    return found === undefined ? undefined : { ...found }
}

/** Resolves when `queue.whenIdle()` resolved. */
const idle = (queue: WriteQueue) => at('whenIdle', queue.whenIdle())

/** A connection that went offline after the snapshot of `rows`: its socket closed and no new socket is open. */
async function offlineWith(rows: Row[], inner: QueueStorage = memoryQueue()) {
    const opened = openedWithNotes(inner)
    const query = allNotes(opened)
    await snapshotOf(socketAt(opened.sockets, 0), rows)
    await at('the snapshot rows', untilChanged([query], () => rows.every((row) => rowIn(query, String(row.id)) !== undefined)))
    socketAt(opened.sockets, 0).fireClose()
    return { ...opened, query }
}

/** The reconnect of a connection that `offlineWith` closed (fake timers): socket 1 opens, `ready` at `seq`, and the snapshot of its `sub` with `rows`. */
async function backOnline(opened: Opened, rows: Row[], seq: number): Promise<FakeSocket> {
    vi.advanceTimersByTime(1000)
    const socket = socketAt(opened.sockets, 1)
    socket.fireOpen()
    socket.receive(readyFor(socket, seq))
    const sub = await at('the sub frame after the reconnect', socket.sentFrame((frame) => frame.t === 'sub'))
    socket.receive({ t: 'snapshot', sub: sub.id, rows, seq, expanded: [] })
    return socket
}

/**
 * Advances the fake time by `ms`, with a `pong` of the server every 20 s: a wait of 30 s or 60 s is longer than the
 * client's keepalive (a `ping` after 25 s of silence, a close 10 s later), and a live server answers the `ping`.
 */
function advance(socket: FakeSocket, ms: number): void {
    let left = ms
    while (left > 0) {
        const step = Math.min(left, 20_000)
        vi.advanceTimersByTime(step)
        left -= step
        if (left > 0) socket.receive({ t: 'pong' })
    }
}

/** A storage that holds each `add` of the inner storage until the test resolves it (`steps`, oldest first). */
function heldAdds(inner: QueueStorage) {
    const steps: { resolve(): void }[] = []
    const waiters: { count: number; resolve(): void }[] = []
    const storage: QueueStorage = {
        async open(scope, owner) {
            const store = await inner.open(scope, owner)
            const wrapped: QueueStore = {
                get mode() {
                    return store.mode
                },
                get notices() {
                    return store.notices
                },
                get documents() {
                    return store.documents
                },
                durable: () => store.durable(),
                load: () => store.load(),
                markSent: (ns, sentUnder) => store.markSent(ns, sentUnder),
                markHeld: (n, heldFor) => store.markHeld(n, heldFor),
                clearOlder: (n, adopted) => store.clearOlder(n, adopted),
                settle: (n, refused) => store.settle(n, refused),
                dismiss: (key) => store.dismiss(key),
                setLimits: (limits) => store.setLimits(limits),
                onAdopted: (listener) => store.onAdopted(listener),
                markClear: () => store.markClear(),
                clearPending: () => store.clearPending(),
                destroy: () => store.destroy(),
                close: () => store.close(),
                async add(entry) {
                    const n = await store.add(entry)
                    await new Promise<void>((resolve) => {
                        steps.push({ resolve })
                        for (const waiter of [...waiters]) {
                            if (steps.length >= waiter.count) {
                                waiters.splice(waiters.indexOf(waiter), 1)
                                waiter.resolve()
                            }
                        }
                    })
                    return n
                },
            }
            return wrapped
        },
        close: async () => {
            await inner.close?.()
        },
    }
    return {
        storage,
        steps,
        /** Resolves when `count` adds wait. */
        untilWaiting: (count: number) => (steps.length >= count ? Promise.resolve() : new Promise<void>((resolve) => waiters.push({ count, resolve }))),
    }
}

describe('the overlay of a queued write', () => {
    it('the hand-over in the handler: the row makes no event, the transaction completes at stored, and the collection is free', async () => {
        const opened = openedWithNotes(memoryQueue())
        const { connection, faults, notes } = opened
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        await snapshotOf(socket, [NOTE_1])
        await at('the snapshot row', untilChanged([query], () => rowIn(query, NOTE_1.id) !== undefined))
        const seen = titlesOf(query, NOTE_1.id)
        faults.held.add('add')
        const transaction = notes.update(NOTE_1.id, (draft) => {
            draft.title = 'local'
        })
        await at('the held add', faults.untilHeld('add'))
        expect(transaction.state).toBe('persisting')
        faults.release()
        await at('the settle of the transaction', transaction.when('settled'))
        expect(transaction.state).toBe('completed')
        // No answer came: the test gives every server frame by hand and gave no `writeResult`. The write frame is on the
        // wire (the client sent it), so the transaction completed at "stored", not at an answer.
        const sent = await writeFrame(socket, 0)
        expect(sent.key).toMatch(/^[0-9a-f]{32}$/)
        expect(notes.get(NOTE_1.id)).toMatchObject({ title: 'local', $hasPendingWrites: true })
        expect(seen).toEqual([NOTE_1.title, 'local'])
        // The collection is free: a row of another user shows while the write has no answer. The snapshot had the number
        // 1, so the next commit is 2.
        changeOf(socket, 'insert', NOTE_2, 2)
        await at('the row of the other user', untilChanged([query], () => rowIn(query, NOTE_2.id) !== undefined))
        expect(notes._state.pendingSyncedTransactions.some((sync) => sync.committed)).toBe(false)
        // The answer: the server's row comes with the commit, then the overlay goes.
        ok(socket, sent, 3)
        changeOf(socket, 'update', { ...NOTE_1, title: 'local', _version: 2 }, 3)
        await at('answered', queueOf(connection).answered(transaction))
        expect(notes.get(NOTE_1.id)).toMatchObject({ title: 'local', _version: 2, $hasPendingWrites: false })
        expect(seen).toEqual([NOTE_1.title, 'local'])
    })

    it('the transaction of a collection write settles when the entry is stored, with no socket', async () => {
        const opened = openedWithNotes(memoryQueue(), { open: false })
        const query = allNotes(opened)
        const a = noteRow('a', 'alice')
        const transaction = opened.notes.insert(insertOf(a))
        await at('the add', opened.faults.untilDone('add', 1))
        await at('the settle of the transaction', transaction.when('settled'))
        expect(transaction.state).toBe('completed')
        expect(rowIn(query, a.id)).toMatchObject({ title: a.title, $hasPendingWrites: true })
        expect(opened.queue.status().entries).toBe(1)
        expect(await pending(opened.queue.answered(transaction))).toBe(true)
        expect(socketAt(opened.sockets, 0).sent).toEqual([])
    })

    it('an insert and a delete show from the write to the answer', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const b = noteRow('b', 'alice')
        const opened = await offlineWith([b])
        const { notes, query, queue } = opened
        const a = noteRow('a', 'alice')
        const titlesOfA = titlesOf(query, a.id)
        const inserted = notes.insert(insertOf(a))
        const deleted = notes.delete(b.id)
        await at('the two transactions', Promise.all([inserted.when('settled'), deleted.when('settled')]))
        expect([inserted.state, deleted.state]).toEqual(['completed', 'completed'])
        expect(rowIn(query, a.id)).toBeDefined()
        expect(rowIn(query, b.id)).toBeUndefined()
        const socket = await backOnline(opened, [b], 1)
        const first = await writeFrame(socket, 0)
        const second = await writeFrame(socket, 1)
        ok(socket, first, 2)
        changeOf(socket, 'insert', { ...a, _version: 1 }, 2)
        ok(socket, second, 3)
        changeOf(socket, 'delete', b, 3)
        await at('the answer of the insert', queue.answered(inserted))
        await at('the answer of the delete', queue.answered(deleted))
        expect(rowIn(query, a.id)).toMatchObject({ _version: 1, $hasPendingWrites: false })
        expect(rowIn(query, b.id)).toBeUndefined()
        expect(notes.has(b.id)).toBe(false)
        expect(query.toArray.some((row) => row.$hasPendingWrites === true)).toBe(false)
        await idle(queue)
        expect(titlesOfA).toEqual([a.title])
    })

    it('two entries on one row keep their order when the storage steps settle out of order', async () => {
        // The core's chain calls the second `add` only after the first resolved, so the storage steps of one connection
        // cannot settle out of order. The test holds each step: the first transaction completes while the second
        // persists, so the overlay of the first sorts at the place of its transaction, below the second.
        const held = heldAdds(memoryQueue())
        const opened = openedWithNotes(held.storage)
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        await snapshotOf(socket, [NOTE_1])
        await at('the snapshot row', untilChanged([query], () => rowIn(query, NOTE_1.id) !== undefined))
        const seen = titlesOf(query, NOTE_1.id)
        const one = opened.notes.update(NOTE_1.id, (draft) => {
            draft.title = 'one'
        })
        const two = opened.notes.update(NOTE_1.id, (draft) => {
            draft.title = 'two'
        })
        await at('the first add', held.untilWaiting(1))
        held.steps[0]?.resolve()
        await at('the first transaction', one.when('settled'))
        await at('the second add', held.untilWaiting(2))
        expect([one.state, two.state]).toEqual(['completed', 'persisting'])
        expect(rowIn(query, NOTE_1.id)?.title).toBe('two')
        held.steps[1]?.resolve()
        await at('the second transaction', two.when('settled'))
        expect(rowIn(query, NOTE_1.id)?.title).toBe('two')
        const first = await writeFrame(socket, 0)
        ok(socket, first, 2)
        changeOf(socket, 'update', { ...NOTE_1, title: 'one', _version: 2 }, 2)
        await at('the answer of one', opened.queue.answered(one))
        expect(rowIn(query, NOTE_1.id)?.title).toBe('two')
        const second = await writeFrame(socket, 1)
        ok(socket, second, 3)
        changeOf(socket, 'update', { ...NOTE_1, title: 'two', _version: 3 }, 3)
        await at('the answer of two', opened.queue.answered(two))
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ title: 'two', _version: 3, $hasPendingWrites: false })
        expect(seen).toEqual([NOTE_1.title, 'one', 'two'])
    })

    it('a failed transaction of the app on the same row leaves the overlay of an entry that waits', async () => {
        const opened = await offlineWith([NOTE_1])
        const { notes, query, faults, queue } = opened
        const seen = titlesOf(query, NOTE_1.id)
        const queued = notes.update(NOTE_1.id, (draft) => {
            draft.title = 'queued'
        })
        await at('the stored transaction', queued.when('settled'))
        faults.failing.add('add')
        const lost = notes.update(NOTE_1.id, (draft) => {
            draft.title = 'lost'
        })
        await expect(at('the failed transaction', lost.when('settled'))).rejects.toMatchObject({ code: 'queue_storage' })
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ title: 'queued', $hasPendingWrites: true })
        expect(queue.status().entries).toBe(1)
        // The positive control: the failed write showed before its reject, and its rollback did not take the entry's change.
        expect(seen).toEqual([NOTE_1.title, 'queued', 'lost', 'queued'])
    })

    it.each([
        {
            code: 'frame_too_large',
            seeded: false,
            title: 'x'.repeat(1_100_000),
        },
        {
            code: 'queue_full',
            seeded: true,
            title: 'full',
        },
    ])('a write that the queue does not take leaves the screen: $code', async ({ code, seeded, title }) => {
        const inner = memoryQueue()
        // An entry of an owner that died, whose size fills the queue: the store's status is full. It has no mutations, so
        // nothing shows it.
        if (seeded) await seed(inner, 'dead', [newEntry('full', { bytes: MAX_QUEUE_BYTES, mutations: '[]' })])
        const opened = openedWithNotes(inner)
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        await at('the load', opened.faults.untilDone('load', 1))
        await snapshotOf(socket, [])
        const before = opened.queue.status().entries
        const a = noteRow('a', 'alice', title)
        const seen = titlesOf(query, a.id)
        const transaction = opened.notes.insert(insertOf(a))
        await expect(at('the reject', transaction.when('settled'))).rejects.toMatchObject({ code })
        expect(rowIn(query, a.id)).toBeUndefined()
        expect(opened.queue.status().entries).toBe(before)
        // The positive control: the row showed until the reject.
        expect(seen).toEqual([title, '<deleted>'])
        if (seeded) {
            const frame = await writeFrame(socket, 0)
            ok(socket, frame, 2)
            socket.receive({ t: 'commit', seq: 2 })
        }
        await idle(opened.queue)
    })

    it('a row of another user shows while the first entry is stalled', async () => {
        vi.useFakeTimers()
        const opened = openedWithNotes(memoryQueue())
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        await snapshotOf(socket, [NOTE_1])
        await at('the snapshot row', untilChanged([query], () => rowIn(query, NOTE_1.id) !== undefined))
        opened.notes.update(NOTE_1.id, (draft) => {
            draft.title = 'local'
        })
        const first = await writeFrame(socket, 0)
        const key = String(first.key)
        for (let attempt = 1; attempt <= 3; attempt += 1) {
            const last = await writeFrame(socket, attempt - 1)
            refuse(socket, last, 'storage')
            if (attempt < 3) {
                const next = writeFrame(socket, attempt)
                advance(socket, transientDelay(attempt))
                await next
            }
        }
        expect(opened.queue.status().stalled).toEqual({ key, code: 'storage', attempts: 3 })
        changeOf(socket, 'insert', NOTE_2, 2)
        await at('the row of the other user', untilChanged([query], () => rowIn(query, NOTE_2.id) !== undefined))
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ title: 'local', $hasPendingWrites: true })
        expect(opened.notes._state.pendingSyncedTransactions.some((sync) => sync.committed)).toBe(false)
        const bobs = mounted(createLiveQueryCollection((q) => q.from({ note: opened.notes }).where(({ note }) => eq(note.id, NOTE_2.id))))
        const loading = bobs.preload()
        // The new query loads its own subset: the server answers its `sub` with a snapshot.
        let subs = 0
        const sub = await at(
            'the sub of the new query',
            socket.sentFrame((frame) => frame.t === 'sub' && ++subs === 2)
        )
        socket.receive({ t: 'snapshot', sub: sub.id, rows: [NOTE_2], seq: 2, expanded: [] })
        await at('the preload of a new query', loading)
        expect(rowIn(bobs, NOTE_2.id)).toBeDefined()
    })

    it('a refusal of the server rolls the overlay back, rejects answered, and does not reject the transaction', async () => {
        const opened = openedWithNotes(memoryQueue())
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        await snapshotOf(socket, [NOTE_1])
        await at('the snapshot row', untilChanged([query], () => rowIn(query, NOTE_1.id) !== undefined))
        const refusals: string[] = []
        const refused = new Promise<void>((resolve) =>
            opened.queue.onRefused((write) => {
                refusals.push(write.code)
                resolve()
            })
        )
        const transaction = opened.notes.update(NOTE_1.id, (draft) => {
            draft.title = 'local'
        })
        await at('the settle of the transaction', transaction.when('settled'))
        refuse(socket, await writeFrame(socket, 0), 'rule_denied')
        await expect(at('answered', opened.queue.answered(transaction))).rejects.toMatchObject({ code: 'rule_denied' })
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ title: NOTE_1.title, $hasPendingWrites: false })
        expect(transaction.state).toBe('completed')
        await at('onRefused', refused)
        expect(refusals).toEqual(['rule_denied'])
    })

    // Plan dav-4, Task 3e: `write_conflict` is transient. The change stays on the screen with no error for the app, the
    // write goes again with its key after the first wait, and its `ok` settles the overlay. The twin is the test above:
    // a refusal rolls the overlay back.
    it('write_conflict keeps the overlay, gives the app no refusal, and the write goes again with its key', async () => {
        vi.useFakeTimers()
        const opened = openedWithNotes(memoryQueue())
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        await snapshotOf(socket, [NOTE_1])
        await at('the snapshot row', untilChanged([query], () => rowIn(query, NOTE_1.id) !== undefined))
        const refusals: string[] = []
        opened.queue.onRefused((write) => {
            refusals.push(write.code)
        })
        const transaction = opened.notes.update(NOTE_1.id, (draft) => {
            draft.title = 'local'
        })
        await at('the settle of the transaction', transaction.when('settled'))
        const first = await writeFrame(socket, 0)
        refuse(socket, first, 'write_conflict')
        const next = writeFrame(socket, 1)
        advance(socket, transientDelay(1))
        const again = await next
        expect(again.key).toBe(first.key)
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ title: 'local', $hasPendingWrites: true })
        expect({ refusals, refused: await opened.queue.refused(), state: transaction.state }).toEqual({ refusals: [], refused: [], state: 'completed' })
        ok(socket, again, 2)
        changeOf(socket, 'update', { ...NOTE_1, title: 'local', _version: 2 }, 2)
        await at('the answer', opened.queue.answered(transaction))
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ ...NOTE_1, title: 'local', _version: 2, $hasPendingWrites: false })
        expect(refusals).toEqual([])
    })

    it('the refusal of one entry leaves the overlay of a later entry on the same row', async () => {
        const opened = openedWithNotes(memoryQueue())
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        await snapshotOf(socket, [NOTE_1])
        await at('the snapshot row', untilChanged([query], () => rowIn(query, NOTE_1.id) !== undefined))
        // The notes have no `rank`: the second write changes `private`.
        const titled = opened.notes.update(NOTE_1.id, (draft) => {
            draft.title = 'one'
        })
        const hidden = opened.notes.update(NOTE_1.id, (draft) => {
            draft.private = true
        })
        await at('the two transactions', Promise.all([titled.when('settled'), hidden.when('settled')]))
        refuse(socket, await writeFrame(socket, 0), 'rule_denied')
        await expect(at('the refusal', opened.queue.answered(titled))).rejects.toMatchObject({ code: 'rule_denied' })
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ private: true, $hasPendingWrites: true })
        ok(socket, await writeFrame(socket, 1), 2)
        changeOf(socket, 'update', { ...NOTE_1, private: true, _version: 2 }, 2)
        await at('the answer of the second', opened.queue.answered(hidden))
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ ...NOTE_1, private: true, _version: 2, $hasPendingWrites: false })
    })

    it('discard rolls the overlay back', async () => {
        const opened = openedWithNotes(memoryQueue())
        const query = allNotes(opened)
        const a = noteRow('a', 'alice')
        const transaction = opened.notes.insert(insertOf(a))
        await at('the settle of the transaction', transaction.when('settled'))
        expect(rowIn(query, a.id)).toBeDefined()
        const key = opened.watch.added[0]?.key
        if (key === undefined) throw new Error('no add')
        expect(opened.queue.status().entries).toBe(1)
        await at('the discard', opened.queue.discard(key))
        await expect(at('answered', opened.queue.answered(transaction))).rejects.toMatchObject({ code: 'discarded' })
        expect(rowIn(query, a.id)).toBeUndefined()
        await idle(opened.queue)
    })

    it('close rolls every overlay back, and the entries stay in the store', async () => {
        const inner = memoryQueue()
        const opened = openedWithNotes(inner)
        const query = allNotes(opened)
        const a = noteRow('a', 'alice')
        const b = noteRow('b', 'alice')
        const inserts = [opened.notes.insert(insertOf(a)), opened.notes.insert(insertOf(b))]
        await at('the two transactions', Promise.all(inserts.map((each) => each.when('settled'))))
        expect([rowIn(query, a.id), rowIn(query, b.id)].every((row) => row !== undefined)).toBe(true)
        opened.connection.close()
        for (const each of inserts) await expect(at('answered', opened.queue.answered(each))).rejects.toMatchObject({ code: 'closed' })
        expect(rowIn(query, a.id)).toBeUndefined()
        expect(rowIn(query, b.id)).toBeUndefined()
        expect(await at('the stored entries', storedEntries(inner))).toHaveLength(2)
    })

    it('a collection with an entry that waits is not cleaned up, and it is cleaned up after the answer', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date', 'performance'] })
        const opened = openedWithNotes(memoryQueue())
        const socket = socketAt(opened.sockets, 0)
        const query = createLiveQueryCollection((q) => q.from({ note: opened.notes }))
        const screen = query.subscribeChanges(() => {})
        await snapshotOf(socket, [NOTE_1])
        await at('the snapshot row', untilChanged([query], () => rowIn(query, NOTE_1.id) !== undefined))
        socket.fireClose()
        const a = noteRow('a', 'alice')
        const transaction = opened.notes.insert(insertOf(a))
        await at('the settle of the transaction', transaction.when('settled'))
        screen.unsubscribe()
        // TanStack DB cleans up a collection 5 minutes after its last subscriber left.
        await vi.advanceTimersByTimeAsync(6 * 60_000)
        expect(opened.notes.status).toBe('ready')
        expect(opened.notes.get(a.id)).toMatchObject({ title: a.title })
        const again = opened.sockets.at(-1)
        if (again === undefined || again === socket) throw new Error('no new socket')
        again.fireOpen()
        again.receive(readyFor(again, 1))
        const frame = await writeFrame(again, 0)
        ok(again, frame, 2)
        again.receive({ t: 'commit', seq: 2 })
        await at('answered', opened.queue.answered(transaction))
        await vi.advanceTimersByTimeAsync(6 * 60_000)
        expect(opened.notes.status).toBe('cleaned-up')
    })

    it('one transaction of writeMutations over two collections is one overlay and one entry', async () => {
        const opened = openedWithNotes(memoryQueue())
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        const authorsQuery = mounted(createLiveQueryCollection((q) => q.from({ author: opened.authors })))
        await snapshotOf(socket, [])
        const author: AuthorRow = { id: testId('ann'), name: 'Ann', user: testId('alice'), _version: 1 }
        const note = { ...noteRow('a', 'alice'), author: author.id }
        const transaction = createTransaction({ mutationFn: writeMutations(opened.connection) })
        transaction.mutate(() => {
            opened.authors.insert({ id: author.id, name: author.name, user: author.user })
            opened.notes.insert(insertOf(note))
        })
        await at('the settle of the transaction', transaction.when('settled'))
        expect(opened.watch.added).toHaveLength(1)
        expect(opened.queue.status().entries).toBe(1)
        await at('both rows', untilChanged([query, authorsQuery], () => rowIn(query, note.id) !== undefined && rowIn(authorsQuery, author.id) !== undefined))
        changeOf(socket, 'insert', NOTE_2, 2)
        await at('the row of the other user', untilChanged([query], () => rowIn(query, NOTE_2.id) !== undefined))
        const frame = await writeFrame(socket, 0)
        expect(frame.ops).toMatchObject([{ op: 'insert', collection: 'notes/authors' }, { op: 'insert', collection: 'notes/notes' }])
        refuse(socket, frame, 'rule_denied')
        await expect(at('answered', opened.queue.answered(transaction))).rejects.toMatchObject({ code: 'rule_denied' })
        expect(rowIn(query, note.id)).toBeUndefined()
        expect(rowIn(authorsQuery, author.id)).toBeUndefined()
    })

    it.each(['another connection', 'not committed', 'its own mutation function'] as const)('answered rejects with not_queued for a transaction that this queue does not know: %s', async (kind) => {
        const opened = openedWithNotes(memoryQueue())
        const socket = socketAt(opened.sockets, 0)
        allNotes(opened)
        await snapshotOf(socket, [NOTE_1])
        const a = noteRow('a', 'alice')
        let unknown: object
        if (kind === 'another connection') {
            const other = connect({ url: URL, auth: () => fakeToken(USER), webSocketFactory: fakeSockets().factory })
            connections.push(other)
            const otherNotes = createFerrobaseCollection({ connection: other, package: 'notes', collection: schema.notes })
            unknown = otherNotes.insert(insertOf(a))
        } else {
            const mutationFn =
                kind === 'not committed'
                    ? writeMutations(opened.connection)
                    : () => opened.connection.write([{ op: 'insert', collection: 'notes/notes', row: insertOf(a) }])
            const made = createTransaction({ autoCommit: kind !== 'not committed', mutationFn })
            made.mutate(() => {
                opened.notes.insert(insertOf(a))
            })
            unknown = made
        }
        await expect(at('answered', opened.queue.answered(unknown))).rejects.toMatchObject({ code: 'not_queued' })
        // The positive control: a write with no op is known, and its answer resolves.
        const same = opened.notes.update(NOTE_1.id, (draft) => {
            draft.author = undefined
        })
        await at('the transaction with no op', same.when('settled'))
        await at('answered of the transaction with no op', opened.queue.answered(same))
    })

    it('answered resolves when the stream reached the commit, not at the writeResult', async () => {
        const opened = openedWithNotes(memoryQueue())
        const socket = socketAt(opened.sockets, 0)
        const query = allNotes(opened)
        await snapshotOf(socket, [])
        const a = noteRow('a', 'alice')
        const transaction = opened.notes.insert(insertOf(a))
        ok(socket, await writeFrame(socket, 0), 5)
        expect(await pending(opened.queue.answered(transaction))).toBe(true)
        expect(rowIn(query, a.id)).toMatchObject({ $hasPendingWrites: true })
        changeOf(socket, 'insert', a, 5)
        await at('answered', opened.queue.answered(transaction))
        expect(rowIn(query, a.id)).toMatchObject({ _version: 1, $hasPendingWrites: false })
    })

    // The interleaving of seed 7002 of the property test: the socket closes after the `ok` of a write and before its
    // `commit`, so the write is carried. The snapshot of the next socket brings the server's row first, and the overlay
    // goes after it ("ok with a stored number": the overlay goes when the resumed subscriptions are in). So the rows of the
    // server alone do not show that the overlay ended; `untilServerShown` waits for both.
    it('a carried write: the snapshot of the next socket shows the server row under the overlay, and the overlay goes after it', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const opened = openedWithNotes(memoryQueue())
        const a = noteRow('a', 'alice')
        // A query of the ids of the run, as the property test mounts it: a key subscription.
        const b = noteRow('b', 'bob')
        const query = mounted(createLiveQueryCollection((q) => q.from({ note: opened.notes }).where(({ note }) => inArray(note.id, [a.id, b.id]))))
        const first = socketAt(opened.sockets, 0)
        await snapshotOf(first, [])
        opened.notes.insert(insertOf(a))
        ok(first, await writeFrame(first, 0), 2)
        first.fireClose()
        vi.advanceTimersByTime(1000)
        const second = socketAt(opened.sockets, 1)
        second.fireOpen()
        second.receive(readyFor(second, 3))
        const sub = await at('the sub frame after the reconnect', second.sentFrame((frame) => frame.t === 'sub'))
        // The row `b` of another user in the same snapshot changes the query in the tick of the snapshot (the row `a` shows
        // the same values under the overlay and makes no event).
        const synced = () => [a, b].every((row) => opened.notes.base.get(row.id)?.title === row.title)
        const atSynced: unknown[] = []
        const shownSynced = untilChanged([query], () => {
            const ready = synced()
            if (ready) atSynced.push(opened.notes.get(a.id)?.$hasPendingWrites)
            return ready
        })
        // The state that a reaction to the wait sees when it resolves: the next step of a test after the wait.
        const atShown: unknown[] = []
        const shown = untilServerShown(query, opened.queue, synced).then(() => {
            atShown.push(opened.notes.get(a.id)?.$hasPendingWrites)
        })
        second.receive({ t: 'snapshot', sub: sub.id, rows: [a, b], seq: 3, expanded: [] })
        await at('the server rows', shownSynced)
        await at('the server rows shown with no overlay', shown)
        expect(atSynced, 'the server row is in the collection before the overlay goes').toEqual([true])
        expect(atShown, 'when the wait resolves, the overlay has ended').toEqual([false])
        expect(rowIn(query, a.id)).toMatchObject({ _version: 1, $hasPendingWrites: false })
    })

    it('a restored update shows from the first value, also when the load of the store ends after the first snapshot: no flash of the value of the server', async () => {
        const inner = memoryQueue()
        const server = noteRow('note1', 'alice', 'server')
        await seed(inner, 'dead', [
            {
                key: newWriteKey(),
                ops: JSON.stringify([{ op: 'update', collection: 'notes/notes', id: server.id, set: { title: 'queued' } }]),
                mutations: JSON.stringify([{ collection: 'notes/notes', type: 'update', key: server.id, modified: { ...server, title: 'queued' }, original: server, changes: { title: 'queued' } }]),
                createdAt: 1,
                sentUnder: null,
                bytes: 10,
            },
        ])
        // The load waits in a fault tool below the one of `openedWithNotes` (the connection loads at `connect`).
        const { storage: slow, faults: slowFaults } = faulty(inner)
        slowFaults.held.add('load')
        const opened = openedWithNotes(slow, { open: false })
        const query = allNotes(opened)
        const seen = titlesOf(query, server.id)
        await at('the held load', slowFaults.untilHeld('load'))
        const socket = socketAt(opened.sockets, 0)
        socket.fireOpen()
        socket.receive(readyFor(socket))
        // No `sub` goes before the load ended: the snapshot cannot come before the restored overlay.
        expect(await pending(socket.sentFrame((frame) => frame.t === 'sub'))).toBe(true)
        slowFaults.held.delete('load')
        slowFaults.release()
        const sub = await at('the sub after the load', socket.sentFrame((frame) => frame.t === 'sub'))
        socket.receive({ t: 'snapshot', sub: sub.id, rows: [server], seq: 1, expanded: [] })
        await at('the row', untilChanged([query], () => rowIn(query, server.id)?.title === 'queued' && opened.notes.base.has(server.id)))
        expect(seen).toEqual(['queued'])
    })

    it('a hot reload that registers the collection again moves the live overlays of the queue to the new collection', async () => {
        const opened = openedWithNotes(memoryQueue(), { open: false })
        const old = allNotes(opened)
        const a = noteRow('a', 'alice')
        await at('the store of the write', opened.notes.insert(insertOf(a)).when('settled'))
        expect(rowIn(old, a.id)).toBeDefined()
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined)
        const again = createFerrobaseCollection({ connection: opened.connection, package: 'notes', collection: schema.notes })
        warn.mockRestore()
        const query = mounted(createLiveQueryCollection((q) => q.from({ note: again })))
        await at('the live row on the new collection', untilChanged([query], () => rowIn(query, a.id) !== undefined))
        expect(rowIn(query, a.id)).toMatchObject({ $hasPendingWrites: true })
        await at('the live row leaves the old collection', untilChanged([old], () => rowIn(old, a.id) === undefined))
        const socket = socketAt(opened.sockets, 0)
        socket.fireOpen()
        await snapshotOf(socket, [])
        // The answer ends the overlay on the new collection, and no overlay is left.
        ok(socket, await writeFrame(socket, 0), 2)
        socket.receive({ t: 'commit', seq: 2 })
        await idle(opened.queue)
        await at('the overlay ends', untilChanged([query], () => rowIn(query, a.id) === undefined))
    })

    it('a hot reload that registers the collection again moves the restored overlays to the new collection', async () => {
        const inner = memoryQueue()
        const a = noteRow('a', 'alice')
        await seed(inner, 'dead', [newEntry('a')])
        const opened = openedWithNotes(inner)
        const old = allNotes(opened)
        await at('the restored row on the first collection', untilChanged([old], () => rowIn(old, a.id) !== undefined))
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined)
        const again = createFerrobaseCollection({ connection: opened.connection, package: 'notes', collection: schema.notes })
        expect(warn).toHaveBeenCalledTimes(1)
        warn.mockRestore()
        const query = mounted(createLiveQueryCollection((q) => q.from({ note: again })))
        await at('the restored row on the new collection', untilChanged([query], () => rowIn(query, a.id) !== undefined))
        expect(rowIn(query, a.id)).toMatchObject({ $hasPendingWrites: true })
        await at('the restored row leaves the old collection', untilChanged([old], () => rowIn(old, a.id) === undefined))
        // The answer ends the overlay on the new collection, and no overlay is left.
        const socket = socketAt(opened.sockets, 0)
        await snapshotOf(socket, [])
        ok(socket, await writeFrame(socket, 0), 2)
        socket.receive({ t: 'commit', seq: 2 })
        await idle(opened.queue)
    })

    it('with no queue the handler is the handler of 2a', async () => {
        const fakes = fakeSockets()
        const connection = connect({ url: URL, auth: () => fakeToken(USER), webSocketFactory: fakes.factory, random: () => 0.5 })
        connections.push(connection)
        expect(connection.queue).toBeUndefined()
        const notes = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
        const socket = socketAt(fakes.sockets, 0)
        socket.fireOpen()
        const query = mounted(createLiveQueryCollection((q) => q.from({ note: notes })))
        await snapshotOf(socket, [NOTE_1])
        await at('the snapshot row', untilChanged([query], () => rowIn(query, NOTE_1.id) !== undefined))
        const transaction = notes.update(NOTE_1.id, (draft) => {
            draft.title = 'local'
        })
        const frame = await writeFrame(socket, 0)
        expect(transaction.state).toBe('persisting')
        ok(socket, frame, 2)
        expect(await pending(transaction.when('settled'))).toBe(true)
        changeOf(socket, 'update', { ...NOTE_1, title: 'local', _version: 2 }, 2)
        await at('the settle of the transaction', transaction.when('settled'))
        expect(transaction.state).toBe('completed')
        const refused = notes.update(NOTE_1.id, (draft) => {
            draft.title = 'refused'
        })
        refuse(socket, await writeFrame(socket, 1), 'rule_denied')
        await expect(at('the reject', refused.when('settled'))).rejects.toMatchObject({ code: 'rule_denied' })
        expect(rowIn(query, NOTE_1.id)).toMatchObject({ title: 'local', $hasPendingWrites: false })
    })
})
