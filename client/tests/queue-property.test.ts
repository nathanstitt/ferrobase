// The property test of the offline write queue (sync 2c, plan Task 16): the real client against the real server. Each
// seed is one random history of two users, alice and bob, each with one client: a `memoryQueue()` that lives over the
// client's restarts, a `faulty` wrapper (new at each restart), a `FrameGate`, a connection, and the collection
// `notes/notes` with a mounted query of the notes of the run. The steps: writes through the collection (each awaited
// until it is stored), socket cuts, a gate that holds every server frame and releases them, a lost answer, a client that
// dies at a storage step and starts again over the same store, a server restart, and a server restart with a new
// database id. The model of each client applies its stored entries in creation order and decides each.
//
// At the end every gate releases and both queues hold no entry. Then: (1) the server's rows equal the union of the
// models' rows; (2) the refused writes of each client are the entries that its model refuses, each key one time, and the
// keys with an `ok` are the accepted entries, each one time, with one `seq`; (3) each client's collection equals a new
// client's read, with no optimistic state, after its synced rows equal that read and its queue is idle (`whenIdle`: no
// overlay is left; the server's row comes before the overlay goes, spec section 9, so the synced rows alone do not show
// the end of an overlay); (4) each store holds no entry. Invariant 5 holds at every frame and after every step: when no storage step is in flight, no collection holds a committed sync transaction back (the hold of fact S1.0
// never lasts longer than a storage step). This covers the rulings of the group review of Tasks 11 to 14 and its
// follow-up: the order over socket closes and restarts (the overtaken rule, `heldFor`), and marks only at send (an
// entry that waits is never refused as `unknown_outcome`).
//
// A failing seed (also one that hangs) writes its history (each step with what it did) and every frame to
// client/.vitest/queue-property-<seed>.txt. Each wait is an event: a storage step, a change of the queue's status, a
// frame, `whenIdle()`, a change of a query, a server's start; a hang fails at vitest's time-out with the name of its wait
// (`at`). The transient step (see there) has a second stream of random numbers for its `atMark` choice.
//
// Replay: `pnpm exec vitest run tests/queue-property.test.ts -t 'seed <seed>$'` runs that seed alone (a run with a
// planted defect logs to a file of its own, with the `-t` line of its meta-test: `logOf`). Each
// step draws the same count of random numbers in every state, so a seed gives the same choices in every run: which
// client, which step, the id, the title, insert or update or delete, the stop of a client restart (k, mode), and the
// outcome of a transient step (cut or die, aged or not). What depends on timing, and so can differ between two runs of
// one seed: whether the client's collection holds a row when a write is chosen (insert or update; "no write" for a row
// of the other user), which frames came before a step (answers, changes, a `ready` after a reconnect), whether the stop
// of a client restart fires before the write's add ends (else `kill` at once), the reconnect delays, and the start of the
// server after a restart. The log records what each step did, so two runs can be compared.

import { createCollection, createLiveQueryCollection, inArray } from '@tanstack/db'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, onTestFailed } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, newWriteKey } from '../src/connection.ts'
import { createFerrobaseCollection, ferrobaseCollection, type WriteOp } from '../src/index.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import type { WriteQueue } from '../src/queue.ts'
import type { NewEntry, QueueStorage, QueueStore, StoredEntry } from '../src/queue-storage.ts'
import { type Faults, faulty } from './faulty-storage.ts'
import { FrameGate } from './frame-gate.ts'
import { connectAs, mounted, testId, untilServerShown } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

const SEEDS = Array.from({ length: 40 }, (_, index) => 7000 + index)
const STEPS = 30
const POOL = 6
// The back-off of a client of the run. The product's waits (250 ms, then 500 ms, 1 s, 2 s, ...) are real time against a
// real server: each cut cost 250 ms, and a server restart (0.6 to 1 s under load) cost failed attempts and a wait of up
// to 2 s after the server was up again. Over the file that was more than 70 s of a run of 170 s under load. The order of
// the frames and the cases of a run do not depend on the length of a wait.
const RUN_RECONNECT_DELAYS_MS = [20, 40, 80]
const FAILURE_DIR = join(import.meta.dirname, '../.vitest')

/** A small linear congruential generator: one seed gives one list of numbers in [0, 1). */
function random(seed: number): () => number {
    let state = seed >>> 0 || 1
    return () => {
        state = (Math.imul(state, 1_664_525) + 1_013_904_223) >>> 0
        return state / 4_294_967_296
    }
}

// The wait that a test is in: a test that hangs fails at vitest's time-out, and its message then names this wait.
let waitingAt = ''

async function at<T>(label: string, promise: Promise<T>): Promise<T> {
    waitingAt = label
    const value = await promise
    waitingAt = ''
    return value
}

/** A store whose methods go to `store`, with some of them replaced. */
function wrapStore(store: QueueStore, overrides: Partial<Pick<QueueStore, 'load' | 'add' | 'markSent' | 'markHeld' | 'clearOlder' | 'settle' | 'dismiss' | 'setLimits' | 'destroy'>>): QueueStore {
    return {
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
        load: overrides.load ?? (() => store.load()),
        add: overrides.add ?? ((entry) => store.add(entry)),
        markSent: overrides.markSent ?? ((ns, sentUnder) => store.markSent(ns, sentUnder)),
        markHeld: overrides.markHeld ?? ((n, heldFor) => store.markHeld(n, heldFor)),
        clearOlder: overrides.clearOlder ?? ((n, adopted) => store.clearOlder(n, adopted)),
        settle: overrides.settle ?? ((n, refused) => store.settle(n, refused)),
        dismiss: overrides.dismiss ?? ((key) => store.dismiss(key)),
        setLimits: overrides.setLimits ?? ((limits) => store.setLimits(limits)),
        onAdopted: (listener) => store.onAdopted(listener),
        markClear: () => store.markClear(),
        clearPending: () => store.clearPending(),
        destroy: overrides.destroy ?? (() => store.destroy()),
        close: () => store.close(),
    }
}

/** Below `faulty`: counts the adds that reached the store (a process that dies `before` an add does not add). */
function spyBelow(inner: QueueStorage) {
    const spy = { stored: 0 }
    const storage: QueueStorage = {
        async open(scope, owner) {
            const store = await inner.open(scope, owner)
            return wrapStore(store, {
                add: async (entry: NewEntry) => {
                    const n = await store.add(entry)
                    spy.stored += 1
                    return n
                },
            })
        },
        close: async () => {
            await inner.close?.()
        },
    }
    return { storage, spy }
}

/** The planted defect "a new key after a restart": each loaded entry gets a new key. */
function newKeysAtLoad(inner: QueueStorage): QueueStorage {
    return {
        async open(scope, owner) {
            const store = await inner.open(scope, owner)
            return wrapStore(store, {
                load: async () => {
                    const loaded = await store.load()
                    return { ...loaded, entries: loaded.entries.map((entry: StoredEntry) => ({ ...entry, key: newWriteKey() })) }
                },
            })
        },
        close: async () => {
            await inner.close?.()
        },
    }
}

/**
 * Above `faulty`: every call of a store operation (as `faulty` counts them for `stopAt`), the ops text of each `add`
 * that the core called, in order, the storage steps in flight, and an event for the settle of each add.
 */
function watchAbove(failing: QueueStorage) {
    const state = { calls: 0, inFlight: 0 }
    const attempts: string[] = []
    const settled: boolean[] = []
    // The name of each call, in order.
    const names: string[] = []
    const callWaiters: { count: number; resolve: () => void }[] = []
    const addWaiters: { index: number; resolve: () => void }[] = []
    function called(name: string): void {
        state.calls += 1
        names.push(name)
        for (const waiter of [...callWaiters]) {
            if (state.calls >= waiter.count) {
                callWaiters.splice(callWaiters.indexOf(waiter), 1)
                waiter.resolve()
            }
        }
    }
    // A storage step is in flight until its promise settles: the queue runs one at a time, so a later add (and the
    // transaction of its write) waits behind a step that waits.
    function counted<A extends unknown[], R>(name: string, call: (...args: A) => Promise<R>): (...args: A) => Promise<R> {
        return (...args) => {
            called(name)
            state.inFlight += 1
            const running = call(...args)
            const done = () => {
                state.inFlight -= 1
            }
            running.then(done, done)
            return running
        }
    }
    const storage: QueueStorage = {
        async open(scope, owner) {
            called('open')
            const store = await failing.open(scope, owner)
            return wrapStore(store, {
                load: counted('load', () => store.load()),
                add: (entry: NewEntry) => {
                    called('add')
                    const index = attempts.length
                    attempts.push(entry.ops)
                    settled.push(false)
                    state.inFlight += 1
                    const done = () => {
                        state.inFlight -= 1
                        settled[index] = true
                        for (const waiter of [...addWaiters]) {
                            if (waiter.index === index) {
                                addWaiters.splice(addWaiters.indexOf(waiter), 1)
                                waiter.resolve()
                            }
                        }
                    }
                    const adding = store.add(entry)
                    adding.then(done, done)
                    return adding
                },
                markSent: counted('markSent', (ns: number[], sentUnder: number | null) => store.markSent(ns, sentUnder)),
                markHeld: counted('markHeld', (n: number, heldFor: string | null) => store.markHeld(n, heldFor)),
                clearOlder: counted('clearOlder', (n: number, adopted: (entries: StoredEntry[]) => void) => store.clearOlder(n, adopted)),
                settle: counted('settle', (n: number, refused: Parameters<QueueStore['settle']>[1]) => store.settle(n, refused)),
                dismiss: counted('dismiss', (key: string) => store.dismiss(key)),
                setLimits: counted('setLimits', (limits: Parameters<QueueStore['setLimits']>[0]) => store.setLimits(limits)),
                destroy: counted('destroy', () => store.destroy()),
            })
        },
        close: async () => {
            await failing.close?.()
        },
    }
    return {
        storage,
        state,
        attempts,
        names,
        untilCalls(count: number): Promise<void> {
            if (state.calls >= count) return Promise.resolve()
            return new Promise((resolve) => callWaiters.push({ count, resolve }))
        },
        untilAddSettled(index: number): Promise<void> {
            if (settled[index] === true) return Promise.resolve()
            return new Promise((resolve) => addWaiters.push({ index, resolve }))
        },
    }
}

/** What the run reads of a collection of the notes (the collection of the queue, or one of the first design). */
interface NotesLike {
    insert(row: { id: string; title: string; private: boolean; owner: string }): Settling
    update(id: string, change: (draft: { title: string }) => void): Settling
    delete(id: string): Settling
    get(id: string): { title?: unknown; $hasPendingWrites?: boolean } | undefined
    has(id: string): boolean
    readonly base: { has(id: string): boolean; get(id: string): { title?: unknown } | undefined }
    readonly _state: { pendingSyncedTransactions: readonly { committed: boolean }[] }
    subscribeChanges(callback: () => void, options: { includeInitialState: boolean }): { unsubscribe(): void }
}

interface Changing {
    subscribeChanges(callback: () => void, options: { includeInitialState: boolean }): { unsubscribe(): void }
}

interface Settling {
    when(state: 'settled'): Promise<unknown>
}

interface Incarnation {
    gate: FrameGate
    // The options object of the gate: the transient step turns `holdWrites` on (the gate reads it at each frame).
    gateOptions: { pass: () => boolean; holdWrites: boolean }
    connection: Connection
    queue: WriteQueue
    notes: NotesLike
    // The mounted query of the run over `notes`: the waits on the rows listen to it.
    view: Changing
    faults: Faults
    watch: ReturnType<typeof watchAbove>
    spy: { stored: number }
    // The writes made in this incarnation (each makes one add).
    made: number
    dead: boolean
}

/** A client before its first incarnation. */
interface ClientBase {
    user: 'alice' | 'bob'
    inner: QueueStorage
    storage: QueueStorage
    pool: string[]
    incarnations: Incarnation[]
    passing: boolean
    lose: boolean
    lostSeq: number | null
    // The next `ready` of the client comes with a `time` past the key retention of every earlier mark (`transient`).
    ageNextReady: boolean
    // What the gate adds to the `time` of each `ready` of the client (ms).
    ageOffset: number
    // The ops texts of the entries that the client must refuse although the server would take them: an entry that the
    // transient step makes overtaken (the server never got it), or one whose key an aged `ready` makes too old.
    forced: string[]
}

interface Client extends ClientBase {
    current: Incarnation
}

/** One op of an entry: the model reads its kind, its id and its title. */
function opOf(text: string): { kind: 'insert' | 'update' | 'delete'; id: string; title: string | null } {
    const parsed: unknown = JSON.parse(text)
    const op = Array.isArray(parsed) ? parsed[0] : undefined
    if (typeof op !== 'object' || op === null || !('op' in op)) throw new Error(`an entry with no op: ${text}`)
    if (op.op === 'insert' && 'row' in op && typeof op.row === 'object' && op.row !== null && 'id' in op.row && 'title' in op.row) {
        return { kind: 'insert', id: String(op.row.id), title: String(op.row.title) }
    }
    if (op.op === 'update' && 'id' in op && 'set' in op && typeof op.set === 'object' && op.set !== null && 'title' in op.set) {
        return { kind: 'update', id: String(op.id), title: String(op.set.title) }
    }
    if (op.op === 'delete' && 'id' in op) return { kind: 'delete', id: String(op.id), title: null }
    throw new Error(`an entry that the model does not know: ${text}`)
}

/** The model of a client: its stored entries in creation order, each decided as the server decides it. */
function modelOf(client: Client) {
    const entries = client.incarnations.flatMap((incarnation) => incarnation.watch.attempts.slice(0, incarnation.spy.stored))
    const rows = new Map<string, string>()
    const accepted: string[] = []
    const refused: string[] = []
    const forced = [...client.forced]
    for (const text of entries) {
        const at = forced.indexOf(text)
        if (at >= 0) {
            forced.splice(at, 1)
            refused.push(text)
            continue
        }
        const op = opOf(text)
        const own = client.pool.includes(op.id)
        let ok = false
        if (op.kind === 'insert') ok = own && !rows.has(op.id)
        else ok = own && rows.has(op.id)
        if (!ok) {
            refused.push(text)
            continue
        }
        accepted.push(text)
        if (op.kind === 'delete') rows.delete(op.id)
        else rows.set(op.id, op.title ?? '')
    }
    return { rows, accepted, refused }
}

/** The ops of a mutation of the first design's handler (the transaction persists until the server's answer). */
function waitOps(mutations: readonly { type: string; key: unknown; modified: object; changes: object }[]): WriteOp[] {
    const plain = (value: object) => Object.fromEntries(Object.entries(value).filter(([key, field]) => key !== '_version' && !key.startsWith('$') && field !== undefined))
    return mutations.map((mutation): WriteOp => {
        const id = String(mutation.key)
        if (mutation.type === 'insert') return { op: 'insert', collection: 'notes/notes', row: plain(mutation.modified) }
        if (mutation.type === 'update') return { op: 'update', collection: 'notes/notes', id, set: plain(mutation.changes) }
        return { op: 'delete', collection: 'notes/notes', id }
    })
}

const sorted = (list: readonly string[]) => [...list].sort()

/**
 * Resolves when the queue of `incarnation` started (its load is counted: `refused()` waits for it) and holds no entry:
 * every write has its answer and its storage step. Unlike `whenIdle`, it does not wait for the overlays to end, so that
 * an overlay that never ends fails check 3 (an assertion), not a time-out. The run calls `whenIdle` after the checks.
 */
async function untilNoEntries(incarnation: Incarnation): Promise<void> {
    await incarnation.queue.refused()
    await new Promise<void>((resolve) => {
        let stop: () => void = () => undefined
        const check = () => {
            if (incarnation.queue.status().entries !== 0) return
            stop()
            resolve()
        }
        stop = incarnation.queue.subscribe(check)
        check()
    })
}

/** The name of the first storage call of `incarnation` from call `from` on whose name is in `names`. Waits for calls only. */
async function nextCallOf(incarnation: Incarnation, from: number, names: readonly string[]): Promise<string> {
    for (let index = from; ; index += 1) {
        await incarnation.watch.untilCalls(index + 1)
        const name = incarnation.watch.names[index] ?? ''
        if (names.includes(name)) return name
    }
}

interface Counts {
    refusals: number
    lostAnswers: number
    clientRestarts: number
    newIdRestarts: number
    checksWithEntries: number
    // Transient steps whose held-back write ended as overtaken (`heldFor`): over a socket close, and over a restart.
    overtakenByClose: number
    overtakenByRestart: number
    agedReadies: number
    // Transient steps whose client died while the mark waited, after a socket close (`atMark`).
    diedAtMark: number
}

const noCounts = (): Counts => ({ refusals: 0, lostAnswers: 0, clientRestarts: 0, newIdRestarts: 0, checksWithEntries: 0, overtakenByClose: 0, overtakenByRestart: 0, agedReadies: 0, diedAtMark: 0 })

const totals: Counts = noCounts()

// The log writer of the run of the current test (set by `run`): `onTestFailed` calls it for a seed that hangs.
let writeLog: ((message: string) => string) | null = null

interface RunOptions {
    /** The planted defect of the first meta-test. */
    newKeys?: boolean
    /** The first design of the handler (the second meta-test). */
    design?: 'queue' | 'wait'
    /** The fixed case of a held mark (`heldMarkCase`) in place of the random steps. */
    heldMark?: boolean
}

// The names of the two meta-tests: the replay line of a run with a planted defect names its test.
const PLANTED_NEW_KEYS = 'a planted defect fails the property'
const PLANTED_FIRST_DESIGN = 'a transaction that persists until the answer fails invariant 5'
const HELD_MARK = 'a held mark with a write behind it holds no commit back past its storage step'

/** The log file name (in client/.vitest/) and the replay line of a run of `seed` with `options`. */
function logOf(seed: number, options: RunOptions): { file: string; replay: string } {
    const command = (name: string) => `pnpm exec vitest run tests/queue-property.test.ts -t '${name}$'`
    if (options.newKeys === true) {
        return { file: `queue-property-${seed}-new-keys.txt`, replay: `seed ${seed} (planted defect: new keys); replay: ${command(PLANTED_NEW_KEYS)}` }
    }
    if (options.design === 'wait') {
        return { file: `queue-property-${seed}-first-design.txt`, replay: `seed ${seed} (first design); replay: ${command(PLANTED_FIRST_DESIGN)}` }
    }
    if (options.heldMark === true) {
        return { file: `queue-property-${seed}-held-mark.txt`, replay: `seed ${seed} (held mark); replay: ${command(HELD_MARK)}` }
    }
    return { file: `queue-property-${seed}.txt`, replay: `seed ${seed}; replay: ${command(`seed ${seed}`)}` }
}

/** The letters at the start of the ids of a run: one for each option, so that two runs of one seed share no row. */
function runLetters(options: RunOptions): string {
    return Object.values(OPTION_LETTERS)
        .map((letter) => letter(options))
        .join('')
}

// One letter for each option, at its own place, with a letter of its own for each value: two runs with other options have
// other ids. `satisfies` makes a new option of `RunOptions` fail to compile until it has its letter.
const OPTION_LETTERS = {
    newKeys: (options: RunOptions) => (options.newKeys === true ? 'k' : 'n'),
    design: (options: RunOptions) => ((options.design ?? 'queue') === 'wait' ? 'w' : 'q'),
    heldMark: (options: RunOptions) => (options.heldMark === true ? 'h' : 's'),
} satisfies Record<keyof Required<RunOptions>, (options: RunOptions) => string>

/** The ids of the runs of every combination of the options are apart: no two combinations give the same letters. */
function allRunLetters(): string[] {
    const combinations: RunOptions[] = []
    for (const newKeys of [false, true]) for (const design of ['queue', 'wait'] as const) for (const heldMark of [false, true]) combinations.push({ newKeys, design, heldMark })
    return combinations.map(runLetters)
}

describe('the property of the offline queue against the real server', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeAll(async () => {
        server = await startServer()
    })

    beforeEach(() => {
        waitingAt = ''
        writeLog = null
        onTestFailed(({ task }) => {
            const error = task.result?.errors?.[0]
            if (error !== undefined && waitingAt !== '') error.message = `${error.message} (the test waited at: ${waitingAt})`
            // A seed that hangs ends at vitest's time-out, not in `run`: its log is written here.
            if (error !== undefined && writeLog !== null) error.message = `${error.message}\nlog: ${writeLog(error.message)}`
        })
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) connection.close()
    })

    afterAll(async () => {
        await server.stop()
    })

    // The runs of each id prefix so far. The server of the file keeps the rows of each run, and the models start with no
    // row, so no two runs share an id: each combination of the options has letters of its own (a run with a planted defect
    // would read the rows of the seed's own run), and a second run of a prefix gets its count. The first run of a prefix
    // has the same ids in each run of the file, so a replay (`-t`) has the ids of the log.
    const prefixes = new Map<string, number>()

    function idPrefix(seed: number, options: RunOptions): string {
        const letter = runLetters(options)
        const count = (prefixes.get(`${letter}${seed}`) ?? 0) + 1
        prefixes.set(`${letter}${seed}`, count)
        return count === 1 ? `${letter}${seed}` : `${letter}${count}-${seed}`
    }

    async function run(seed: number, options: RunOptions = {}): Promise<Counts> {
        const pick = random(seed)
        // A second stream, for a choice that a later change added (the choices of `pick` stay those of the seed).
        const side = random(seed ^ 0x5bd1e995)
        const design = options.design ?? 'queue'
        const counts = noCounts()
        const steps: string[] = []
        const prefix = idPrefix(seed, options)
        const ids = (user: string) => Array.from({ length: POOL }, (_, index) => testId(`${prefix}${user[0]}${index}`))
        const allIds = [...ids('alice'), ...ids('bob')]
        let titles = 0
        let violation: string | null = null

        // Invariant 5: when no storage step of the client is in flight (each call of the store until its promise settles), its
        // collection holds no committed sync transaction back.
        function checkHold(user: string, incarnation: Incarnation, where: string): void {
            if (incarnation.dead || incarnation.watch.state.inFlight > 0) return
            if (incarnation.queue.status().entries > 0) counts.checksWithEntries += 1
            if (violation === null && incarnation.notes._state.pendingSyncedTransactions.some((sync) => sync.committed)) {
                violation = `invariant 5: the collection of ${user} holds a committed sync transaction back with no storage step in flight (${where})`
            }
        }

        function incarnate(client: ClientBase): Incarnation {
            const { storage: below, spy } = spyBelow(client.storage)
            const { storage: failing, faults } = faulty(below)
            const watch = watchAbove(failing)
            const gateOptions = { pass: () => client.passing, holdWrites: false }
            const gate = new FrameGate(gateOptions)
            const connection = connectAs(server, testId(client.user), { webSocketFactory: gate.factory, pingAfterMs: 1e9, reconnectDelaysMs: RUN_RECONNECT_DELAYS_MS, queue: watch.storage })
            connections.push(connection)
            let notes: NotesLike
            let view: Changing
            if (design === 'queue') {
                const made = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
                view = mounted(createLiveQueryCollection((q) => q.from({ note: made }).where(({ note }) => inArray(note.id, allIds))))
                notes = made
            } else {
                const wait = ({ transaction }: { transaction: { mutations: readonly { type: string; key: unknown; modified: object; changes: object }[] } }) =>
                    connection.write(waitOps(transaction.mutations))
                const made = createCollection({ ...ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }), onInsert: wait, onUpdate: wait, onDelete: wait })
                view = mounted(createLiveQueryCollection((q) => q.from({ note: made }).where(({ note }) => inArray(note.id, allIds))))
                notes = made
            }
            const queue = connection.queue
            if (queue === undefined) throw new Error('a client of the run has a queue')
            const incarnation: Incarnation = { gate, gateOptions, connection, queue, notes, view, faults, watch, spy, made: 0, dead: false }
            gate.transform = (frame) => {
                if (incarnation.dead) return frame
                // The state after the frames before this one.
                checkHold(client.user, incarnation, `before a ${String(frame.t)} frame`)
                // The server's clock as this client sees it only goes forward: each aged `ready` adds 8 days (past the key
                // retention of 7 days) for it and for every later `ready`.
                if (frame.t === 'ready' && typeof frame.time === 'number') {
                    if (client.ageNextReady) {
                        client.ageNextReady = false
                        client.ageOffset += 8 * 86_400_000
                        counts.agedReadies += 1
                    }
                    return { ...frame, time: frame.time + client.ageOffset }
                }
                // A lost answer: the `writeResult` goes, and the socket drops in this tick, before a later frame comes as
                // a message of the socket. (Waiting for the answer's `commit` to drop the socket could wait for ever: a
                // close or a restart can come first.) The commit of that number is dropped too, when a release of held
                // frames gives it in the same tick.
                if (client.lose && frame.t === 'writeResult' && frame.ok === true && typeof frame.seq === 'number') {
                    client.lose = false
                    counts.lostAnswers += 1
                    client.lostSeq = frame.seq
                    queueMicrotask(() => {
                        client.lostSeq = null
                        gate.drop()
                    })
                    return null
                }
                if (client.lostSeq !== null && frame.t === 'commit' && frame.seq === client.lostSeq) {
                    return null
                }
                return frame
            }
            client.incarnations.push(incarnation)
            return incarnation
        }

        function newClient(user: 'alice' | 'bob'): Client {
            const inner = memoryQueue()
            const base: ClientBase = {
                user,
                inner,
                storage: options.newKeys === true ? newKeysAtLoad(inner) : inner,
                pool: ids(user),
                incarnations: [],
                passing: true,
                lose: false,
                lostSeq: null,
                ageNextReady: false,
                ageOffset: 0,
                forced: [],
            }
            return Object.assign(base, { current: incarnate(base) })
        }

        const alice = newClient('alice')
        const bob = newClient('bob')
        const clients = [alice, bob]
        const other = (client: Client) => (client === alice ? bob : alice)

        // Writes the steps and every frame of the run to client/.vitest/queue-property-<seed>[-<defect>].txt; gives the path.
        function log(message: string): string {
            mkdirSync(FAILURE_DIR, { recursive: true })
            const named = logOf(seed, options)
            const file = join(FAILURE_DIR, named.file)
            const frames = clients.flatMap((client) =>
                client.incarnations.flatMap((incarnation, number) => incarnation.gate.log.map((each) => `${client.user}#${number} ${each.direction} s${each.held.socket} ${JSON.stringify(each.held.frame)}`))
            )
            writeFileSync(file, `${message}\n\n${named.replay}\n\nhistory (each step and what it did):\n  ${steps.join('\n  ')}\n\nframes:\n${frames.join('\n')}\n`)
            return file
        }
        writeLog = log

        /** One write through the collection, or null when the collection refuses the call (a key it does not hold). */
        // With `titled`: an insert or an update of the client's own pool, so that its ops text is unique (it has a new title).
        // With `own`: the same, but it draws the numbers of a write with no `titled` (so the later choices of the seed stay),
        // at the id `own.id` when it is given.
        function write(client: Client, titled = false, own?: { id?: string }): { settling: Settling; index: number; id: string } | null {
            const incarnation = client.current
            const foreign = !titled && pick() < 1 / 6 && own === undefined
            const pool = foreign ? other(client).pool : client.pool
            const drawn = pool[Math.floor(pick() * POOL)] ?? pool[0] ?? ''
            const id = own?.id ?? drawn
            const title = `t${seed}-${titles++}`
            const remove = !titled && pick() < 0.35 && own === undefined
            const has = incarnation.notes.has(id)
            if (!has && foreign) {
                steps.push(`${client.user}: no write (a row of ${other(client).user} that the collection does not hold)`)
                return null
            }
            let settling: Settling
            if (!has) {
                settling = incarnation.notes.insert({ id, title, private: false, owner: testId(client.user) })
                steps.push(`${client.user}: insert ${id} ${title}`)
            } else if (remove) {
                settling = incarnation.notes.delete(id)
                steps.push(`${client.user}: delete ${id}`)
            } else {
                // An update that changes nothing makes no transaction with a mutation, so no add: the run would count an
                // add that never comes and wait for it at a later step. Titles are unique in a run, so a row with this
                // title is one that the run did not write.
                if (incarnation.notes.get(id)?.title === title) {
                    throw new Error(`${client.user}: an update of ${id} to ${title} changes nothing: the row has that title already (a row of another run?)`)
                }
                settling = incarnation.notes.update(id, (draft) => {
                    draft.title = title
                })
                steps.push(`${client.user}: update ${id} ${title}`)
            }
            const index = incarnation.made
            incarnation.made += 1
            return { settling, index, id }
        }

        // Waits until a write is stored: its transaction settles then (spec decision 28); in the first design it persists
        // until the answer, so the wait is for its add.
        function stored(client: Client, made: { settling: Settling; index: number }, label: string): Promise<unknown> {
            if (design === 'queue') return at(`the store of a write of ${client.user}${label}`, made.settling.when('settled').catch(() => undefined))
            return at(`the add of a write of ${client.user}${label}`, client.current.watch.untilAddSettled(made.index))
        }

        async function writeStep(client: Client): Promise<void> {
            const made = write(client)
            if (made === null) return
            await stored(client, made, '')
        }

        /**
         * The server holds a write back (a transient answer), with a later write on the wire, and the outcome of the later
         * write becomes unknown: the socket closes, or the client dies after it stored the mark. A real server gives no
         * transient answer at will, so the gate holds the client's write frames on the uplink (the server never gets them)
         * and gives the client a `storage` answer for the first (`inject`). The held-back write must end as overtaken
         * (`heldFor`); the later write goes out again. A third write made behind the held-back one is not marked, so an
         * aged `ready` (seeded) does not refuse it, while it refuses the later write, which went on the wire.
         *
         * The first storage step after the answer must be the mark of the held-back write (a defect that stores no mark fails
         * an assertion, not a time-out). In one step of four (`atMark`) the mark waits, the socket closes, and the client dies
         * while the mark still waits: the later write updates the row of the first, and the next socket must not carry it
         * before the mark is stored (if it did, the server would apply it before the first, which the restart sends again).
         * With `whileMarkWaits` (the fixed case `heldMarkCase`), the step is `atMark`, and it runs `whileMarkWaits` on the
         * next socket while the mark still waits, before the client dies.
         */
        async function transientStep(client: Client, whileMarkWaits?: () => Promise<void>): Promise<void> {
            // Drawn first, always: the count of picks of a step must not depend on the state (see `replay` in the header).
            const aged = pick() < 0.5
            const dies = pick() >= 0.5
            // From a second stream, so that the numbers of the first stay those of the seed.
            const atMark = side() < 0.25 || whileMarkWaits !== undefined
            if (!client.passing) {
                steps.push(`${client.user}: no transient step (the gate holds)`)
                return
            }
            await at(`no entry of ${client.user} before a transient step`, untilNoEntries(client.current))
            const incarnation = client.current
            incarnation.gateOptions.holdWrites = true
            client.lose = false
            const from = incarnation.gate.sent.length
            const first = write(client, true)
            if (first === null) throw new Error('a titled write is always made')
            const second = atMark ? write(client, false, { id: first.id }) : write(client)
            const count = second === null ? 1 : 2
            for (const each of [first, second]) {
                if (each !== null) await stored(client, each, ' (transient)')
            }
            const isWrite = (frame: Record<string, unknown>) => frame.t === 'write'
            await at(
                `the write frames of ${client.user} on the uplink`,
                incarnation.gate.nextSent((frame) => isWrite(frame) && incarnation.gate.sent.slice(from).filter((held) => isWrite(held.frame)).length >= count, from)
            )
            const frames = incarnation.gate.sent.slice(from).filter((held) => isWrite(held.frame))
            const held = frames[0]
            if (held === undefined) throw new Error('no write frame')
            const marksBefore = incarnation.faults.log.filter((name) => name === 'markHeld').length
            const callsBefore = incarnation.watch.state.calls
            if (atMark && second !== null) incarnation.faults.held.add('markHeld')
            const answer = { t: 'writeResult', id: held.frame.id, ok: false, error: { code: 'storage', message: 'given by the test: the server did not run the batch' } }
            incarnation.gate.inject(answer)
            if (second === null) {
                // No later write on the wire: the held-back write goes out again on the next socket (the uplink is lost).
                steps.push(`${client.user}: transient answer with no later write; cut`)
                incarnation.gateOptions.holdWrites = false
                incarnation.gate.drop()
                return
            }
            // The client handled the answer before the third write is made: its mark is the first storage step in the queue.
            expect(incarnation.gate.delivered.at(-1)?.frame, `the transient answer reached ${client.user} at once`).toEqual(answer)
            // When the step dies, the third write is one of the client's own rows, so that its add is always a later storage step.
            const third = dies || atMark ? write(client, false, {}) : write(client)
            if (dies || atMark) {
                const markOrAdd = await at(`the mark or the third add of ${client.user}`, nextCallOf(incarnation, callsBefore, ['markHeld', 'add']))
                expect(markOrAdd, `the first storage step of ${client.user} after a transient answer with a later write on the wire is the mark of the held-back write`).toBe('markHeld')
            } else if (third !== null) {
                await stored(client, third, ' behind a held-back one')
            }
            if (atMark) {
                steps.push(`${client.user}: transient answer, a later write of the same row on the wire; cut while the mark waits, and the client dies`)
                incarnation.gateOptions.holdWrites = false
                const sentBefore = incarnation.gate.sent.length
                incarnation.gate.drop()
                // The `ready` of the next socket sends the subscriptions, and in the same call, the writes that can go.
                await at(`the sub of ${client.user} on the next socket`, incarnation.gate.nextSent((frame) => frame.t === 'sub', sentBefore))
                // The server handled every frame of the client on that socket (a later write that went out is applied).
                await at(`the barrier of ${client.user}`, incarnation.gate.drain('notes/notes', { title: { _eq: '-barrier-' } }))
                await whileMarkWaits?.()
                incarnation.faults.kill()
                incarnation.dead = true
                incarnation.connection.close()
                client.passing = true
                client.lostSeq = null
                client.current = incarnate(client)
                counts.diedAtMark += 1
                counts.clientRestarts += 1
                return
            }
            const firstText = incarnation.watch.attempts[first.index] ?? ''
            const secondText = incarnation.watch.attempts[second.index] ?? ''
            client.forced.push(firstText)
            if (aged) {
                client.forced.push(secondText)
                client.ageNextReady = true
            }
            if (!dies) {
                steps.push(`${client.user}: transient answer, a later write on the wire; cut${aged ? '; the next ready is aged' : ''}`)
                counts.overtakenByClose += 1
                incarnation.gateOptions.holdWrites = false
                incarnation.gate.drop()
                return
            }
            steps.push(`${client.user}: transient answer, a later write on the wire; the client dies after the mark${aged ? '; the next ready is aged' : ''}`)
            await at(`the mark of ${client.user}`, incarnation.faults.untilDone('markHeld', marksBefore + 1))
            incarnation.faults.kill()
            incarnation.dead = true
            incarnation.connection.close()
            client.passing = true
            client.lostSeq = null
            client.current = incarnate(client)
            counts.overtakenByRestart += 1
            counts.clientRestarts += 1
        }

        async function restartClient(client: Client): Promise<void> {
            const incarnation = client.current
            const k = 1 + Math.floor(pick() * 3)
            const mode = pick() < 0.5 ? ('before' as const) : ('after' as const)
            const base = incarnation.watch.state.calls
            incarnation.faults.stopAt(k, mode)
            steps.push(`${client.user}: restart at storage step ${k} (${mode})`)
            const made = write(client)
            // The stop fires, or the write's add ended first: then the process dies at once (`kill`), right after the add.
            await at(
                `the stop of ${client.user}`,
                Promise.race([made === null ? Promise.resolve() : incarnation.watch.untilAddSettled(made.index), incarnation.watch.untilCalls(base + k)])
            )
            if (incarnation.watch.state.calls < base + k) {
                steps.push(`${client.user}: the step count ended: kill`)
                incarnation.faults.kill()
            }
            incarnation.dead = true
            incarnation.connection.close()
            client.passing = true
            client.lose = false
            client.lostSeq = null
            client.current = incarnate(client)
            counts.clientRestarts += 1
        }

        async function step(): Promise<void> {
            const client = pick() < 0.5 ? alice : bob
            const roll = pick()
            if (roll < 0.38) return writeStep(client)
            if (roll < 0.44) return transientStep(client)
            if (roll < 0.52) {
                // The steps take microseconds; this one lets the client's frames go and come, so that answers (and lost
                // answers) meet the later steps. It waits only on a client whose gate lets the server's frames pass.
                if (!client.passing) {
                    steps.push(`${client.user}: no idle (the gate holds)`)
                    return
                }
                steps.push(`${client.user}: idle`)
                await at(`no entry of ${client.user} in a step`, untilNoEntries(client.current))
                return
            }
            if (roll < 0.58) {
                steps.push(`${client.user}: cut`)
                client.current.gate.drop()
                return
            }
            if (roll < 0.66) {
                steps.push(`${client.user}: hold`)
                client.passing = false
                return
            }
            if (roll < 0.74) {
                steps.push(`${client.user}: release`)
                client.passing = true
                client.current.gate.releaseAll()
                return
            }
            if (roll < 0.8) {
                steps.push(`${client.user}: lose the next answer`)
                client.lose = true
                return
            }
            if (roll < 0.88) return restartClient(client)
            if (roll < 0.94) {
                steps.push('server: restart')
                await at('the restart of the server', server.restart())
                return
            }
            steps.push('server: restart with a new database id')
            counts.newIdRestarts += 1
            await at('the restart of the server with a new database id', server.restartWithNewId())
        }

        /**
         * The fixed case of a held mark: alice's mark of a held-back write waits (`atMark`), so the add of her third write
         * waits behind it (one storage step at a time) and its transaction persists. On the next socket her gate holds, bob
         * makes two writes, and their two commits reach alice one at a time. The collection may hold the first commit back
         * while the mark runs; invariant 5 must count the mark as a storage step in flight.
         */
        async function heldMarkCase(): Promise<void> {
            await transientStep(alice, async () => {
                steps.push('alice: hold; bob: two writes; alice gets their commits one at a time')
                alice.passing = false
                for (let count = 0; count < 2; count += 1) {
                    const made = write(bob, true)
                    if (made === null) throw new Error('a titled write is always made')
                    await stored(bob, made, ' (held mark)')
                }
                await at('the answers of the writes of bob', untilNoEntries(bob.current))
                const seqs = bob.current.gate.delivered.flatMap((held) => (held.frame.t === 'writeResult' && held.frame.ok === true && typeof held.frame.seq === 'number' ? [held.frame.seq] : [])).slice(-2)
                const gate = alice.current.gate
                const isCommit = (seq: number | undefined) => (frame: Record<string, unknown>) => frame.t === 'commit' && frame.seq === seq
                await at('the second commit of bob at the gate of alice', gate.next(isCommit(seqs[1])))
                gate.releaseUntil(isCommit(seqs[0]))
                checkHold(alice.user, alice.current, 'after the first commit of bob')
                gate.releaseUntil(isCommit(seqs[1]))
                checkHold(alice.user, alice.current, 'after the second commit of bob')
            })
        }

        try {
            if (options.heldMark === true) await heldMarkCase()
            const stepCount = options.heldMark === true ? 0 : STEPS
            for (let index = 0; index < stepCount; index += 1) {
                await step()
                for (const client of clients) checkHold(client.user, client.current, `after step ${index + 1}`)
                if (violation !== null) throw new Error(violation)
            }
            if (violation !== null) throw new Error(violation)
            for (const client of clients) {
                client.passing = true
                client.lose = false
                client.current.gate.releaseAll()
            }
            await at('no entry in both queues', Promise.all(clients.map((client) => untilNoEntries(client.current))))
            if (violation !== null) throw new Error(violation)

            // 1. The server's rows equal the union of the models' rows.
            const models = new Map(clients.map((client) => [client, modelOf(client)]))
            const expected = new Map<string, string>()
            for (const model of models.values()) for (const [id, title] of model.rows) expected.set(id, title)
            const reader = connectAs(server, testId('alice'), { pingAfterMs: 1e9 })
            connections.push(reader)
            const fresh = mounted(createLiveQueryCollection((q) => q.from({ note: createFerrobaseCollection({ connection: reader, package: 'notes', collection: schema.notes }) }).where(({ note }) => inArray(note.id, allIds))))
            await at('the read of the server', fresh.toArrayWhenReady())
            const serverRows = new Map(fresh.toArray.map((row) => [String(row.id), String(row.title)]))
            const differing = allIds.filter((id) => serverRows.get(id) !== expected.get(id)).map((id) => `${id}: server ${serverRows.get(id)}, model ${expected.get(id)}`)
            expect(differing.join('; '), 'check 1: the server rows are the union of the models').toBe('')

            for (const client of clients) {
                const model = models.get(client)
                if (model === undefined) throw new Error('no model')
                counts.refusals += model.refused.length
                // 2. The refused writes, and the keys with an `ok`.
                const refused = await at(`refused() of ${client.user}`, client.current.queue.refused())
                expect(sorted(refused.map((each) => JSON.stringify(each.ops))), `check 2: the refused writes of ${client.user}`).toEqual(sorted(model.refused))
                expect(new Set(refused.map((each) => each.key)).size, `check 2: a refused key two times (${client.user})`).toBe(refused.length)
                const okSeqs = new Map<string, Set<number>>()
                const okText = new Map<string, string>()
                for (const incarnation of client.incarnations) {
                    const frames = new Map<string, { key: string; ops: string }>()
                    for (const held of incarnation.gate.sent) {
                        if (held.frame.t === 'write') frames.set(`${held.socket}:${String(held.frame.id)}`, { key: String(held.frame.key), ops: JSON.stringify(held.frame.ops) })
                    }
                    const byId = new Map([...frames].map(([wire, frame]) => [wire.slice(wire.indexOf(':') + 1), frame]))
                    for (const held of incarnation.gate.delivered) {
                        const frame = held.frame
                        if (frame.t !== 'writeResult' || frame.ok !== true || typeof frame.seq !== 'number') continue
                        const sent = byId.get(String(frame.id))
                        if (sent === undefined) continue
                        okSeqs.set(sent.key, (okSeqs.get(sent.key) ?? new Set()).add(frame.seq))
                        okText.set(sent.key, sent.ops)
                    }
                }
                for (const [key, seqs] of okSeqs) expect(seqs.size, `check 2: the ok answers of key ${key} of ${client.user} have one seq`).toBe(1)
                expect(sorted([...okText.values()]), `check 2: the keys with an ok of ${client.user} are its accepted entries, each one time`).toEqual(sorted(model.accepted))
                // 3. The client's collection equals the new client's read, with no optimistic state.
                const notes = client.current.notes
                // The stream may still bring the last changes of the other user. The wait is for the synced rows, and then
                // for the end of the overlays (`whenIdle`): the server's row is in the collection before the overlay of its
                // write goes (spec section 9), so a snapshot that carries a write shows the synced rows while its overlay
                // still shows. An overlay that never ends hangs at this wait, with its name.
                const synced = () => allIds.every((id) => (notes.base.get(id)?.title ?? null) === (serverRows.get(id) ?? null))
                // The wait listens to the mounted query of the run, not to the collection: a subscription to the collection
                // loads every row of it (a `sub` with no `where`), and its end removes the rows that only it held.
                await at(`the synced rows of ${client.user} equal the server's, and no overlay is left`, untilServerShown(client.current.view, client.current.queue, synced))
                for (const id of allIds) {
                    expect(notes.get(id)?.$hasPendingWrites ?? false, `check 3: ${id} of ${client.user} has no pending write`).toBe(false)
                    expect(notes.has(id), `check 3: ${id} of ${client.user}: shown equals synced`).toBe(notes.base.has(id))
                    expect(notes.get(id)?.title ?? null, `check 3: the title of ${id} that ${client.user} shows is the server's (shown ${JSON.stringify(notes.get(id))}, synced ${JSON.stringify(notes.base.get(id))})`).toBe(serverRows.get(id) ?? null)
                }
                // 4. The store holds no entry.
                const probe = await client.inner.open({ server: server.wsUrl, user: testId(client.user) }, `probe-${seed}`)
                const left = (await probe.load()).entries.length
                probe.close()
                expect(left, `check 4: the store of ${client.user} holds no entry`).toBe(0)
            }
        } catch (error) {
            writeLog = null
            const message = error instanceof Error ? error.message : String(error)
            const file = log(message)
            throw new Error(`seed ${seed}: ${message}\nlog: ${file}\nsteps:\n  ${steps.join('\n  ')}`)
        }
        writeLog = null
        return counts
    }

    for (const seed of SEEDS) {
        it(`seed ${seed}`, async () => {
            const counts = await run(seed)
            totals.refusals += counts.refusals
            totals.lostAnswers += counts.lostAnswers
            totals.clientRestarts += counts.clientRestarts
            totals.newIdRestarts += counts.newIdRestarts
            totals.checksWithEntries += counts.checksWithEntries
            totals.overtakenByClose += counts.overtakenByClose
            totals.overtakenByRestart += counts.overtakenByRestart
            totals.agedReadies += counts.agedReadies
            totals.diedAtMark += counts.diedAtMark
        })
    }

    it('each combination of the options gives other id letters, and the ids of a run fit a test id', () => {
        const letters = allRunLetters()
        expect(letters).toHaveLength(8)
        expect(new Set(letters).size).toBe(letters.length)
        for (const each of letters) {
            expect(() => testId(`${each}7100b5`)).not.toThrow()
            // The prefix of a second run of a seed (`idPrefix`).
            expect(() => testId(`${each}2-7100b5`)).not.toThrow()
        }
    })

    // The log of a run with a planted defect names the meta-test that replays it (the seed alone runs with no defect),
    // and has a file of its own (else it writes over the log of the seed's own run).
    it('the log of a run with a planted defect has a replay line and a file of that run', () => {
        expect(logOf(7005, {})).toEqual({
            file: 'queue-property-7005.txt',
            replay: "seed 7005; replay: pnpm exec vitest run tests/queue-property.test.ts -t 'seed 7005$'",
        })
        expect(logOf(7005, { newKeys: true })).toEqual({
            file: 'queue-property-7005-new-keys.txt',
            replay: "seed 7005 (planted defect: new keys); replay: pnpm exec vitest run tests/queue-property.test.ts -t 'a planted defect fails the property$'",
        })
        expect(logOf(7001, { design: 'wait' })).toEqual({
            file: 'queue-property-7001-first-design.txt',
            replay: "seed 7001 (first design); replay: pnpm exec vitest run tests/queue-property.test.ts -t 'a transaction that persists until the answer fails invariant 5$'",
        })
        expect(logOf(7100, { heldMark: true })).toEqual({
            file: 'queue-property-7100-held-mark.txt',
            replay: "seed 7100 (held mark); replay: pnpm exec vitest run tests/queue-property.test.ts -t 'a held mark with a write behind it holds no commit back past its storage step$'",
        })
    })

    // Seed 7005 has a client restart with an entry on the wire whose answer the client never stored: sent again with a new
    // key, the server applies it a second time (found by running seeds 7000 to 7019 with the defect: 5 of 20 fail).
    it(PLANTED_NEW_KEYS, async () => {
        await expect(run(7005, { newKeys: true })).rejects.toThrow(/check [12]/)
    })

    // Seed 7001 has a write of alice that waits for its answer while the stream brings commits (found by running seeds 7000
    // to 7011 with the first design: 11 of 12 fail at invariant 5).
    it(PLANTED_FIRST_DESIGN, async () => {
        await expect(run(7001, { design: 'wait' })).rejects.toThrow(/invariant 5/)
    })

    // Seed 7004 of CI: a held mark with a later add behind it, while the commits of the other user came.
    it(HELD_MARK, async () => {
        await run(7100, { heldMark: true })
    })

    // The server of the file keeps the rows of each run, and the models start with no row. A run that read the rows of
    // an earlier run would fail the property with no defect (or hang: an update to the title that the row has already
    // makes no write, and the run waits for its add), and a planted defect would then seem to be found.
    it('a second run of a seed on the same server holds the property: no run reads the rows of an earlier run', async () => {
        await run(7005)
        await run(7005)
    })

    it('the runs made refusals, lost answers, client restarts, server restarts with a new id, and checks of the hold while entries waited', () => {
        expect(totals.refusals).toBeGreaterThan(0)
        expect(totals.lostAnswers).toBeGreaterThan(0)
        expect(totals.clientRestarts).toBeGreaterThan(0)
        expect(totals.newIdRestarts).toBeGreaterThan(0)
        expect(totals.checksWithEntries).toBeGreaterThan(0)
    })

    it('the runs made held-back writes that ended as overtaken over a close and over a restart, aged readies, and deaths while a mark waited', () => {
        expect(totals.overtakenByClose).toBeGreaterThan(0)
        expect(totals.overtakenByRestart).toBeGreaterThan(0)
        expect(totals.agedReadies).toBeGreaterThan(0)
        expect(totals.diedAtMark).toBeGreaterThan(0)
    })
})
