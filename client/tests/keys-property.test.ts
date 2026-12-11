// The property test of key subscriptions (2b spec section 16): the real client against the real server. Each seed is
// one random history of the test package `keyprop` (tests/fixtures/keyprop/schema.ts): boards with a lead and cards,
// cards with a board and an assignee, people. Bob writes through his own connection (inserts, updates, link changes,
// a card that moves to another board, deletes of roots and of related rows with their cascades, an id that is
// inserted again after its delete, a row that becomes private or public); Alice writes her own cards through the
// mutations of her collections. Alice's queries mount and unmount at random, as an app does, some of them inside a change
// callback of a collection during a store write of a frame (`arm`):
//
// - `boards`: the boards of the run through `fetchRelations('lead', 'cards_via_board', 'cards_via_board.assignee')`;
// - `cards`: the cards of the run, with a left join to their assignee (TanStack DB loads the people lazily);
// - `cardBoards`: the cards of the run through `fetchRelations('board', 'board.lead')` (a nested forward path).
// - `boardCards`: the boards of the run with an include of their cards (`toArray`, a lazy load of the back relation).
//
// Every frame of the server to Alice waits in the frame gate (tests/frame-gate.ts). After each step the test releases a
// random number of the frames that wait, in order: answers arrive late relative to Alice's own actions. The socket
// drops now and then (a resumed reconnect), and for some seeds the server restarts (a reconnect that is not resumed: the
// server resumes a session across a restart, so the gate gives that `ready` as not resumed, see `forgetSession`; the
// reconnect after that one is not resumed by the server itself). At the end of a history every `sub` must have its
// `unsub` and every added key value its remove (`endOfHistory`).
//
// The oracle, at each settled point: the stores hold exactly the rows that a fresh read gives for the mounted queries:
// the root rows of each mounted query and the related rows reachable from them through its paths, each at its newest
// version, and no other row. The fresh read is a new connection of Alice that subscribes from nothing, with a plain
// `sub` for the rows of the run of each collection; the test follows the paths itself. One documented exception, as in
// tests/filing.test.ts: TanStack DB keeps the key loads of the join (`cards`) and of the include (`boardCards`) for the
// values that it saw, until it asks for new ones, so the rows of those open loads are expected too. The test records the
// open loads at TanStack DB's boundary (`_sync.loadSubset` without its `_sync.unloadSubset`, in the current sync run),
// not in the client under test. The results of the join and of the include must also equal the fresh read.
//
// The oracle runs after about 8% of the steps, at the end, and after every query ended. A check settles the client
// first: every held frame goes to the client, so a check at every step would leave no answer held across steps, and
// the orders in which late answers meet later actions are what the test is for. 8% gives about three checks in a
// history of 40 steps, at points that the seed chooses.
//
// Settled is an event (see `settle`): nothing waits in the gate, the connection's send queue is empty with no timer
// armed (`sendStateOf`), every load and mutation settled, Alice got the commit of every write, and after that a drain
// round trip of the gate (a barrier `sub` that the gate itself sends on Alice's socket; the server handles the frames
// of a connection in order) brings nothing new. A `ping` is not a barrier: the server answers it at once, before a
// pending query.
//
// One seed gives one history (asserted for some seeds by "one seed gives one history"). The client is a function of
// the frames that the gate gives it, and the gate gives frames only when the test releases them. What the server sends
// is fixed by these rules: before each write of Bob, the gate's drain makes sure that the server handled every frame
// that Alice sent (no query of Alice runs during the commit), and after it the test waits until the commit's `commit`
// frame came to Alice's socket (the server gave the commit to Alice's connection before her next frame); before the
// test chooses how many frames to release, `quiet` waits until every frame that the server owes for what Alice sent is
// in the gate, so the held list is complete; each step begins with `quiet` too. Alice's writes wait in the gate
// (`holdWrites`) and `quiet` sends them, one at a time or, for a seeded fraction of steps, two at a time: the gate
// sends the frames up to that many writes and waits for their `writeResult` frames and the `commit` of each commit
// (the server gives a commit to a connection from its hub, apart from the connection's own frames). On this server a
// `writeResult` comes before the frames of its own commit, and with two writes in flight both `writeResult` frames come
// before the first commit's frames (FrameGate.flushUplink, beforeEarlierCommit); the seed chooses where the releases cut that order, so
// a `writeResult` can reach the client while its commit's frames still wait (`writeResultBeforeChange`). A seeded
// fraction of Alice's steps drops the socket while a `writeResult` waits in the gate: the server answered, the client
// never gets the answer, sends the write again and gets the stored answer (`answerLostByDrop`). The choices of a step
// depend only on the random numbers of the seed and on the test's model, not on the store. What the seed does not fix: the server's numbers (`seq` goes on across seeds; the history compares their
// ranks), random write keys and session texts, and the times. No result may depend on the times: each mounted query
// holds a subscriber until its unmount, as a mounted component does, so TanStack DB does not clean it up when its
// gcTime passes (see "one seed gives one history"). If the server handled one of Alice's queries and a
// commit in the other order, the client would get another legal order of frames (a snapshot with the commit in it, or
// a snapshot before it and then the `change`); the rules above remove that case, and the oracle does not depend on it:
// it compares settled stores with a fresh read, which is the same for every legal order.

// To run one seed: FERROBASE_KEYS_SEED=<seed> pnpm exec vitest run tests/keys-property.test.ts. To run more seeds:
// FERROBASE_KEYS_SEEDS=<count>. With FERROBASE_KEYS_DEBUG=1 the test writes each step and each frame to stderr.

import { createLiveQueryCollection, eq, toArray } from '@tanstack/db'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { isDeepStrictEqual } from 'node:util'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { connect, createFerrobaseCollection, type Expr, type Row, type WriteOp } from '../src/index.ts'
import { sendStateOf } from '../src/connection.ts'
import { writtenSizeOf } from '../src/collection.ts'
import { registryOf } from '../src/registry.ts'
import schema from './fixtures/keyprop/schema.ts'
import { FrameGate } from './frame-gate.ts'
import { keyLoadOf, mounted, nameOf, testId } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

const PEOPLE = 'keyprop/people'
const BOARDS = 'keyprop/boards'
const CARDS = 'keyprop/cards'
const ALICE = testId('alice')
const BOB = testId('bob')
// The run value of no row: the `where` of the barrier subscription.
const BARRIER = '~barrier'
const STEPS = 40
// The seeds of a normal run; FERROBASE_KEYS_SEED runs one seed of each mode.
const SEEDS = Array.from({ length: 250 }, (_, index) => index + 1)
const META_SEEDS = Array.from({ length: 6 }, (_, index) => index + 1)
// The test runs many seeds against a real server: this is a guard against a hang, not a measure.
const RUN_TIMEOUT_MS = 600_000
const DEBUG = process.env.FERROBASE_KEYS_DEBUG === '1'
const FAILURE_DIR = join(import.meta.dirname, '..', '.vitest')

type Mode = 'normal' | 'prefetch off' | 'no change prefetch'
type Plant = 'drop keyed rows' | 'drop change delete' | 'replay old version'
type QueryName = 'boards' | 'cards' | 'cardBoards' | 'boardCards'
const QUERY_NAMES: QueryName[] = ['boards', 'cards', 'cardBoards', 'boardCards']

function random(seed: number): () => number {
    let state = seed >>> 0
    return () => {
        state = (state + 0x6d2b79f5) >>> 0
        let t = state
        t = Math.imul(t ^ (t >>> 15), t | 1)
        t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296
    }
}

/** How often each case ran: the test asserts that each case ran in some seed. */
function newCoverage() {
    return {
        linkChange: 0,
        childMove: 0,
        unmountWhileHeld: 0,
        // An unmount and a mount that the app makes inside a change callback of a collection during a store write of
        // a frame: TanStack DB calls `unloadSubset` and `loadSubset` inside that write.
        unmountInCallback: 0,
        mountInCallback: 0,
        readdBeforeAnswer: 0,
        resumed: 0,
        // Not resumed: the `ready` after a restart that the gate gives as not resumed, and a `ready` that the server
        // itself gives as not resumed (the reconnect after that one: its `hello` names the session of the gate).
        notResumed: 0,
        trueNotResumed: 0,
        includeMounts: 0,
        unloads: 0,
        // Alice's writes: a `writeResult` that reached the client while the frames of its commit still waited; two
        // writes on the wire at once; a write that the server answered, with the answer lost by a drop; an insert of an
        // id that Alice deleted; Alice's delete refused while her insert of the same id waits for its answer.
        writeResultBeforeChange: 0,
        twoWritesInFlight: 0,
        answerLostByDrop: 0,
        aliceReinsert: 0,
        refusedDeleteWithPendingInsert: 0,
        nestedPath: 0,
        unreadable: 0,
        readableAgain: 0,
        rootDelete: 0,
        relatedDelete: 0,
        reinsert: 0,
        mutations: 0,
        checks: 0,
        // Frames with `expanded` that reached the client, and prefetched values that went with `since` and got a delta.
        prefetchFrames: 0,
        changePrefetchFrames: 0,
        sinceDelta: 0,
        replays: 0,
    }
}
type Coverage = ReturnType<typeof newCoverage>

const runIs = (value: string): Expr => ({ eq: [{ field: 'run' }, { value }] })

/** A row of the store with no virtual fields of TanStack DB. */
function plain(row: object): Row {
    return Object.fromEntries(Object.entries(row).filter(([field]) => !field.startsWith('$'))) as Row
}

function byId(rows: Iterable<Row>): Record<string, Row> {
    return Object.fromEntries([...rows].map((row): [string, Row] => [String(row.id), row]).sort(([a], [b]) => (a < b ? -1 : 1)))
}

/** The difference of two stores, by id: missing rows, rows beyond the truth, rows at another version. */
function difference(name: string, actual: Record<string, Row>, expected: Record<string, Row>): string[] {
    const lines: string[] = []
    for (const [id, row] of Object.entries(expected)) {
        const found = actual[id]
        if (found === undefined) {
            lines.push(`${name}: missing ${nameOf(id)} (version ${row._version})`)
        } else if (!isDeepStrictEqual(found, row)) {
            lines.push(`${name}: ${nameOf(id)} is ${JSON.stringify(found)}, the truth is ${JSON.stringify(row)}`)
        }
    }
    for (const id of Object.keys(actual)) {
        if (!(id in expected)) {
            lines.push(`${name}: ${nameOf(id)} is beyond the truth`)
        }
    }
    return lines
}

/** The `expanded` of a frame per mode: all, none, or none in `change` frames. */
function strip(mode: Mode, frame: Record<string, unknown>): Record<string, unknown> {
    if (mode === 'prefetch off' || (mode === 'no change prefetch' && frame.t === 'change')) {
        const { expanded: _expanded, ...rest } = frame
        return rest
    }
    return frame
}

/** One random history and its checks. */
interface Outcome {
    failures: string[]
    coverage: Coverage
    // The history with what depends on the run left out (see `normalized`): the steps, and every frame in order.
    history: string[]
    // The steps alone, with the tag of the run left out.
    steps: string[]
}

// One task of the event loop: what the client does with a frame that it got runs before the next one.
const macrotaskOf = () => new Promise<void>((resolve) => setImmediate(resolve))

// Fields that differ between two runs of one history: random keys, the session, the server's settings, and the
// server's clock (`ready.time`). No row of this schema has a field with one of these names.
const RUN_FIELDS = new Set(['key', 'session', 'resume', 'schemaVersion', 'limits', 'time'])

/**
 * The frames of a history in a form that two runs of the same seed share: the ids are their names without the run's
 * tag, the commit numbers (`seq`, `since`) are their ranks in the history (the server's count goes on across seeds),
 * and the fields of RUN_FIELDS are left out.
 */
function normalized(log: readonly { direction: string; held: { socket: number; frame: Record<string, unknown> } }[], tag: string): string[] {
    const numbers = new Set<number>()
    const collect = (value: unknown, key: string) => {
        if ((key === 'seq' || key === 'since') && typeof value === 'number') numbers.add(value)
        if (Array.isArray(value)) for (const item of value) collect(item, '')
        else if (typeof value === 'object' && value !== null) for (const [inner, item] of Object.entries(value)) collect(item, inner)
    }
    for (const entry of log) collect(entry.held.frame, '')
    const rank = new Map([...numbers].sort((a, b) => a - b).map((value, index): [number, number] => [value, index]))
    const form = (value: unknown, key: string): unknown => {
        if ((key === 'seq' || key === 'since') && typeof value === 'number') return `#${rank.get(value)}`
        if (typeof value === 'string') return value === tag ? 'TAG' : value.replace(/0[0-9A-F]{25}/g, (id) => nameOf(id).replace(tag, ''))
        if (Array.isArray(value)) return value.map((item) => form(item, ''))
        if (typeof value === 'object' && value !== null) {
            return Object.fromEntries(Object.entries(value).filter(([inner]) => !RUN_FIELDS.has(inner)).map(([inner, item]) => [inner, form(item, inner)]))
        }
        return value
    }
    return log.map((entry) => `${entry.direction === 'sent' ? '->' : '<-'} ${entry.held.socket} ${JSON.stringify(form(entry.held.frame, ''))}`)
}

describe('key subscriptions: the property against the real server', () => {
    let server: TestServer

    beforeAll(async () => {
        server = await startServer()
    })

    afterAll(async () => {
        await server.stop()
    })

    // `label` starts the tag of the run: a named regression case runs a seed with ids of its own.
    // `liveQueryGcTime`: the gcTime of the mounted queries (TanStack DB's default for a live query is 5000 ms).
    // `arming`: a mount or unmount step may be armed (see `arm`); the named regressions run with it off.
    async function run(seed: number, mode: Mode, plant: Plant | null, label = '', liveQueryGcTime?: number, arming = true): Promise<Outcome> {
        const pick = random(seed)
        const letter = { normal: 'N', 'prefetch off': 'P', 'no change prefetch': 'C' }[mode]
        const tag = `${label}${plant === null ? '' : `X${['drop keyed rows', 'drop change delete', 'replay old version'].indexOf(plant)}`}${letter}${seed}`
        const coverage = newCoverage()
        const failures: string[] = []
        const steps: string[] = []
        if (DEBUG) {
            const push = steps.push.bind(steps)
            steps.push = (...items: string[]) => {
                for (const item of items) process.stderr.write(`[${tag}] ${item}\n`)
                return push(...items)
            }
        }
        const protocolErrors: string[] = []
        const id = (name: string) => testId(`${tag}${name}`)

        // Alice's connection, through the gate; the jitter of a back-off is 1, and the keepalive never runs.
        // Alice's writes wait in the gate until `quiet` sends them, one at a time (see `FrameGate.flushUplink`).
        const gate = new FrameGate({ holdWrites: true })
        const trace = (text: string) => {
            if (DEBUG) process.stderr.write(`[${tag}]     ${text}\n`)
        }
        if (DEBUG) {
            const push = gate.log.push.bind(gate.log)
            gate.log.push = (...entries) => {
                for (const entry of entries) trace(`${entry.direction === 'sent' ? '->' : '<-'} ${entry.held.socket} ${JSON.stringify(entry.held.frame).slice(0, 300)}`)
                return push(...entries)
            }
        }
        // A failure: its text with the step list, and a file under client/.vitest/ with the steps and the whole ordered
        // log of the gate (every frame that Alice sent and got), named in the text.
        let failureFiles = 0
        function fail(text: string) {
            failureFiles += 1
            const file = join(FAILURE_DIR, `keys-property-${tag}-${mode.replaceAll(' ', '-')}-${failureFiles}.txt`)
            mkdirSync(FAILURE_DIR, { recursive: true })
            const log = gate.log.map((entry) => `${entry.direction === 'sent' ? '->' : '<-'} ${entry.held.socket} ${JSON.stringify(entry.held.frame)}`)
            writeFileSync(file, `${text}\n\nsteps:\n  ${steps.join('\n  ')}\n\nframes:\n${log.join('\n')}\n`)
            failures.push(`seed ${seed} (${mode}${plant === null ? '' : `, planted: ${plant}`}) ${text}\nlog: ${file}\nsteps:\n  ${steps.join('\n  ')}`)
        }
        const lastRows = new Map<string, Row>()
        // The server resumes a session across a restart (the session is a fingerprint of the database, the schema and
        // the user). After a restart the gate gives the next `ready` as not resumed, with another session text: the
        // client takes the path of a new session, and its next `hello` is not resumed on the server either.
        let forgetSession = false
        gate.transform = (frame, socket) => {
            // A refusal for the message rate or for storage makes the client send again after a timer, which the settle
            // does not see: the run must not have one (the server's burst is far above the frames of one socket).
            const refusal = frame.t === 'error' ? frame.code : frame.t === 'writeResult' && frame.ok === false ? (frame.error as { code?: unknown } | undefined)?.code : undefined
            if (refusal === 'rate_limited' || refusal === 'storage') {
                fail(`: the server refused a frame of Alice with ${refusal}: the client waits on a timer that the settle does not see`)
            }
            if (frame.t === 'ready' && socket > 0) {
                if (forgetSession) {
                    forgetSession = false
                    coverage.notResumed += 1
                    return { ...frame, resumed: false, session: 'f'.repeat(32) }
                }
                if (frame.resumed === false) {
                    coverage.notResumed += 1
                    coverage.trueNotResumed += 1
                } else {
                    coverage.resumed += 1
                }
            }
            const given = strip(mode, frame)
            if (Array.isArray(given.expanded) && given.expanded.length > 0) {
                coverage.prefetchFrames += 1
                if (given.t === 'change') {
                    coverage.changePrefetchFrames += 1
                }
            }
            if (plant === 'drop keyed rows' && given.t === 'keyed') {
                return { ...given, rows: [] }
            }
            if (plant === 'drop change delete' && given.t === 'change' && given.event === 'delete') {
                return null
            }
            if (plant === 'replay old version' && given.t === 'change' && given.event === 'update' && plainSub(String(given.sub))) {
                const row = given.row as Row
                const key = `${socket}|${String(given.sub)}|${String(row.id)}`
                const old = lastRows.get(key)
                lastRows.set(key, row)
                if (old !== undefined && Number(old._version) < Number(row._version)) {
                    coverage.replays += 1
                    // The older row after the newer one, on the same subscription: the version rule keeps the newer.
                    return [given, { t: 'change', sub: given.sub, seq: given.seq, event: 'update', row: old }]
                }
            }
            return given
        }
        // A `sub` of Alice with no `keys` (a subset of a collection or the barrier).
        const plainSub = (wireId: string) => gate.sent.some((held) => held.frame.t === 'sub' && held.frame.id === wireId && held.frame.keys === undefined)
        const alice = connect({
            url: server.wsUrl,
            userId: ALICE,
            webSocketFactory: gate.factory,
            random: () => 0.5,
            pingAfterMs: 1e9,
            onProtocolError: (error) => protocolErrors.push(`${error.code}: ${error.message}`),
        })
        const people = createFerrobaseCollection({ connection: alice, package: 'keyprop', collection: schema.people })
        const boards = createFerrobaseCollection({ connection: alice, package: 'keyprop', collection: schema.boards })
        const cards = createFerrobaseCollection({ connection: alice, package: 'keyprop', collection: schema.cards })
        // The open key loads of the join and of the include (a `where` that ends in `in(field, values)`), recorded at
        // TanStack DB's boundary: what core asked the collection to load (`_sync.loadSubset`) and has not unloaded
        // (`_sync.unloadSubset`) in the current sync run of the collection. The client under test does not write this
        // record, so a client that never lets a key load go is not excused by it.
        const openLoads = new Map<object, { collection: string; field: string; values: readonly unknown[]; owner: { _sync: { getSyncRunGeneration(): number } }; generation: number }>()
        for (const [collection, made] of [
            [PEOPLE, people],
            [BOARDS, boards],
            [CARDS, cards],
        ] as const) {
            const sync = made._sync
            const load = sync.loadSubset.bind(sync)
            const unload = sync.unloadSubset.bind(sync)
            sync.loadSubset = (options) => {
                const key = keyLoadOf(options.where)
                if (key !== null) {
                    openLoads.set(options, { collection, ...key, owner: made, generation: sync.getSyncRunGeneration() })
                }
                return load(options)
            }
            sync.unloadSubset = (options) => {
                // Asserted above zero over the seeds: a TanStack DB that unloads by another path must not pass silently.
                coverage.unloads += 1
                openLoads.delete(options)
                unload(options)
            }
        }

        // Bob's connection: not gated; its gate lets every frame through, so that the test reads the number of each
        // of his writes.
        let writerGate = new FrameGate({ pass: () => true })
        let writer = connect({ url: server.wsUrl, userId: BOB, webSocketFactory: writerGate.factory })
        let lastWrite = 0
        const writeSeqs = (frames: { frame: Record<string, unknown> }[]) => frames.filter((held) => held.frame.t === 'writeResult' && typeof held.frame.seq === 'number').map((held) => Number(held.frame.seq))

        // The generator's model of the rows (what the writes did, with the cascades of a delete). The oracle does not
        // read it: the truth is the server's.
        const model = new Map<string, Map<string, Row>>([
            [PEOPLE, new Map()],
            [BOARDS, new Map()],
            [CARDS, new Map()],
        ])
        const deleted = new Set<string>()
        const table = (collection: string) => model.get(collection) as Map<string, Row>
        const readable = (row: Row | undefined) => row !== undefined && (row.private === false || row.owner === ALICE)
        const pickOf = <T>(items: readonly T[]): T | undefined => items[Math.floor(pick() * items.length)]
        const existing = (collection: string, filter: (row: Row) => boolean = () => true) => [...table(collection).values()].filter(filter)
        const linkOf = (collection: string, filter?: (row: Row) => boolean): string | null => {
            const choices = existing(collection, filter)
            return pick() < 0.2 ? null : (pickOf(choices)?.id as string | undefined) ?? null
        }

        function removeFromModel(collection: string, rowId: string) {
            table(collection).delete(rowId)
            deleted.add(rowId)
            if (collection === PEOPLE) {
                for (const board of table(BOARDS).values()) {
                    if (board.lead === rowId) board.lead = null
                }
                for (const card of table(CARDS).values()) {
                    if (card.assignee === rowId) card.assignee = null
                }
            }
            if (collection === BOARDS) {
                for (const card of [...table(CARDS).values()]) {
                    if (card.board === rowId) removeFromModel(CARDS, String(card.id))
                }
            }
        }

        // A write of Bob at a point that the history fixes: the server has handled every frame that Alice sent (the
        // gate's drain), so no query of Alice runs on the server during the commit; and after the commit the test waits
        // until the commit's `commit` frame came to Alice's socket, so that the server has given the commit to Alice's
        // connection before Alice sends her next frame. So the frames that Alice gets depend on the seed and on the
        // order in which the gate releases them, and not on the scheduling of the server.
        async function write(ops: WriteOp[], what: string) {
            steps.push(what)
            await quiet()
            const before = writerGate.delivered.length
            try {
                await writer.write(ops)
            } catch (error) {
                fail(`: a write of Bob failed (${what}): ${error instanceof Error ? error.message : String(error)}`)
                return false
            }
            const seq = Math.max(0, ...writeSeqs(writerGate.delivered.slice(before)))
            lastWrite = Math.max(lastWrite, seq)
            await gate.nextOnSocket((frame) => frame.t === 'commit' && Number(frame.seq) >= seq)
            return true
        }

        // The queries that are mounted, and what each waits for.
        interface Mounted {
            query: { preload(): Promise<void>; cleanup(): Promise<void>; readonly status: string; subscribeChanges(callback: () => void): { unsubscribe(): void } }
            // The subscriber of the mounted component (as `useLiveQuery` holds one): with no subscriber, TanStack DB
            // cleans the query up after its gcTime, at a time that only the clock fixes.
            subscription?: { unsubscribe(): void }
            settled: boolean
            ended?: boolean
            shown?: () => unknown[]
        }
        const mounted = new Map<QueryName, Mounted>()
        const pending = new Set<Promise<unknown>>()
        const track = (promise: Promise<unknown>, what: string, onError: (error: unknown) => void = (error) => fail(`: ${what} failed: ${String(error)}`)) => {
            const tracked = promise.then(
                () => undefined,
                (error: unknown) => onError(error)
            )
            pending.add(tracked)
            void tracked.finally(() => pending.delete(tracked))
        }

        function mount(name: QueryName) {
            let made: Mounted
            if (name === 'boards') {
                const query = createLiveQueryCollection({
                    gcTime: liveQueryGcTime,
                    query: (q) => q.from({ board: boards.fetchRelations('lead', 'cards_via_board', 'cards_via_board.assignee') }).where(({ board }) => eq(board.run, tag)),
                })
                made = { query, settled: false }
            } else if (name === 'cards') {
                const query = createLiveQueryCollection({
                    gcTime: liveQueryGcTime,
                    query: (q) =>
                        q
                            .from({ card: cards })
                            .where(({ card }) => eq(card.run, tag))
                            .join({ person: people }, ({ card, person }) => eq(card.assignee, person.id), 'left')
                            .select(({ card, person }) => ({ id: card.id, assignee: card.assignee, name: person?.name })),
                })
                made = { query, settled: false, shown: () => query.toArray.map((row) => [row.id, row.assignee, row.name ?? null]).sort() }
            } else if (name === 'cardBoards') {
                const query = createLiveQueryCollection({
                    gcTime: liveQueryGcTime,
                    query: (q) => q.from({ card: cards.fetchRelations('board', 'board.lead') }).where(({ card }) => eq(card.run, tag)),
                })
                made = { query, settled: false }
            } else {
                // An include: the cards of each board, a lazy load of the back relation (`in(board, [...])`).
                const query = createLiveQueryCollection({
                    gcTime: liveQueryGcTime,
                    query: (q) =>
                        q
                            .from({ board: boards })
                            .where(({ board }) => eq(board.run, tag))
                            .select(({ board }) => ({ id: board.id, cards: toArray(q.from({ card: cards }).where(({ card }) => eq(card.board, board.id))) })),
                })
                coverage.includeMounts += 1
                made = { query, settled: false, shown: () => query.toArray.map((row) => [row.id, row.cards.map((item) => item.id).sort()]).sort() }
            }
            made.subscription = made.query.subscribeChanges(() => {})
            mounted.set(name, made)
            track(
                made.query.preload().then(() => {
                    made.settled = true
                }),
                `the load of ${name}`,
                (error) => {
                    // An unmount before the load ends abandons the load: TanStack DB rejects it with an AbortError.
                    if (!(made.ended === true && error instanceof Error && error.name === 'AbortError')) {
                        fail(`: the load of ${name} failed: ${String(error)}`)
                    }
                }
            )
        }

        // A step can arm an unmount or a mount instead of making it at once: it runs in the next change callback of the
        // query's root collection that runs inside a store write of the client while the step releases frames. The
        // choice to arm has its own random stream, but an armed step changes the mounted queries and the held frames,
        // and so the later choices of the seed: a seed's history is not the one it had before arming. The named
        // regressions run with `arming` off, so that they keep their histories.
        const armPick = random(seed ^ 0x9e3779b9)
        const aliceFiling = registryOf(alice).filing
        const armed = new Set<{ unsubscribe(): void }>()
        let releasing = false
        function arm(name: QueryName, action: 'mount' | 'unmount') {
            const root = name === 'boards' || name === 'boardCards' ? 'boards' : 'cards'
            steps.push(`arm: ${action} ${name} in the next change of ${root}`)
            let subscription: { unsubscribe(): void } | null = null
            const fire = () => {
                if (!releasing || !aliceFiling.writing || subscription === null) {
                    return
                }
                subscription.unsubscribe()
                armed.delete(subscription)
                if (action === 'unmount' && mounted.has(name)) {
                    steps.push(`  unmount ${name} inside a change of ${root} (${gate.held().length} frames held)`)
                    coverage.unmountInCallback += 1
                    unmount(name)
                } else if (action === 'mount' && !mounted.has(name)) {
                    steps.push(`  mount ${name} inside a change of ${root}`)
                    coverage.mountInCallback += 1
                    mount(name)
                }
            }
            // No initial state: the subscription loads nothing.
            const made = root === 'boards' ? boards.subscribeChanges(fire) : cards.subscribeChanges(fire)
            subscription = made
            armed.add(made)
        }

        function unmount(name: QueryName) {
            const found = mounted.get(name)
            if (found === undefined) {
                return
            }
            if (gate.held().some((held) => ['snapshot', 'delta', 'keyed'].includes(String(held.frame.t)))) {
                coverage.unmountWhileHeld += 1
            }
            mounted.delete(name)
            found.ended = true
            found.subscription?.unsubscribe()
            track(found.query.cleanup(), `the end of ${name}`)
        }

        // Releases one held frame. The close of a socket is released with a fake clock for the back-off, so that the
        // connection opens its next socket at once.
        function releaseOne() {
            const next = gate.held()[0]
            if (next?.frame.t === 'close') {
                vi.useFakeTimers({ toFake: ['setTimeout'] })
                try {
                    gate.releaseNext()
                    // The back-off timer of the reconnect (its delay grows with each failed attempt).
                    vi.runOnlyPendingTimers()
                } finally {
                    vi.useRealTimers()
                }
                return
            }
            gate.releaseNext()
        }

        function release(count: number) {
            for (let index = 0; index < count && gate.held().length > 0; index += 1) {
                releaseOne()
            }
        }

        const macrotask = () => new Promise<void>((resolve) => setImmediate(resolve))

        // The highest commit that Alice got: a `commit`, or the `seq` of a `ready`.
        const seen = () => Math.max(0, ...gate.delivered.filter((held) => held.frame.t === 'commit' || held.frame.t === 'ready').map((held) => Number(held.frame.seq)))
        const last = () => Math.max(lastWrite, ...writeSeqs(gate.delivered))
        const drainAlice = () => gate.drain(PEOPLE, { run: { _eq: BARRIER } })

        // Every frame that the server owes Alice for what she sent is in the gate: the client's reactions to the frames
        // released so far went out (a macrotask), and a drain round trip came back with no new frame sent meanwhile.
        // Only then does the test decide what to release, so the held list is the same in every run of the seed.
        // The server answers a `write` on the connection, but gives the `commit` (and each `change`) of that commit to
        // the connection from its hub, at a time of its own: so after a drain, the test also waits for the `commit` of
        // each write that the server answered on the current socket (it comes, or the socket closes).
        async function commitsOfWrites() {
            const socket = Math.max(0, ...gate.log.map((entry) => entry.held.socket))
            const arrived = [...gate.delivered, ...gate.held()].filter((held) => held.socket === socket)
            const answered = arrived.filter((held) => held.frame.t === 'writeResult' && typeof held.frame.seq === 'number').map((held) => Number(held.frame.seq))
            // A write whose commit came before this socket's `ready` (a stored answer, given again after a reconnect)
            // has no `commit` on this socket.
            const readySeq = Math.max(0, ...arrived.filter((held) => held.frame.t === 'ready').map((held) => Number(held.frame.seq)))
            const owed = Math.max(0, ...answered.filter((seq) => seq > readySeq))
            const has = (frame: Record<string, unknown>) => frame.t === 'commit' && Number(frame.seq) >= owed
            if (owed > 0 && !arrived.some((held) => has(held.frame))) {
                await gate.nextOnSocket((frame) => has(frame))
            }
        }

        // `inFlight`: how many of Alice's writes the gate lets go to the server at once (see `FrameGate.flushUplink`).
        async function quiet(inFlight = 1) {
            for (;;) {
                await macrotask()
                if ((await gate.flushUplink(inFlight)) > 1) {
                    coverage.twoWritesInFlight += 1
                }
                const mark = gate.sent.length
                await drainAlice()
                await commitsOfWrites()
                await macrotask()
                if (gate.sent.length === mark && gate.uplinkCount() === 0) {
                    return
                }
            }
        }

        // Settled is an event. Each condition below is checked, and then a drain round trip (a barrier `sub` of the
        // gate on Alice's socket, sent after the conditions hold) is answered with nothing new: the server owes Alice
        // nothing, no frame waits in the gate, the connection's send queue is empty and has no timer armed (frames that
        // wait for a token or for a retry after `rate_limited` are not on the wire yet), every load and every mutation
        // settled, and Alice got the commit of every write. A round trip that brings no change and finds a load still
        // waiting is a stall; many stalls in a row are a failure ("does not settle"), never a settled end.
        async function settle(label: string) {
            let stalls = 0
            for (;;) {
                await macrotask()
                trace(`settle ${label}: seen ${seen()}, last ${last()}, held ${gate.held().length}, pending ${pending.size}, mounted ${[...mounted.entries()].map(([name, entry]) => `${name}${entry.settled ? '' : ' (loading)'}`).join(', ')}`)
                if (gate.held().length > 0 || gate.uplinkCount() > 0) {
                    await quiet()
                    release(gate.held().length)
                    stalls = 0
                    continue
                }
                const send = sendStateOf(alice)
                if (send.timers > 0) {
                    throw new Error(`at ${label}: the connection has ${send.timers} timer(s) armed to send later (the message rate, or a reconnect): the settle cannot see what they will send`)
                }
                const loading = [...mounted.values()].some((entry) => !entry.settled)
                const mark = gate.sent.length
                const owed = send.queued > 0 || pending.size > 0 || loading || seen() < last()
                // The barrier round trip, after the conditions; a frame that comes meanwhile is a change.
                const lost = new AbortController()
                const changed = await Promise.race([drainAlice().then(() => false), gate.next(() => true, lost.signal).then(() => true)])
                lost.abort()
                await macrotask()
                if (changed || gate.held().length > 0 || gate.sent.length !== mark) {
                    stalls = 0
                    continue
                }
                if (!owed && sendStateOf(alice).queued === 0 && pending.size === 0) {
                    return
                }
                stalls += 1
                if (stalls > 20) {
                    throw new Error(`at ${label}: the client does not settle: ${send.queued} frames queued, ${pending.size} pending, loading ${loading}, seen ${seen()} of ${last()}`)
                }
            }
        }

        // A fresh read of the rows of the run that Alice may read: a new connection, one plain `sub` for each collection.
        async function truth(): Promise<Record<string, Map<string, Row>>> {
            const reader = connect({ url: server.wsUrl, userId: ALICE })
            try {
                const read = (collection: string) =>
                    new Promise<Row[]>((resolve, reject) => {
                        const end = reader.subscribe(collection, { where: runIs(tag) }, {
                            onSnapshot: (rows) => {
                                end()
                                resolve(rows)
                            },
                            onDelta: () => reject(new Error('a fresh read got a delta')),
                            onInsert: () => {},
                            onUpdate: () => {},
                            onDelete: () => {},
                            onError: reject,
                        })
                    })
                const [p, b, c] = await Promise.all([read(PEOPLE), read(BOARDS), read(CARDS)])
                const map = (rows: Row[]) => new Map(rows.map((row): [string, Row] => [String(row.id), row]))
                return { [PEOPLE]: map(p), [BOARDS]: map(b), [CARDS]: map(c) }
            } finally {
                reader.close()
            }
        }

        async function check(label: string) {
            try {
                await settle(label)
            } catch (error) {
                fail(error instanceof Error ? error.message : String(error))
                return
            }
            coverage.checks += 1
            // The records of each key set that hold the same fact agree.
            const problems = registryOf(alice).filing.consistencyProblems()
            if (problems.length > 0) {
                fail(`${label}: the records of the filing disagree:\n  ${problems.join('\n  ')}`)
            }
            const rows = await truth()
            const P = rows[PEOPLE] as Map<string, Row>
            const B = rows[BOARDS] as Map<string, Row>
            const C = rows[CARDS] as Map<string, Row>
            const want = { people: new Set<string>(), boards: new Set<string>(), cards: new Set<string>() }
            const add = (into: Set<string>, from: Map<string, Row>, value: unknown) => {
                if (typeof value === 'string' && from.has(value)) {
                    into.add(value)
                }
            }
            if (mounted.has('boards')) {
                for (const board of B.values()) {
                    want.boards.add(String(board.id))
                    add(want.people, P, board.lead)
                }
                for (const card of C.values()) {
                    if (typeof card.board === 'string' && B.has(card.board)) {
                        want.cards.add(String(card.id))
                        add(want.people, P, card.assignee)
                    }
                }
            }
            if (mounted.has('cards')) {
                for (const card of C.values()) {
                    want.cards.add(String(card.id))
                    add(want.people, P, card.assignee)
                }
            }
            if (mounted.has('boardCards')) {
                for (const board of B.values()) {
                    want.boards.add(String(board.id))
                }
                for (const card of C.values()) {
                    if (typeof card.board === 'string' && B.has(card.board)) {
                        want.cards.add(String(card.id))
                    }
                }
            }
            // The documented exception (as in tests/filing.test.ts): TanStack DB keeps the key loads of the join and of
            // the include for the values that it saw, until it asks for new ones. The rows of those loads (TanStack DB's
            // record, not the client's) are expected too.
            for (const open of openLoads.values()) {
                if (open.generation !== open.owner._sync.getSyncRunGeneration()) {
                    continue
                }
                const into = open.collection === PEOPLE ? want.people : open.collection === CARDS ? want.cards : want.boards
                const from = rows[open.collection] as Map<string, Row>
                for (const row of from.values()) {
                    if (open.values.includes(row[open.field])) {
                        into.add(String(row.id))
                    }
                }
            }
            if (mounted.has('cardBoards')) {
                for (const card of C.values()) {
                    want.cards.add(String(card.id))
                    if (typeof card.board === 'string' && B.has(card.board)) {
                        want.boards.add(card.board)
                        add(want.people, P, B.get(card.board)?.lead)
                    }
                }
            }
            const pickRows = (from: Map<string, Row>, ids: Set<string>) => byId([...ids].map((key) => from.get(key) as Row))
            const expected = { people: pickRows(P, want.people), boards: pickRows(B, want.boards), cards: pickRows(C, want.cards) }
            const actual = {
                people: byId([...people.state.values()].map(plain)),
                boards: byId([...boards.state.values()].map(plain)),
                cards: byId([...cards.state.values()].map(plain)),
            }
            const lines = [...difference('people', actual.people, expected.people), ...difference('boards', actual.boards, expected.boards), ...difference('cards', actual.cards, expected.cards)]
            // A mounted query lives until its unmount, as a query of a mounted component does: TanStack DB's garbage
            // collection (a live query with no subscriber, after its gcTime) must not end it.
            for (const [name, entry] of mounted) {
                if (entry.query.status === 'cleaned-up') {
                    lines.push(`the query ${name} is mounted, but TanStack DB cleaned it up`)
                }
            }
            const included = mounted.get('boardCards')?.shown?.()
            if (included !== undefined) {
                const truthIncluded = [...B.values()].map((board) => [board.id, [...C.values()].filter((card) => card.board === board.id).map((card) => card.id).sort()]).sort()
                if (!isDeepStrictEqual(included, truthIncluded)) {
                    lines.push(`the include shows ${JSON.stringify(included)}, the truth is ${JSON.stringify(truthIncluded)}`)
                }
            }
            const shown = mounted.get('cards')?.shown?.()
            if (shown !== undefined) {
                const truthShown = [...C.values()].map((card) => [card.id, card.assignee, (typeof card.assignee === 'string' ? P.get(card.assignee)?.name : undefined) ?? null]).sort()
                if (!isDeepStrictEqual(shown, truthShown)) {
                    lines.push(`the join shows ${JSON.stringify(shown.map((entry) => (entry as unknown[]).map((part) => (typeof part === 'string' ? nameOf(part) : part))))}, the truth is ${JSON.stringify(truthShown.map((entry) => entry.map((part) => (typeof part === 'string' ? nameOf(part) : part))))}`)
                }
            }
            if (protocolErrors.length > 0) {
                lines.push(`protocol errors: ${protocolErrors.join('; ')}`)
            }
            if (lines.length > 0) {
                fail(`at ${label} (mounted: ${[...mounted.keys()].join(', ') || 'none'}):\n  ${lines.join('\n  ')}`)
            }
        }

        // Bob's rows at the start: four people (one private), two boards, four cards.
        const start: WriteOp[] = []
        const insert = (collection: string, row: Row) => {
            table(collection).set(String(row.id), row)
            start.push({ op: 'insert', collection, row })
        }
        for (let index = 0; index < 4; index += 1) {
            insert(PEOPLE, { id: id(`p${index}`), run: tag, private: index === 3, owner: BOB, name: `person ${index}` })
        }
        for (let index = 0; index < 2; index += 1) {
            insert(BOARDS, { id: id(`b${index}`), run: tag, private: false, owner: BOB, title: `board ${index}`, lead: linkOf(PEOPLE) })
        }
        for (let index = 0; index < 4; index += 1) {
            insert(CARDS, { id: id(`c${index}`), run: tag, private: index === 3, owner: BOB, title: `card ${index}`, board: linkOf(BOARDS), assignee: linkOf(PEOPLE) })
        }
        await write(start, 'start: p0..p3, b0..b1, c0..c3')

        const pools: Record<string, string[]> = {
            [PEOPLE]: ['p0', 'p1', 'p2', 'p3', 'p4'].map(id),
            [BOARDS]: ['b0', 'b1', 'b2'].map(id),
            [CARDS]: ['c0', 'c1', 'c2', 'c3', 'c4', 'c5'].map(id),
        }
        const aliceCards = ['a0', 'a1', 'a2'].map(id)
        const restartAt = seed % 4 === 1 ? 5 + Math.floor(pick() * 20) : -1
        let drops = 0

        const bobRows = (collection: string) => existing(collection, (row) => row.owner === BOB)

        // One random write of Bob.
        async function bobStep() {
            const roll = pick()
            if (roll < 0.25) {
                // A link change: an assignee of a card or the lead of a board; now and then changed and changed back.
                const card = pickOf(bobRows(CARDS))
                if (card === undefined) return
                const before = typeof card.assignee === 'string' ? card.assignee : null
                const next = linkOf(PEOPLE)
                if (next === before) return
                card.assignee = next
                coverage.linkChange += 1
                if (await write([{ op: 'update', collection: CARDS, id: String(card.id), set: { assignee: next } }], `bob: ${nameOf(String(card.id))}.assignee = ${next === null ? 'null' : nameOf(next)}`)) {
                    if (pick() < 0.35) {
                        card.assignee = before
                        await write([{ op: 'update', collection: CARDS, id: String(card.id), set: { assignee: before } }], `bob: ${nameOf(String(card.id))}.assignee back to ${before === null ? 'null' : nameOf(before)}`)
                    }
                }
            } else if (roll < 0.35) {
                const board = pickOf(bobRows(BOARDS))
                if (board === undefined) return
                const next = linkOf(PEOPLE)
                if (next === (board.lead ?? null)) return
                board.lead = next
                coverage.linkChange += 1
                await write([{ op: 'update', collection: BOARDS, id: String(board.id), set: { lead: next } }], `bob: ${nameOf(String(board.id))}.lead = ${next === null ? 'null' : nameOf(next)}`)
            } else if (roll < 0.5) {
                // A card moves to another board.
                const card = pickOf(bobRows(CARDS))
                if (card === undefined) return
                const next = linkOf(BOARDS)
                if (next === (card.board ?? null)) return
                card.board = next
                coverage.childMove += 1
                await write([{ op: 'update', collection: CARDS, id: String(card.id), set: { board: next } }], `bob: ${nameOf(String(card.id))}.board = ${next === null ? 'null' : nameOf(next)}`)
            } else if (roll < 0.65) {
                // An insert, also of an id that was deleted.
                const collection = pickOf([PEOPLE, BOARDS, CARDS]) as string
                const free = (pools[collection] ?? []).filter((candidate) => !table(collection).has(candidate))
                const rowId = pickOf(free)
                if (rowId === undefined) return
                if (deleted.has(rowId)) coverage.reinsert += 1
                const base = { id: rowId, run: tag, private: pick() < 0.2, owner: BOB }
                const row: Row =
                    collection === PEOPLE
                        ? { ...base, name: `person ${steps.length}` }
                        : collection === BOARDS
                          ? { ...base, title: `board ${steps.length}`, lead: linkOf(PEOPLE) }
                          : { ...base, title: `card ${steps.length}`, board: linkOf(BOARDS), assignee: linkOf(PEOPLE) }
                table(collection).set(rowId, row)
                await write([{ op: 'insert', collection, row }], `bob: insert ${nameOf(rowId)} ${JSON.stringify({ ...row, id: undefined, run: undefined, owner: undefined, lead: row.lead === undefined || row.lead === null ? row.lead : nameOf(String(row.lead)), board: row.board === undefined || row.board === null ? row.board : nameOf(String(row.board)), assignee: row.assignee === undefined || row.assignee === null ? row.assignee : nameOf(String(row.assignee)) })}`)
            } else if (roll < 0.77) {
                // A delete of a root (a board, with its cards) or of a related row.
                const collection = pickOf([PEOPLE, BOARDS, CARDS]) as string
                const row = pickOf(bobRows(collection))
                if (row === undefined) return
                coverage[collection === BOARDS ? 'rootDelete' : 'relatedDelete'] += 1
                removeFromModel(collection, String(row.id))
                await write([{ op: 'delete', collection, id: String(row.id) }], `bob: delete ${nameOf(String(row.id))}`)
            } else if (roll < 0.9) {
                // A row becomes private (Alice cannot read it now) or public.
                const collection = pickOf([PEOPLE, BOARDS, CARDS]) as string
                const row = pickOf(bobRows(collection))
                if (row === undefined) return
                const next = row.private !== true
                coverage[next ? 'unreadable' : 'readableAgain'] += 1
                row.private = next
                await write([{ op: 'update', collection, id: String(row.id), set: { private: next } }], `bob: ${nameOf(String(row.id))}.private = ${next}`)
            } else {
                const collection = pickOf([PEOPLE, BOARDS, CARDS]) as string
                const row = pickOf(bobRows(collection))
                if (row === undefined) return
                const set: Row = collection === PEOPLE ? { name: `name ${steps.length}` } : { title: `title ${steps.length}` }
                Object.assign(row, set)
                await write([{ op: 'update', collection, id: String(row.id), set }], `bob: rename ${nameOf(String(row.id))}`)
            }
        }

        // The socket drops as a lost network does: the frames that wait in the gate are lost (a `writeResult` among them is
        // an answer that the server gave and the client never gets: it sends the write again, and the server gives the
        // stored answer).
        function dropSocket(what: string) {
            if (gate.held().some((held) => held.frame.t === 'writeResult')) {
                coverage.answerLostByDrop += 1
            }
            steps.push(what)
            vi.useFakeTimers({ toFake: ['setTimeout'] })
            try {
                gate.drop()
                // The back-off timer of the reconnect (its delay grows with each failed attempt).
                vi.runOnlyPendingTimers()
            } finally {
                vi.useRealTimers()
            }
        }

        // Alice's ids that she deleted (for `aliceReinsert`), and her inserts that wait for their answer.
        const aliceDeleted = new Set<string>()
        const pendingInserts = new Set<string>()

        // One mutation of Alice on her own cards, through the collection (optimistic, then persisted). Now and then the
        // assignee of a card changes, changes back and changes again in three ticks: the join of `cards` asks for the
        // value, lets it go and asks for it again, while the answer of the first ask can still wait in the gate.
        // A step of Alice: one mutation; for some steps a second one with both writes on the wire at once; for some, a
        // drop while the answer of her write waits in the gate; for some, the history of seed 494 (`cascadeThenReinsert`).
        async function aliceStep() {
            if (!mounted.has('cards') && !mounted.has('cardBoards') && !mounted.has('boardCards')) return
            const pair = pick() < 0.25
            const loseAnswer = pick() < 0.15
            if (pick() < 0.12) {
                await cascadeThenReinsert()
                return
            }
            await aliceMutation()
            if (pair) {
                await aliceMutation()
                await quiet(2)
            }
            if (loseAnswer) {
                await quiet()
                if (gate.held().some((held) => held.frame.t === 'writeResult')) {
                    dropSocket("the socket drops (an answer of Alice's write waits)")
                }
            }
        }

        // The history of seed 494 (task-10-report.md, fix round 2): the socket is down; Bob deletes the board of a card
        // of Alice (the card goes with it); Alice, who has not seen it, deletes the card (the server refuses it: the row
        // is gone) and inserts the same id again while that delete waits for its answer.
        async function cascadeThenReinsert() {
            const rowId = pickOf(aliceCards.filter((candidate) => typeof table(CARDS).get(candidate)?.board === 'string'))
            if (rowId === undefined || !cards.has(rowId)) return
            const board = String(table(CARDS).get(rowId)?.board)
            dropSocket('the socket drops')
            removeFromModel(BOARDS, board)
            coverage.rootDelete += 1
            await write([{ op: 'delete', collection: BOARDS, id: board }], `bob: delete ${nameOf(board)} (with ${nameOf(rowId)})`)
            aliceDelete(rowId)
            aliceInsert(rowId)
        }

        function aliceDelete(rowId: string) {
            removeFromModel(CARDS, rowId)
            aliceDeleted.add(rowId)
            const what = `alice: delete ${nameOf(rowId)}`
            coverage.mutations += 1
            steps.push(what)
            track(cards.delete(rowId).when('settled'), what, () => {
                steps.push(`  (refused: ${what})`)
                if (pendingInserts.has(rowId)) {
                    coverage.refusedDeleteWithPendingInsert += 1
                }
            })
        }

        function aliceInsert(rowId: string) {
            const row = { id: rowId, run: tag, private: false, owner: ALICE, title: `alice ${steps.length}`, board: linkOf(BOARDS, (candidate) => readable(candidate)), assignee: linkOf(PEOPLE, (candidate) => readable(candidate)) }
            const what = `alice: insert ${nameOf(rowId)} on ${row.board === null ? 'no board' : nameOf(row.board)} for ${row.assignee === null ? 'nobody' : nameOf(row.assignee)}`
            try {
                // TanStack DB refuses at once an insert of an id that its synced state still holds (Alice's delete of
                // that id waits for the server): not a mutation that the app can make now.
                const transaction = cards.insert(row)
                table(CARDS).set(rowId, row)
                if (aliceDeleted.has(rowId)) {
                    coverage.aliceReinsert += 1
                }
                pendingInserts.add(rowId)
                coverage.mutations += 1
                steps.push(what)
                track(
                    transaction.when('settled').finally(() => pendingInserts.delete(rowId)),
                    what,
                    () => steps.push(`  (refused: ${what})`)
                )
            } catch (error) {
                steps.push(`${what}: refused at once (${error instanceof Error ? error.name : String(error)})`)
            }
        }

        async function aliceMutation() {
            // Alice's cards in the model. A card that her store does not hold now (no mounted query holds it) cannot be
            // changed through the collection: that step is left out after its choices are made, so the random numbers
            // that a step takes do not depend on the store.
            const mine = aliceCards.filter((candidate) => table(CARDS).has(candidate))
            const roll = pick()
            const inStore = (rowId: string, what: string) => {
                if (cards.has(rowId)) {
                    return true
                }
                steps.push(`${what}: left out (not in Alice's store)`)
                return false
            }
            const visibleLink = (collection: string) => linkOf(collection, (row) => readable(row))
            const settleOf = (transaction: { when(state: 'settled'): Promise<unknown> }, what: string) => {
                coverage.mutations += 1
                steps.push(what)
                // A mutation that the server refuses (a board that Bob deleted meanwhile) rolls back: not a failure.
                track(transaction.when('settled'), what, () => steps.push(`  (refused: ${what})`))
            }
            if (roll < 0.15 && mine.length > 0) {
                const rowId = pickOf(mine) as string
                const modelRow = table(CARDS).get(rowId) as Row
                const before = typeof modelRow.assignee === 'string' ? modelRow.assignee : null
                const next = visibleLink(PEOPLE)
                if (next === before) return
                for (const value of [next, before, next]) {
                    if (!inStore(rowId, `alice: ${nameOf(rowId)}.assignee = ${value === null ? 'null' : nameOf(value)}`)) return
                    modelRow.assignee = value
                    coverage.linkChange += 1
                    settleOf(
                        cards.update(rowId, (draft) => {
                            draft.assignee = value
                        }),
                        `alice: ${nameOf(rowId)}.assignee = ${value === null ? 'null' : nameOf(value)}`
                    )
                    await macrotask()
                }
            } else if (roll < 0.4 || mine.length === 0) {
                const rowId = pickOf(aliceCards.filter((candidate) => !table(CARDS).has(candidate)))
                if (rowId === undefined) return
                aliceInsert(rowId)
            } else if (roll < 0.85) {
                const rowId = pickOf(mine) as string
                const modelRow = table(CARDS).get(rowId) as Row
                if (pick() < 0.5) {
                    const next = visibleLink(PEOPLE)
                    if (!inStore(rowId, `alice: ${nameOf(rowId)}.assignee = ${next === null ? 'null' : nameOf(next)}`)) return
                    modelRow.assignee = next
                    coverage.linkChange += 1
                    settleOf(
                        cards.update(rowId, (draft) => {
                            draft.assignee = next
                        }),
                        `alice: ${nameOf(rowId)}.assignee = ${next === null ? 'null' : nameOf(next)}`
                    )
                } else {
                    const next = visibleLink(BOARDS)
                    if (!inStore(rowId, `alice: ${nameOf(rowId)}.board = ${next === null ? 'null' : nameOf(next)}`)) return
                    modelRow.board = next
                    coverage.childMove += 1
                    settleOf(
                        cards.update(rowId, (draft) => {
                            draft.board = next
                        }),
                        `alice: ${nameOf(rowId)}.board = ${next === null ? 'null' : nameOf(next)}`
                    )
                }
            } else {
                const rowId = pickOf(mine) as string
                if (!inStore(rowId, `alice: delete ${nameOf(rowId)}`)) return
                aliceDelete(rowId)
            }
        }

        mount(pickOf(QUERY_NAMES) as QueryName)
        steps.push(`mount ${[...mounted.keys()].join(', ')}`)
        for (let step = 0; step < STEPS; step += 1) {
            const roll = pick()
            // Every decision of the step (what to drop, the frames held at an unmount) reads a complete held list.
            await quiet()
            if (step === restartAt) {
                steps.push('the server restarts')
                forgetSession = true
                await server.restart()
                writer.close()
                writerGate = new FrameGate({ pass: () => true })
                writer = connect({ url: server.wsUrl, userId: BOB, webSocketFactory: writerGate.factory })
            } else if (roll < 0.45) {
                await bobStep()
            } else if (roll < 0.55) {
                await aliceStep()
            } else if (roll < 0.7) {
                const name = pickOf(QUERY_NAMES) as QueryName
                if (arming && armPick() < 0.3) {
                    arm(name, mounted.has(name) ? 'unmount' : 'mount')
                } else if (mounted.has(name)) {
                    steps.push(`unmount ${name} (${gate.held().length} frames held)`)
                    unmount(name)
                } else {
                    steps.push(`mount ${name}`)
                    mount(name)
                }
            } else if (roll < 0.75 && drops < 2) {
                drops += 1
                dropSocket('the socket drops')
            }
            // Some of the frames that wait reach the client now; the others wait for a later step. The count is chosen
            // when the held list is complete (`quiet`), so it is the same in every run of the seed.
            await quiet()
            const count = pick() < 0.4 ? 0 : Math.floor(pick() * (gate.held().length + 1))
            if (count > 0) {
                steps.push(`  release ${count} of ${gate.held().length}: ${gate.held().slice(0, count).map((held) => String(held.frame.t)).join(' ')}`)
                releasing = true
                try {
                    release(count)
                } finally {
                    releasing = false
                }
                // A `writeResult` now with the client, while the `commit` of its commit still waits in the gate.
                const waiting = new Set(gate.held().filter((held) => held.frame.t === 'commit').map((held) => `${held.socket}|${String(held.frame.seq)}`))
                const early = gate.delivered.filter((held) => held.frame.t === 'writeResult' && typeof held.frame.seq === 'number' && waiting.has(`${held.socket}|${String(held.frame.seq)}`))
                if (early.length > 0) {
                    coverage.writeResultBeforeChange += 1
                }
            }
            await macrotask()
            if (pick() < 0.08) {
                await check(`step ${step}`)
            }
        }
        for (const subscription of armed) {
            subscription.unsubscribe()
        }
        armed.clear()
        await check('the end')
        for (const name of [...mounted.keys()]) {
            unmount(name)
        }
        steps.push('unmount all')
        await check('after every query ended')
        endOfHistory()

        // After every query ended, on the socket that is open: every `sub` has its `unsub` (or the server refused it),
        // and every value that a key subscription added was removed, or its subscription ended. A `keys` remove that
        // is never sent leaves no row behind to show it, so the frames are read.
        // Also on every socket whose `ready` was not resumed (spec section 12): a `sub` or `keys` with `since` carries a
        // number at or above that `ready`'s `seq` (the client got it on this connection, from a frame with
        // `expanded`); a lower number is from the old session, and the server would not take it as a claim.
        function endOfHistory() {
            const socket = Math.max(...gate.sent.map((held) => held.socket))
            const sent = gate.sent.filter((held) => held.socket === socket).map((held) => held.frame)
            const refused = new Set(gate.delivered.filter((held) => held.socket === socket && held.frame.t === 'error' && typeof held.frame.id === 'string').map((held) => String(held.frame.id)))
            const ended = new Set(sent.filter((frame) => frame.t === 'unsub').map((frame) => String(frame.id)))
            const open = sent.filter((frame) => frame.t === 'sub' && !ended.has(String(frame.id)) && !refused.has(String(frame.id))).map((frame) => String(frame.id))
            const values = new Map<string, Set<string>>()
            for (const frame of sent) {
                if (frame.t === 'sub' && typeof frame.keys === 'object' && frame.keys !== null && 'values' in frame.keys && Array.isArray(frame.keys.values)) {
                    values.set(String(frame.id), new Set(frame.keys.values.map(String)))
                }
                if (frame.t === 'keys') {
                    const set = values.get(String(frame.sub)) ?? new Set<string>()
                    for (const value of (frame.add as string[] | undefined) ?? []) set.add(value)
                    for (const value of (frame.remove as string[] | undefined) ?? []) set.delete(value)
                    values.set(String(frame.sub), set)
                }
            }
            const kept = [...values.entries()].filter(([wireId, set]) => set.size > 0 && !ended.has(wireId) && !refused.has(wireId)).map(([wireId, set]) => `${wireId}: ${[...set].map(nameOf).join(' ')}`)
            const lines: string[] = []
            if (open.length > 0) lines.push(`subscriptions with no unsub: ${open.join(', ')}`)
            if (kept.length > 0) lines.push(`key values never removed: ${kept.join('; ')}`)
            if (gate.waiting() > 0) lines.push(`${gate.waiting()} waits on held frames are still registered in the gate`)
            // No internal record of the client holds anything.
            // Also no frame waits in the send queue and no timer of the connection is armed (fix pass 2, F9).
            const records = { ...registryOf(alice).filing.leftovers(), ...sendStateOf(alice), written: writtenSizeOf(people) + writtenSizeOf(boards) + writtenSizeOf(cards) }
            const full = Object.entries(records).filter(([, size]) => size > 0)
            if (full.length > 0) lines.push(`internal records that are not empty: ${full.map(([name, size]) => `${name} ${size}`).join(', ')}`)
            for (const ready of gate.delivered.filter((held) => held.frame.t === 'ready' && held.frame.resumed === false)) {
                const after = gate.sent.filter((held) => held.socket === ready.socket && (held.frame.t === 'sub' || held.frame.t === 'keys') && typeof held.frame.since === 'number')
                const low = after.filter((held) => Number(held.frame.since) < Number(ready.frame.seq))
                if (low.length > 0) {
                    lines.push(`after a ready that is not resumed (socket ${ready.socket}, seq ${String(ready.frame.seq)}): since below it in ${low.map((held) => JSON.stringify(held.frame).slice(0, 160)).join('; ')}`)
                }
            }
            if (lines.length > 0) {
                fail(`at the end of the history:\n  ${lines.join('\n  ')}`)
            }
        }

        // Coverage from the frames: resumed and not resumed reconnects, a nested path (a key subscription with its own
        // paths), a value added, removed and added again before the answer of its first add, a prefetched value that
        // went with `since` and got a delta.
        const pendingAdds = new Map<string, number>()
        const removedPending = new Set<string>()
        const sinceKeys = new Set<string>()
        for (const { direction, held } of gate.log) {
            const frame = held.frame
            if (direction === 'sent' && frame.t === 'sub' && frame.keys !== undefined && Array.isArray(frame.expand) && frame.expand.length > 0) {
                coverage.nestedPath += 1
            }
            if (direction === 'sent' && frame.t === 'keys') {
                const sub = `${held.socket}|${String(frame.sub)}`
                for (const value of (frame.remove as string[] | undefined) ?? []) {
                    if (pendingAdds.has(`${sub}|${value}`)) {
                        removedPending.add(`${sub}|${value}`)
                    }
                }
                for (const value of (frame.add as string[] | undefined) ?? []) {
                    const key = `${sub}|${value}`
                    if (removedPending.has(key)) {
                        coverage.readdBeforeAnswer += 1
                        removedPending.delete(key)
                    }
                    pendingAdds.set(key, Number(frame.n))
                }
                if (frame.since !== undefined) {
                    sinceKeys.add(`${sub}|${String(frame.n)}`)
                }
            }
            if (direction === 'delivered' && frame.t === 'keyed') {
                const sub = `${held.socket}|${String(frame.sub)}`
                for (const value of (frame.values as string[] | undefined) ?? []) {
                    if (pendingAdds.get(`${sub}|${value}`) === Number(frame.n)) {
                        pendingAdds.delete(`${sub}|${value}`)
                        removedPending.delete(`${sub}|${value}`)
                    }
                }
                if (frame.full === false && sinceKeys.has(`${sub}|${String(frame.n)}`)) {
                    coverage.sinceDelta += 1
                }
            }
        }
        const history = [...steps.map((step) => step.replaceAll(tag, '')), ...normalized(gate.log, tag)]
        alice.close()
        writer.close()
        return { failures, coverage, history, steps: steps.map((step) => step.replaceAll(tag, '')) }
    }

    const only = process.env.FERROBASE_KEYS_SEED
    // FERROBASE_KEYS_SEEDS=<count> runs that many seeds (a longer search); the coverage is asserted on any full list.
    // FERROBASE_KEYS_FROM=<first> starts that list at another seed.
    const count = process.env.FERROBASE_KEYS_SEEDS
    const from = Number(process.env.FERROBASE_KEYS_FROM ?? '1')
    const seeds = only !== undefined ? [Number(only)] : count !== undefined ? Array.from({ length: Number(count) }, (_, index) => index + from) : SEEDS

    async function property(mode: Mode) {
        const total = newCoverage()
        const failures: string[] = []
        for (const seed of seeds) {
            const outcome = await run(seed, mode, null)
            failures.push(...outcome.failures)
            for (const [name, count] of Object.entries(outcome.coverage)) {
                total[name as keyof Coverage] += count
            }
        }
        // The counts go to the output, for the report.
        console.info(`keys property, ${mode}, ${seeds.length} seeds: ${JSON.stringify(total)}`)
        if (failures.length > 0) {
            console.info(`keys property, ${mode}: failing seeds ${failures.map((failure) => failure.match(/^seed (\d+)/)?.[1]).join(', ')}`)
            for (const failure of failures) {
                console.info(failure)
            }
        }
        // The first failure in full, then the list.
        expect(failures[0]).toBeUndefined()
        expect(failures).toEqual([])
        if (only === undefined) {
            expect(CASES.filter((name) => total[name] === 0)).toEqual([])
        }
        return total
    }

    // The cases that each mode must reach in its seeds.
    const CASES: (keyof Coverage)[] = ['linkChange', 'childMove', 'unmountWhileHeld', 'unmountInCallback', 'mountInCallback', 'readdBeforeAnswer', 'resumed', 'notResumed', 'trueNotResumed', 'includeMounts', 'unloads', 'writeResultBeforeChange', 'twoWritesInFlight', 'answerLostByDrop', 'aliceReinsert', 'refusedDeleteWithPendingInsert', 'nestedPath', 'unreadable', 'readableAgain', 'rootDelete', 'relatedDelete', 'reinsert', 'mutations', 'checks']

    it(
        'normal: the stores equal a fresh read of the mounted queries at every settled point; the prefetch ran, and a prefetched value went with since and got a delta',
        async () => {
            const total = await property('normal')
            expect(total.prefetchFrames).toBeGreaterThan(0)
            expect(total.changePrefetchFrames).toBeGreaterThan(0)
            if (only === undefined) {
                expect(total.sinceDelta).toBeGreaterThan(0)
            }
        },
        RUN_TIMEOUT_MS
    )

    it(
        'prefetch off (no expanded in any frame): the same oracle holds',
        async () => {
            const total = await property('prefetch off')
            expect(total.prefetchFrames).toBe(0)
        },
        RUN_TIMEOUT_MS
    )

    it(
        'no change prefetch (no expanded in change frames): the same oracle holds',
        async () => {
            const total = await property('no change prefetch')
            expect(total.changePrefetchFrames).toBe(0)
            expect(total.prefetchFrames).toBeGreaterThan(0)
        },
        RUN_TIMEOUT_MS
    )

    // The boards that a history deletes and then inserts again with a drop of the socket between the two.
    function deletedAndInsertedAcrossADrop(steps: readonly string[]): string[] {
        const found: string[] = []
        const deleted = new Map<string, boolean>()
        for (const step of steps) {
            if (step.startsWith('the socket drops')) {
                for (const board of deleted.keys()) deleted.set(board, true)
            }
            const gone = /^bob: delete (b\d+)\b/.exec(step)?.[1]
            const back = /^bob: insert (b\d+) /.exec(step)?.[1]
            if (gone !== undefined) deleted.set(gone, false)
            if (back !== undefined && deleted.get(back) === true) found.push(back)
        }
        return found
    }

    // The steps of seed 245 as they failed on CI (.superpowers/sdd/2026-12-04-key-subscriptions/final-ci4-fail.txt,
    // with the tag left out), then the end of the history.
    const SEED_245_STEPS = [
        'start: p0..p3, b0..b1, c0..c3',
        'mount cards',
        '  release 2 of 2: ready commit',
        'bob: c3.assignee = p3',
        '  release 1 of 2: snapshot',
        'bob: insert b2 {"private":false,"title":"board 5","lead":"p0"}',
        '  release 3 of 3: commit snapshot commit',
        'bob: c1.assignee = null',
        'the socket drops',
        '  release 1 of 1: ready',
        'bob: c1.assignee = p3',
        'mount boards',
        'alice: insert a0 on b0 for p0',
        "the socket drops (an answer of Alice's write waits)",
        'the server restarts',
        '  release 2 of 2: ready close',
        'bob: rename p1',
        '  release 2 of 2: ready commit',
        'bob: c1.assignee = p2',
        'bob: insert p4 {"private":false,"name":"person 19"}',
        'bob: c3.board = null',
        '  release 5 of 5: change change commit commit commit',
        'bob: p1.private = true',
        '  release 2 of 2: change commit',
        'bob: b1.lead = p0',
        '  release 2 of 2: change commit',
        'the socket drops',
        'alice: insert a1 on no board for nobody',
        'bob: insert c5 {"private":false,"title":"card 28","board":"b1","assignee":"p4"}',
        'bob: rename c1',
        '  release 2 of 3: ready commit',
        'bob: c3.assignee = p2',
        '  release 8 of 9: commit delta delta delta delta writeResult change commit',
        'bob: insert c4 {"private":false,"title":"card 33","board":"b2","assignee":null}',
        '  release 5 of 5: commit keyed change change commit',
        'bob: c5.assignee = p2',
        '  release 2 of 3: change change',
        'bob: rename c4',
        'bob: rename c3',
        'bob: c2.board = b2',
        '  release 4 of 7: change change commit commit',
        '  release 1 of 3: change',
        'bob: p1.private = false',
        'bob: c3.assignee = p1',
        '  release 1 of 5: change',
        'bob: b0.lead = p0',
        '  release 4 of 6: commit change commit commit',
        '  release 1 of 2: change',
        'unmount all',
    ]

    // Seeds that failed in the search, kept as named cases.
    describe('regressions', () => {
        it(
            'seed 143, normal: a board deleted and inserted again while the socket is down (a server defect, fixed in 1199318: the new row started at _version 1, below the version that the client held)',
            async () => {
                const outcome = await run(143, 'normal', null, 'R', undefined, false)
                expect(outcome.failures[0]).toBeUndefined()
                expect(deletedAndInsertedAcrossADrop(outcome.steps)).toEqual(['b0'])
            },
            RUN_TIMEOUT_MS
        )

        // Seed 245 failed once on CI (the ARM runner): at the end the join showed no row, and the card that only the
        // join's own load held was gone. The history was the same as in a local run; only the time was longer. The
        // mounted queries had no subscriber, so TanStack DB cleaned the join up when its gcTime (5000 ms by default for
        // a live query) passed during the seed. Here the gcTime is 1 ms, so every mounted query is past its gcTime at
        // every check.
        it('seed 245, normal, with a gcTime of 1 ms for each mounted query: a mounted query lives until its unmount', async () => {
            const outcome = await run(245, 'normal', null, 'G', 1, false)
            expect(outcome.failures[0]).toBeUndefined()
            expect(outcome.steps).toEqual(SEED_245_STEPS)
        }, RUN_TIMEOUT_MS)

        // The minimized sequence of seed 143. Before 1199318 the resumed delta of the board subscription carried the new
        // row at _version 1 and no delete; the client held the old row at _version 2 and kept it (the higher version
        // wins). The new row must start above the last version of its id (the tombstone).
        it('an id deleted and inserted again while the socket is down: the resumed delta gives the new row above the version that the client holds', async () => {
            const tag = 'M143'
            const boardId = testId('M143board')
            // The frames of the first socket pass; the frames of the next socket wait in the gate.
            const gate = new FrameGate({ pass: (_frame, socket) => socket === 0 })
            const alice = connect({ url: server.wsUrl, userId: ALICE, webSocketFactory: gate.factory, random: () => 0.5, pingAfterMs: 1e9 })
            const boards = createFerrobaseCollection({ connection: alice, package: 'keyprop', collection: schema.boards })
            const writer = connect({ url: server.wsUrl, userId: BOB })
            try {
                await writer.write([{ op: 'insert', collection: BOARDS, row: { id: boardId, run: tag, private: false, owner: BOB, title: 'first', lead: null } }])
                await writer.write([{ op: 'update', collection: BOARDS, id: boardId, set: { title: 'second' } }])
                const query = mounted(createLiveQueryCollection((q) => q.from({ board: boards }).where(({ board }) => eq(board.run, tag))))
                await query.preload()
                expect(plain(boards.get(boardId) as object)).toMatchObject({ _version: 2, title: 'second' })

                vi.useFakeTimers({ toFake: ['setTimeout'] })
                try {
                    gate.drop()
                    vi.runOnlyPendingTimers()
                } finally {
                    vi.useRealTimers()
                }
                // The `ready` of the next socket waits in the gate: the writes come before the resumed `sub`.
                await gate.next((frame) => frame.t === 'ready')
                await writer.write([{ op: 'delete', collection: BOARDS, id: boardId }])
                await writer.write([{ op: 'insert', collection: BOARDS, row: { id: boardId, run: tag, private: false, owner: BOB, title: 'third', lead: null } }])
                gate.releaseAll()
                const answer = await gate.next((frame) => frame.t === 'delta' || frame.t === 'snapshot')
                gate.releaseAll()

                expect(answer.frame).toMatchObject({ t: 'delta', deletes: [] })
                const given = (answer.frame.rows as Row[]).find((row) => row.id === boardId)
                expect(Number(given?._version)).toBeGreaterThan(2)
                expect(plain(boards.get(boardId) as object)).toMatchObject({ title: 'third' })
                await query.cleanup()
            } finally {
                alice.close()
                writer.close()
            }
        })

        // The history of seed 494 in "no change prefetch" mode of the first version of this test (task-10-report.md,
        // fix round 2), as frames: the socket is down; Bob deletes a board, and its cascade deletes Alice's card; Alice,
        // who has not seen it, deletes the card (the server refuses: the row is gone) and inserts the same id again while
        // that delete waits for its answer. On the next socket the gate gives each frame of the server in order, and the
        // test checks that both `writeResult` frames come before the frames of the insert's commit.
        it('a card cascade-deleted while the socket is down, deleted by Alice (refused) and inserted again before that answer: the stores equal the truth', async () => {
            const tag = 'M494'
            const boardId = testId('M494board')
            const cardId = testId('M494card')
            const gate = new FrameGate({ pass: (_frame, socket) => socket === 0 })
            const alice = connect({ url: server.wsUrl, userId: ALICE, webSocketFactory: gate.factory, random: () => 0.5, pingAfterMs: 1e9 })
            const cards = createFerrobaseCollection({ connection: alice, package: 'keyprop', collection: schema.cards })
            const writer = connect({ url: server.wsUrl, userId: BOB })
            const reader = connect({ url: server.wsUrl, userId: ALICE })
            try {
                await writer.write([{ op: 'insert', collection: BOARDS, row: { id: boardId, run: tag, private: false, owner: BOB, title: 'board', lead: null } }])
                const query = mounted(createLiveQueryCollection((q) => q.from({ card: cards }).where(({ card }) => eq(card.run, tag))))
                await query.preload()
                await cards.insert({ id: cardId, run: tag, private: false, owner: ALICE, title: 'first', board: boardId, assignee: null }).when('settled')
                expect(plain(cards.get(cardId) as object)).toMatchObject({ title: 'first', board: boardId })

                vi.useFakeTimers({ toFake: ['setTimeout'] })
                try {
                    gate.drop()
                    vi.runOnlyPendingTimers()
                } finally {
                    vi.useRealTimers()
                }
                await gate.next((frame) => frame.t === 'ready')
                // The board goes, and the card with it (`onDelete: 'cascade'`).
                await writer.write([{ op: 'delete', collection: BOARDS, id: boardId }])
                const removed = cards.delete(cardId)
                const inserted = cards.insert({ id: cardId, run: tag, private: false, owner: ALICE, title: 'again', board: null, assignee: null })
                const outcomes = Promise.all([removed.when('settled').then(() => 'persisted', () => 'refused'), inserted.when('settled').then(() => 'persisted', () => 'refused')])

                // The gate gives the frames of the next socket one at a time, in the order of the server: the `ready`,
                // the answer of the `sub` that the client sends again, then both writes (the client sends a write that
                // waited only after that answer), their `writeResult` frames, and the frames of the insert's commit.
                let settled = false
                void outcomes.then(() => {
                    settled = true
                })
                const insertCommitted = () => {
                    const seq = gate.delivered.find((held) => held.socket === 1 && held.frame.t === 'writeResult' && held.frame.ok === true)?.frame.seq
                    return seq !== undefined && gate.delivered.some((held) => held.socket === 1 && held.frame.t === 'commit' && Number(held.frame.seq) >= Number(seq))
                }
                while (!settled || !insertCommitted()) {
                    if (gate.held().length === 0) {
                        await Promise.race([gate.next(), outcomes])
                        continue
                    }
                    gate.releaseNext()
                    await macrotaskOf()
                }
                const order = gate.delivered.filter((held) => held.socket === 1).map((held) => `${String(held.frame.t)}${held.frame.t === 'writeResult' ? `:${String(held.frame.ok)}` : ''}`)
                // The refused delete is answered first, then the insert, and its commit's frames come after both answers.
                expect(order.indexOf('writeResult:false')).toBeGreaterThanOrEqual(0)
                expect(order.indexOf('writeResult:false')).toBeLessThan(order.indexOf('writeResult:true'))
                expect(order.indexOf('writeResult:true')).toBeLessThan(order.lastIndexOf('commit'))
                expect(await outcomes).toEqual(['refused', 'persisted'])

                // The truth: a fresh read of the run's cards.
                const truth = await new Promise<Row[]>((resolve, reject) => {
                    const end = reader.subscribe(CARDS, { where: { eq: [{ field: 'run' }, { value: tag }] } }, {
                        onSnapshot: (rows) => {
                            end()
                            resolve(rows)
                        },
                        onDelta: () => {},
                        onInsert: () => {},
                        onUpdate: () => {},
                        onDelete: () => {},
                        onError: reject,
                    })
                })
                expect(truth.map((row) => [row.id, row.title, row.board])).toEqual([[cardId, 'again', null]])
                expect(query.toArray.map((row) => [row.id, row.title, row.board, row._version])).toEqual(truth.map((row) => [row.id, row.title, row.board, row._version]))
                await query.cleanup()
            } finally {
                alice.close()
                writer.close()
                reader.close()
            }
        })
    })

    // One seed gives one history: two runs of a seed (with ids of their own) send and get the same frames in the same
    // order and run the oracle at the same settled points. A seed is only a number: when the draws of the test change,
    // the history of a seed changes too. Seeds 1, 13 and 69 restart the server (`seed % 4 === 1`). The history in which
    // seed 494 failed once (an earlier version of this test) is not the history of seed 494 here: it is the named
    // regression "a card cascade-deleted while the socket is down ..." above.
    // Two runs on one machine take about the same time, so a part of the history that only the clock decides would be
    // the same in both, and this test would not see it (seed 245 failed on a slow CI runner for that reason: TanStack DB
    // cleaned up a mounted query when its gcTime passed). The client's own timers are not such a part: `settle` fails
    // when one is armed. TanStack DB's garbage collection of a live query is: so the second run gives each mounted query
    // a gcTime of 1 ms, as if each check came long after the mount. The two histories must still be the same.
    it(
        'one seed gives one history: two runs of a seed have the same steps, the same frames in the same order and the same number of settled checks, also when the gcTime of each mounted query is 1 ms',
        async () => {
            for (const seed of [1, 2, 3, 13, 15, 31, 69, 87, 96, 494]) {
                const first = await run(seed, 'no change prefetch', null, 'D')
                const second = await run(seed, 'no change prefetch', null, 'E', 1)
                expect(first.failures).toEqual([])
                expect(second.failures).toEqual([])
                expect(second.coverage.checks).toBe(first.coverage.checks)
                expect(second.history).toEqual(first.history)
            }
        },
        RUN_TIMEOUT_MS
    )

    describe('the oracle sees defects planted on the wire', () => {
        async function planted(plant: Plant, mode: Mode) {
            const failing: number[] = []
            const failures: string[] = []
            // For each failing seed, its failures in one text: the test asserts the reason in each.
            const bySeed: string[] = []
            const total = newCoverage()
            for (const seed of META_SEEDS) {
                const outcome = await run(seed, mode, plant)
                if (outcome.failures.length > 0) {
                    failing.push(seed)
                    failures.push(...outcome.failures)
                    bySeed.push(outcome.failures.join('\n'))
                }
                for (const [name, count] of Object.entries(outcome.coverage)) {
                    total[name as keyof Coverage] += count
                }
            }
            console.info(`keys property, planted ${plant}: ${failing.length} of ${META_SEEDS.length} seeds fail; first: ${failures[0]?.split('\n').slice(0, 3).join(' | ') ?? 'none'}`)
            return { failing, failures, total, bySeed }
        }

        it(
            'the rows of every keyed frame dropped (prefetch off, so that the keyed frames carry the rows): the oracle fails',
            async () => {
                const { failing, bySeed } = await planted('drop keyed rows', 'prefetch off')
                expect(failing.length).toBeGreaterThan(0)
                // The reason: rows of a live value are missing from the store.
                expect(bySeed.filter((text) => !/: missing /.test(text))).toEqual([])
            },
            RUN_TIMEOUT_MS
        )

        it(
            'every change frame with a delete dropped: the oracle fails',
            async () => {
                const { failing, bySeed } = await planted('drop change delete', 'normal')
                expect(failing.length).toBeGreaterThan(0)
                // The reason: a row that the server deleted stays in the store.
                expect(bySeed.filter((text) => !/ is beyond the truth/.test(text))).toEqual([])
            },
            RUN_TIMEOUT_MS
        )

        it(
            'an older version of a row replayed after the newer one on the same subscription: the client keeps the newer row, and the property holds',
            async () => {
                const { failures, total } = await planted('replay old version', 'normal')
                expect(total.replays).toBeGreaterThan(0)
                expect(failures[0]).toBeUndefined()
            },
            RUN_TIMEOUT_MS
        )
    })
})
