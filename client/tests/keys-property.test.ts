// The property test of key subscriptions (2b spec section 16): the real client against the real server. Each seed is
// one random history of the test package `keyprop` (tests/fixtures/keyprop/schema.ts): boards with a lead and cards,
// cards with a board and an assignee, people. Bob writes through his own connection (inserts, updates, link changes,
// a card that moves to another board, deletes of roots and of related rows with their cascades, an id that is
// inserted again after its delete, a row that becomes private or public); Alice writes her own cards through the
// mutations of her collections. Alice's queries mount and unmount at random, as an app does:
//
// - `boards`: the boards of the run through `fetchRelations('lead', 'cards_via_board', 'cards_via_board.assignee')`;
// - `cards`: the cards of the run, with a left join to their assignee (TanStack DB loads the people lazily);
// - `cardBoards`: the cards of the run through `fetchRelations('board', 'board.lead')` (a nested forward path).
//
// Every frame of the server to Alice waits in the frame gate (tests/frame-gate.ts). After each step the test releases a
// random number of the frames that wait, in order: answers arrive late relative to Alice's own actions. The socket
// drops now and then (a resumed reconnect), and for some seeds the server restarts (a reconnect that is not resumed: the
// server resumes a session across a restart, so the gate gives that `ready` as not resumed, see `forgetSession`).
//
// The oracle, at each settled point: the stores hold exactly the rows that a fresh read gives for the mounted queries:
// the root rows of each mounted query and the related rows reachable from them through its paths, each at its newest
// version, and no other row. The fresh read is a new connection of Alice that subscribes from nothing, with a plain
// `sub` for the rows of the run of each collection; the test follows the paths itself. One documented exception, as in
// tests/filing.test.ts: TanStack DB keeps the lazy loads of the join for the keys of the parent rows that it saw, until
// it asks for new ones, so the people of the join's open loads are expected too (the test records the loads where
// TanStack DB gives them to the client). The join's result must also equal the fresh read.
//
// Settled is an event: Alice got the `commit` (or a `ready`) of the last write, a barrier `sub` that she sends after
// it got its answer (the server answers the frames of a connection in order, so every earlier `sub` and `keys` frame
// has its answer), every frame that waits in the gate is released, no frame went out after the barrier, every load
// and every mutation settled. A `ping` is not a barrier: the server answers it at once, before a pending query.
//
// The property runs three times: with the server's frames as they are, with no `expanded` in any frame ("prefetch
// off"), and with no `expanded` in `change` frames ("no change prefetch"). The same oracle holds in each (spec section
// 10.1). The meta-tests plant defects on the wire and show that the oracle sees them.
//
// To run one seed: FERROBASE_KEYS_SEED=<seed> pnpm exec vitest run tests/keys-property.test.ts. To run more seeds:
// FERROBASE_KEYS_SEEDS=<count>. With FERROBASE_KEYS_DEBUG=1 the test writes each step and each frame to stderr.

import { createLiveQueryCollection, eq } from '@tanstack/db'
import { isDeepStrictEqual } from 'node:util'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { connect, createFerrobaseCollection, type Expr, type Row, type WriteOp } from '../src/index.ts'
import { registryOf } from '../src/registry.ts'
import schema from './fixtures/keyprop/schema.ts'
import { FrameGate } from './frame-gate.ts'
import { nameOf, testId } from './helpers.ts'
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

type Mode = 'normal' | 'prefetch off' | 'no change prefetch'
type Plant = 'drop keyed rows' | 'drop change delete' | 'replay old version'
type QueryName = 'boards' | 'cards' | 'cardBoards'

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
        readdBeforeAnswer: 0,
        resumed: 0,
        notResumed: 0,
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
    async function run(seed: number, mode: Mode, plant: Plant | null, label = ''): Promise<Outcome> {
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
        const gate = new FrameGate()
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
        const lastRows = new Map<string, Row>()
        // The server resumes a session across a restart (the session is a fingerprint of the database, the schema and
        // the user). After a restart the gate gives the next `ready` as not resumed, with another session text: the
        // client takes the path of a new session, and its next `hello` is not resumed on the server either.
        let forgetSession = false
        gate.transform = (frame, socket) => {
            if (frame.t === 'ready' && forgetSession) {
                forgetSession = false
                return { ...frame, resumed: false, session: 'f'.repeat(32) }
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
        // The open lazy loads of the join, as TanStack DB gives them to the client.
        const filing = registryOf(alice).filing
        const load = filing.load.bind(filing)
        const openLoads = new Map<object, { address: string; field: string; values: readonly string[] }>()
        filing.load = (spec, values, signal) => {
            const made = load(spec, values, signal)
            const token = {}
            openLoads.set(token, { address: spec.address, field: spec.field, values })
            return {
                ready: made.ready,
                release: () => {
                    openLoads.delete(token)
                    made.release()
                },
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

        async function write(ops: WriteOp[], what: string) {
            steps.push(what)
            try {
                await writer.write(ops)
            } catch (error) {
                failures.push(`seed ${seed} (${mode}): a write of Bob failed (${what}): ${error instanceof Error ? error.message : String(error)}`)
                return false
            }
            lastWrite = Math.max(lastWrite, ...writeSeqs(writerGate.delivered))
            return true
        }

        // The queries that are mounted, and what each waits for.
        interface Mounted {
            query: { preload(): Promise<void>; cleanup(): Promise<void> }
            settled: boolean
            ended?: boolean
            shown?: () => unknown[]
        }
        const mounted = new Map<QueryName, Mounted>()
        const pending = new Set<Promise<unknown>>()
        const track = (promise: Promise<unknown>, what: string, onError: (error: unknown) => void = (error) => failures.push(`seed ${seed} (${mode}): ${what} failed: ${String(error)}`)) => {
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
                const query = createLiveQueryCollection((q) =>
                    q.from({ board: boards.fetchRelations('lead', 'cards_via_board', 'cards_via_board.assignee') }).where(({ board }) => eq(board.run, tag))
                )
                made = { query, settled: false }
            } else if (name === 'cards') {
                const query = createLiveQueryCollection((q) =>
                    q
                        .from({ card: cards })
                        .where(({ card }) => eq(card.run, tag))
                        .join({ person: people }, ({ card, person }) => eq(card.assignee, person.id), 'left')
                        .select(({ card, person }) => ({ id: card.id, assignee: card.assignee, name: person?.name }))
                )
                made = { query, settled: false, shown: () => query.toArray.map((row) => [row.id, row.assignee, row.name ?? null]).sort() }
            } else {
                const query = createLiveQueryCollection((q) => q.from({ card: cards.fetchRelations('board', 'board.lead') }).where(({ card }) => eq(card.run, tag)))
                made = { query, settled: false }
            }
            mounted.set(name, made)
            track(
                made.query.preload().then(() => {
                    made.settled = true
                }),
                `the load of ${name}`,
                (error) => {
                    // An unmount before the load ends abandons the load: TanStack DB rejects it with an AbortError.
                    if (!(made.ended === true && error instanceof Error && error.name === 'AbortError')) {
                        failures.push(`seed ${seed} (${mode}): the load of ${name} failed: ${String(error)}`)
                    }
                }
            )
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
        const isBarrier = (frame: Record<string, unknown>, barrierIds: Set<string>) =>
            (frame.t === 'sub' && JSON.stringify(frame.where ?? null).includes(BARRIER)) || (frame.t === 'unsub' && barrierIds.has(String(frame.id)))

        async function settle(label: string) {
            let idle = 0
            for (;;) {
                trace(`settle ${label}: seen ${seen()}, last ${last()}, held ${gate.held().length}, pending ${pending.size}, mounted ${[...mounted.entries()].map(([name, entry]) => `${name}${entry.settled ? '' : ' (loading)'}`).join(', ')}`)
                while (seen() < last()) {
                    await gate.next()
                    release(gate.held().length)
                    await macrotask()
                }
                const mark = gate.sent.length
                let answered = false
                const answer = new Promise<void>((resolve) => {
                    const done = () => {
                        answered = true
                        resolve()
                    }
                    const end = alice.subscribe(PEOPLE, { where: runIs(BARRIER) }, {
                        onSnapshot: () => {
                            done()
                            end()
                        },
                        onDelta: () => {
                            done()
                            end()
                        },
                        onInsert: () => {},
                        onUpdate: () => {},
                        onDelete: () => {},
                        onError: (error) => {
                            failures.push(`seed ${seed} (${mode}) at ${label}: the barrier failed: ${error.code}`)
                            done()
                        },
                    })
                })
                while (!answered) {
                    await Promise.race([answer, gate.next()])
                    release(gate.held().length)
                }
                await macrotask()
                release(gate.held().length)
                await macrotask()
                const barrierIds = new Set(gate.sent.filter((held) => held.frame.t === 'sub' && JSON.stringify(held.frame.where ?? null).includes(BARRIER)).map((held) => String(held.frame.id)))
                const extra = gate.sent.slice(mark).filter((held) => !isBarrier(held.frame, barrierIds))
                const loading = [...mounted.values()].some((entry) => !entry.settled)
                if (extra.length === 0 && gate.held().length === 0 && pending.size === 0 && !loading && seen() >= last()) {
                    return
                }
                idle = extra.length === 0 ? idle + 1 : 0
                if (idle > 5) {
                    throw new Error(`seed ${seed} (${mode}) at ${label}: the client does not settle: ${gate.held().length} frames held, ${pending.size} pending, loading ${loading}`)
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
                failures.push(error instanceof Error ? error.message : String(error))
                return
            }
            coverage.checks += 1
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
                // The documented exception: the people of the join's open lazy loads.
                for (const open of openLoads.values()) {
                    if (open.address === PEOPLE && open.field === 'id') {
                        for (const value of open.values) {
                            add(want.people, P, value)
                        }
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
                failures.push(`seed ${seed} (${mode}${plant === null ? '' : `, planted: ${plant}`}) at ${label} (mounted: ${[...mounted.keys()].join(', ') || 'none'}):\n  ${lines.join('\n  ')}\nsteps:\n  ${steps.join('\n  ')}`)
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

        // One mutation of Alice on her own cards, through the collection (optimistic, then persisted). Now and then the
        // assignee of a card changes, changes back and changes again in three ticks: the join of `cards` asks for the
        // value, lets it go and asks for it again, while the answer of the first ask can still wait in the gate.
        async function aliceStep() {
            if (!mounted.has('cards') && !mounted.has('cardBoards')) return
            const mine = aliceCards.filter((candidate) => table(CARDS).has(candidate) && cards.has(candidate))
            const roll = pick()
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
                    modelRow.assignee = value
                    coverage.linkChange += 1
                    if (!cards.has(rowId)) return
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
                const row = { id: rowId, run: tag, private: false, owner: ALICE, title: `alice ${steps.length}`, board: visibleLink(BOARDS), assignee: visibleLink(PEOPLE) }
                const what = `alice: insert ${nameOf(rowId)} on ${row.board === null ? 'no board' : nameOf(row.board)} for ${row.assignee === null ? 'nobody' : nameOf(row.assignee)}`
                try {
                    // TanStack DB refuses at once an insert of an id that its synced state still holds (Alice's delete of
                    // that id waits for the server): not a mutation that the app can make now.
                    const transaction = cards.insert(row)
                    table(CARDS).set(rowId, row)
                    settleOf(transaction, what)
                } catch (error) {
                    steps.push(`${what}: refused at once (${error instanceof Error ? error.name : String(error)})`)
                }
            } else if (roll < 0.85) {
                const rowId = pickOf(mine) as string
                const modelRow = table(CARDS).get(rowId) as Row
                if (pick() < 0.5) {
                    const next = visibleLink(PEOPLE)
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
                removeFromModel(CARDS, rowId)
                settleOf(cards.delete(rowId), `alice: delete ${nameOf(rowId)}`)
            }
        }

        mount(pickOf<QueryName>(['boards', 'cards', 'cardBoards']) as QueryName)
        steps.push(`mount ${[...mounted.keys()].join(', ')}`)
        for (let step = 0; step < STEPS; step += 1) {
            const roll = pick()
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
                const name = pickOf<QueryName>(['boards', 'cards', 'cardBoards']) as QueryName
                if (mounted.has(name)) {
                    steps.push(`unmount ${name} (${gate.held().length} frames held)`)
                    unmount(name)
                } else {
                    steps.push(`mount ${name}`)
                    mount(name)
                }
            } else if (roll < 0.75 && drops < 2) {
                drops += 1
                steps.push('the socket drops')
                vi.useFakeTimers({ toFake: ['setTimeout'] })
                try {
                    gate.drop()
                    // The back-off timer of the reconnect (its delay grows with each failed attempt).
                    vi.runOnlyPendingTimers()
                } finally {
                    vi.useRealTimers()
                }
            }
            // Some of the frames that wait reach the client now; the others wait for a later step.
            await macrotask()
            const count = pick() < 0.4 ? 0 : Math.floor(pick() * (gate.held().length + 1))
            if (count > 0) {
                steps.push(`  release ${count} of ${gate.held().length}: ${gate.held().slice(0, count).map((held) => String(held.frame.t)).join(' ')}`)
                release(count)
            }
            await macrotask()
            if (pick() < 0.08) {
                await check(`step ${step}`)
            }
        }
        await check('the end')
        for (const name of [...mounted.keys()]) {
            unmount(name)
        }
        steps.push('unmount all')
        await check('after every query ended')

        // Coverage from the frames: resumed and not resumed reconnects, a nested path (a key subscription with its own
        // paths), a value added, removed and added again before the answer of its first add, a prefetched value that
        // went with `since` and got a delta.
        const pendingAdds = new Map<string, number>()
        const removedPending = new Set<string>()
        const sinceKeys = new Set<string>()
        for (const { direction, held } of gate.log) {
            const frame = held.frame
            if (direction === 'delivered' && frame.t === 'ready' && held.socket > 0) {
                coverage[frame.resumed === true ? 'resumed' : 'notResumed'] += 1
            }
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
        alice.close()
        writer.close()
        return { failures, coverage }
    }

    const only = process.env.FERROBASE_KEYS_SEED
    // FERROBASE_KEYS_SEEDS=<count> runs that many seeds (a longer search); the coverage is asserted on any full list.
    const count = process.env.FERROBASE_KEYS_SEEDS
    const seeds = only !== undefined ? [Number(only)] : count !== undefined ? Array.from({ length: Number(count) }, (_, index) => index + 1) : SEEDS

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
    const CASES: (keyof Coverage)[] = ['linkChange', 'childMove', 'unmountWhileHeld', 'readdBeforeAnswer', 'resumed', 'notResumed', 'nestedPath', 'unreadable', 'readableAgain', 'rootDelete', 'relatedDelete', 'reinsert', 'mutations', 'checks']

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

    // Seeds that failed in the search, kept as named cases.
    describe('regressions', () => {
        it(
            'seed 143, normal: a board deleted and inserted again while the socket is down (a server defect, fixed in 1199318: the new row started at _version 1, below the version that the client held)',
            async () => {
                const outcome = await run(143, 'normal', null, 'R')
                expect(outcome.failures[0]).toBeUndefined()
            },
            RUN_TIMEOUT_MS
        )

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
                const query = createLiveQueryCollection((q) => q.from({ board: boards }).where(({ board }) => eq(board.run, tag)))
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
    })

    describe('the oracle sees defects planted on the wire', () => {
        async function planted(plant: Plant, mode: Mode) {
            const failing: number[] = []
            const failures: string[] = []
            const total = newCoverage()
            for (const seed of META_SEEDS) {
                const outcome = await run(seed, mode, plant)
                if (outcome.failures.length > 0) {
                    failing.push(seed)
                    failures.push(...outcome.failures)
                }
                for (const [name, count] of Object.entries(outcome.coverage)) {
                    total[name as keyof Coverage] += count
                }
            }
            console.info(`keys property, planted ${plant}: ${failing.length} of ${META_SEEDS.length} seeds fail; first: ${failures[0]?.split('\n').slice(0, 3).join(' | ') ?? 'none'}`)
            return { failing, failures, total }
        }

        it(
            'the rows of every keyed frame dropped (prefetch off, so that the keyed frames carry the rows): the oracle fails',
            async () => {
                const { failing } = await planted('drop keyed rows', 'prefetch off')
                expect(failing.length).toBeGreaterThan(0)
            },
            RUN_TIMEOUT_MS
        )

        it(
            'every change frame with a delete dropped: the oracle fails',
            async () => {
                const { failing } = await planted('drop change delete', 'normal')
                expect(failing.length).toBeGreaterThan(0)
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
