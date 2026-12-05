// A seeded model test of the filings at the collection level (spec section 11): a fake server on a fake socket holds
// random notes, comments and authors, changes them at random, and answers the client's frames in a random order
// relative to the changes. The mounted query reads the notes through a forward path (`author`), a back path
// (`comments_via_note`) and a nested path (`comments_via_note.author`), and joins the notes with their authors.
// The fake server also deletes related rows, sends a frame with an older version of a row after a newer one on the
// same subscription (the version rule must keep the newer row, and the filings must follow it), sends a
// broken frame now and then (a row with no `_version`), and drops the socket (a resumed `ready`, answered with
// `delta` frames from the `since` of each subscription, or a `ready` of a new session). A `sub` or `keys` frame that
// carries `since` gets a delta from that number (the rows that changed after it, and the rows that left), as the real
// server gives. The server lags: its frames go out in order, but some steps later. It refuses some frames for a time
// (`rate_limited`, and `storage` for a key subscription), and the client sends them again after RATE_RETRY_MS.
//
// At each point where the client is idle, no row of the store points to a related row that the store does not have,
// when the server had that related row at the last commit that the client got and the client's key set has the answer
// for its value.
//
// The oracle is the fake server's data, not the client: after each run, when no frame waits, the stores must hold
// exactly the rows that the mounted query reaches through its paths, each at its newest version. One documented
// exception: the lazy loads of the join. TanStack DB asks for them with the keys of the parent rows that it saw, and
// keeps a load of old keys until it asks for a new one (spec section 21), so the authors of the join's open loads are
// needed too. The test records those loads where TanStack DB gives them to the client (`filing.load` and the release
// of each load): this is the demand that the client gets, not a state that the client computes.

import { createLiveQueryCollection, eq } from '@tanstack/db'
import { isDeepStrictEqual } from 'node:util'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, RATE_RETRY_MS, RECONNECT_DELAYS_MS, type Row } from '../src/index.ts'
import type { KeySet } from '../src/filing.ts'
import { type FakeSocket, fakeSockets, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { testId } from './helpers.ts'
import { registryOf } from '../src/registry.ts'

const NOTES = 'expand/notes'
const AUTHORS = 'expand/authors'
const COMMENTS = 'expand/comments'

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

interface Frame {
    t: string
    seq?: number
    id?: string
    sub?: string
    collection?: string
    keys?: { field: string; values: string[] }
    expand?: string[]
    since?: number
    n?: number
    add?: string[]
    remove?: string[]
}

/** A frame in the server's outbox: `make` gives it when it goes on the socket. */
interface Queued {
    sub?: string
    make: () => object
}

/** A subscription that the fake server holds: the notes' query, or a key subscription. */
type ServerSub = { kind: 'notes' } | { kind: 'keys'; collection: string; field: string; expand: readonly string[]; values: Set<string> }

const AUTHOR_IDS = ['a0', 'a1', 'a2', 'a3', 'a4', 'a5'].map(testId)
const NOTE_IDS = ['n0', 'n1', 'n2', 'n3', 'n4', 'n5'].map(testId)
const COMMENT_IDS = ['c0', 'c1', 'c2', 'c3', 'c4', 'c5'].map(testId)

/** The fake server: the rows and the subscriptions of the socket that is open now. */
class FakeServer {
    seq = 1
    session = 'a'.repeat(32)
    readonly tables = new Map<string, Map<string, Row>>([
        [AUTHORS, new Map()],
        [NOTES, new Map()],
        [COMMENTS, new Map()],
    ])
    // The commit that last changed (or deleted) each row, by `<collection>|<id>`.
    private readonly changedAt = new Map<string, number>()
    // The version of each row before its last change: a stale frame sends it after the newer one.
    private readonly previous = new Map<string, Row>()
    readonly subs = new Map<string, ServerSub>()
    readonly inbox: Frame[] = []
    // How often each case of the model ran: the test checks that every case ran in some seed.
    readonly seen = {
        resumed: 0,
        notResumed: 0,
        deltas: 0,
        keyedDeltas: 0,
        broken: 0,
        stale: 0,
        keyDeletes: 0,
        keyedAnswers: 0,
        relatedDeletes: 0,
        refusals: 0,
        lagged: 0,
        invariantChecks: 0,
    }
    // The frames that the server made and did not put on the socket yet, in groups (one answer, or one commit). A live
    // frame reads its `expanded` when it goes on the socket, as the real server reads the related rows when it
    // handles a queued commit: they can be of a later state than the frame's commit.
    private outbox: { seq: number; frames: Queued[]; commit: boolean }[] = []
    // The tables at each commit, the last commit that the client got, and the highest number of an answer that the
    // client got. An answer can go out before commits with lower numbers: until they arrive, the client's view mixes
    // two states of the server.
    readonly history = new Map<number, Map<string, Map<string, Row>>>()
    deliveredSeq = 1
    answeredSeq = 1
    // The refusals that the client got since the clock last moved by RATE_RETRY_MS.
    retries = 0
    private read = 0
    private versions = 0

    constructor(
        public socket: FakeSocket,
        private readonly pick: () => number
    ) {
        for (const id of AUTHOR_IDS) {
            this.put(AUTHORS, { id, name: `name ${id.slice(0, 4)}`, user: null })
        }
        for (const id of NOTE_IDS.slice(0, 4)) {
            this.put(NOTES, { id, title: 'x', author: this.any(AUTHOR_IDS), parent: null })
        }
        for (const id of COMMENT_IDS.slice(0, 3)) {
            this.put(COMMENTS, { id, note: this.any(NOTE_IDS) ?? NOTE_IDS[0] ?? null, author: this.any(AUTHOR_IDS), body: 'b' })
        }
        this.record()
    }

    // Keeps a copy of the tables at the commit `this.seq`.
    private record() {
        this.history.set(this.seq, new Map([...this.tables].map(([name, table]) => [name, new Map(table)])))
    }

    /** The client has every commit up to the highest number of an answer that it got. */
    get consistent(): boolean {
        return this.answeredSeq <= this.deliveredSeq
    }

    /** The tables at the last commit that the client got. */
    delivered(collection: string): Map<string, Row> {
        return this.history.get(this.deliveredSeq)?.get(collection) ?? new Map()
    }

    private emit(...frames: object[]) {
        this.queue(frames.map((frame) => ({ make: () => frame })))
    }

    private queue(frames: Queued[], commit = false) {
        this.outbox.push({ seq: this.seq, frames, commit })
    }

    // The answer of a `sub` goes out before the commits that wait in the outbox after the last answer, as the
    // real server sends the answer of its pending query before the commits that it queued meanwhile. The waiting
    // frames of that subscription are dropped: the answer has read their commits. The frames of the other
    // subscriptions go later, with numbers lower than the answer's.
    private answer(id: string, frame: object) {
        for (const group of this.outbox) {
            group.frames = group.frames.filter((queued) => queued.sub !== id)
        }
        const after = this.outbox.map((group) => !group.commit).lastIndexOf(true) + 1
        this.outbox.splice(after, 0, { seq: this.seq, frames: [{ make: () => frame }], commit: false })
    }

    /** Puts the `count` oldest groups of frames on the socket, in order. */
    deliver(count = Number.POSITIVE_INFINITY) {
        for (let index = 0; index < count; index += 1) {
            const group = this.outbox.shift()
            if (group === undefined) {
                return
            }
            if (group.commit) {
                this.deliveredSeq = Math.max(this.deliveredSeq, group.seq)
            } else {
                this.answeredSeq = Math.max(this.answeredSeq, group.seq)
            }
            for (const frame of group.frames.map((queued) => queued.make())) {
                if ('code' in frame) {
                    this.retries += 1
                }
                this.socket.receive(frame)
            }
        }
    }

    get lagging(): boolean {
        return this.outbox.length > 0
    }

    table(collection: string): Map<string, Row> {
        return this.tables.get(collection) as Map<string, Row>
    }

    private any(ids: readonly string[]): string | null {
        return ids[Math.floor(this.pick() * (ids.length + 1))] ?? null
    }

    // Writes a row at the commit `this.seq`, with a new version.
    private put(collection: string, fields: Row): Row {
        const id = String(fields.id)
        const old = this.table(collection).get(id)
        if (old !== undefined) {
            this.previous.set(`${collection}|${id}`, old)
        }
        this.versions += 1
        const row = { ...fields, _version: this.versions }
        this.table(collection).set(id, row)
        this.changedAt.set(`${collection}|${id}`, this.seq)
        return row
    }

    private remove(collection: string, id: string) {
        const old = this.table(collection).get(id)
        if (old !== undefined) {
            this.previous.set(`${collection}|${id}`, old)
        }
        this.table(collection).delete(id)
        this.changedAt.set(`${collection}|${id}`, this.seq)
    }

    private authorsOf(rows: readonly Row[]): Row[] {
        const ids = new Set(rows.map((row) => row.author).filter((value): value is string => typeof value === 'string'))
        return [...ids].flatMap((id) => {
            const row = this.table(AUTHORS).get(id)
            return row === undefined ? [] : [row]
        })
    }

    private commentsOf(notes: readonly Row[]): Row[] {
        const ids = new Set(notes.map((row) => String(row.id)))
        return [...this.table(COMMENTS).values()].filter((row) => ids.has(String(row.note)))
    }

    // The expanded nodes of notes rows, for the notes' paths.
    private notesExpanded(rows: readonly Row[]) {
        const comments = this.commentsOf(rows)
        return [
            { path: 'author', collection: AUTHORS, rows: this.authorsOf(rows) },
            { path: 'comments_via_note', collection: COMMENTS, rows: comments, capped: [] },
            { path: 'comments_via_note.author', collection: AUTHORS, rows: this.authorsOf(comments) },
        ]
    }

    private keyExpanded(sub: ServerSub, rows: readonly Row[]) {
        return sub.kind === 'keys' && sub.expand.includes('author') ? { expanded: [{ path: 'author', collection: AUTHORS, rows: this.authorsOf(rows) }] } : {}
    }

    private matches(sub: ServerSub, collection: string, row: Row | undefined): boolean {
        if (row === undefined) {
            return false
        }
        if (sub.kind === 'notes') {
            return collection === NOTES
        }
        return sub.collection === collection && sub.values.has(String(row[sub.field]))
    }

    private collectionOf(sub: ServerSub): string {
        return sub.kind === 'notes' ? NOTES : sub.collection
    }

    // The rows that a subscription has now, and (with `since`) only those that changed after it, with the deletes:
    // every row that changed after `since` and that the subscription does not have now. The client may hold such a
    // row from a later frame, so the server cannot leave out a row that came in and left after `since`.
    private answerRows(sub: ServerSub, since: number | undefined): { rows: Row[]; deletes: string[] } {
        const collection = this.collectionOf(sub)
        const changed = (id: string) => since === undefined || (this.changedAt.get(`${collection}|${id}`) ?? 0) > since
        const rows = [...this.table(collection).values()].filter((row) => this.matches(sub, collection, row) && changed(String(row.id)))
        const deletes =
            since === undefined
                ? []
                : [...this.changedAt.keys()]
                      .filter((key) => key.startsWith(`${collection}|`))
                      .map((key) => key.slice(collection.length + 1))
                      .filter((id) => changed(id) && !this.matches(sub, collection, this.table(collection).get(id)))
        return { rows, deletes }
    }

    // Now and then the server refuses a frame for a time: `rate_limited`, or `storage` for a key subscription.
    private refusal(keyed: boolean): string | null {
        if (this.pick() >= 0.06) {
            return null
        }
        this.seen.refusals += 1
        return keyed && this.pick() < 0.5 ? 'storage' : 'rate_limited'
    }

    /** Takes the frames that the client wrote since the last call into the inbox. */
    collect() {
        const frames = this.socket.frames() as Frame[]
        this.inbox.push(...frames.slice(this.read))
        this.read = frames.length
    }

    /** Reads and answers the oldest client frame. */
    answerOne() {
        const frame = this.inbox.shift()
        if (frame === undefined) {
            return
        }
        if (frame.t === 'sub' && frame.id !== undefined) {
            // A refused `sub`: the server holds nothing for its id, and drops the `keys` frames behind it.
            const refused = this.refusal(frame.keys !== undefined)
            if (refused !== null) {
                this.emit({ t: 'error', code: refused, message: 'refused for a time', id: frame.id })
                return
            }
            const sub: ServerSub =
                frame.keys === undefined
                    ? { kind: 'notes' }
                    : { kind: 'keys', collection: String(frame.collection), field: frame.keys.field, expand: frame.expand ?? [], values: new Set(frame.keys.values) }
            this.subs.set(frame.id, sub)
            const { rows, deletes } = this.answerRows(sub, frame.since)
            const expanded = sub.kind === 'notes' ? { expanded: this.notesExpanded(rows) } : this.keyExpanded(sub, rows)
            if (frame.since === undefined) {
                this.answer(frame.id, { t: 'snapshot', sub: frame.id, rows, seq: this.seq, ...expanded })
            } else {
                this.seen.deltas += 1
                this.answer(frame.id, { t: 'delta', sub: frame.id, since: frame.since, rows, deletes, seq: this.seq, ...expanded })
            }
        } else if (frame.t === 'keys' && frame.sub !== undefined) {
            const sub = this.subs.get(frame.sub)
            if (sub === undefined || sub.kind !== 'keys') {
                return
            }
            const added = frame.add ?? []
            // `rate_limited` changes nothing; `storage` applies the removes and not the adds.
            const refused = added.length > 0 ? this.refusal(true) : null
            if (refused !== 'rate_limited') {
                for (const value of frame.remove ?? []) {
                    sub.values.delete(value)
                }
            }
            if (refused !== null) {
                this.emit({ t: 'error', code: refused, message: 'refused for a time', id: frame.sub, n: frame.n })
                return
            }
            for (const value of added) {
                sub.values.add(value)
            }
            if (added.length > 0) {
                // With `since`, a delta from that number for the added values: the rows that changed after it, and
                // the rows that left them after it.
                const { rows, deletes } = this.answerRows({ ...sub, values: new Set(added) }, frame.since)
                this.seen.keyedAnswers += 1
                const full = frame.since === undefined
                if (!full) {
                    this.seen.keyedDeltas += 1
                }
                this.emit({ t: 'keyed', sub: frame.sub, n: frame.n, seq: this.seq, values: added, rows, ...(full ? {} : { deletes }), full, ...this.keyExpanded(sub, rows) })
            }
        } else if (frame.t === 'unsub' && frame.id !== undefined) {
            this.subs.delete(frame.id)
        }
    }

    // The live frames of one changed row, for every subscription that had it or has it now.
    private live(collection: string, id: string, old: Row | undefined, broken: boolean): Queued[] {
        const frames: Queued[] = []
        const row = this.table(collection).get(id)
        for (const [wireId, sub] of this.subs) {
            const had = this.matches(sub, collection, old)
            const has = this.matches(sub, collection, row)
            if (has && row !== undefined) {
                const sentRow = broken ? Object.fromEntries(Object.entries(row).filter(([field]) => field !== '_version')) : row
                const seq = this.seq
                const expanded = () => (sub.kind === 'notes' ? { expanded: this.notesExpanded([row]) } : this.keyExpanded(sub, [row]))
                frames.push({ sub: wireId, make: () => ({ t: 'change', sub: wireId, seq, event: had ? 'update' : 'insert', row: sentRow, ...expanded() }) })
                // Now and then the version before it follows on the same subscription: a frame older than one applied.
                // For a key subscription only when both versions have the same key value: a newer frame that takes
                // the row out of the client's set leaves no stored version for the rule, and the server never sends
                // an older version after it on the live stream.
                const stale = this.previous.get(`${collection}|${id}`)
                const sameValue = sub.kind === 'notes' || stale?.[sub.field] === row[sub.field]
                if (stale !== undefined && sameValue && !broken && this.pick() < 0.15) {
                    this.seen.stale += 1
                    // With the prefetch of the stale row: its related rows are claimed by no need of the row that wins.
                    const staleExpanded = () => (sub.kind === 'notes' ? { expanded: this.notesExpanded([stale]) } : this.keyExpanded(sub, [stale]))
                    frames.push({ sub: wireId, make: () => ({ t: 'change', sub: wireId, seq, event: 'update', row: stale, ...staleExpanded() }) })
                }
            } else if (had) {
                if (sub.kind === 'keys') {
                    this.seen.keyDeletes += 1
                }
                const frame = { t: 'change', sub: wireId, seq: this.seq, event: 'delete', id }
                frames.push({ sub: wireId, make: () => frame })
            }
        }
        return frames
    }

    /** One random change in one commit; with `down`, the socket is closed and no frame goes out. */
    change(down = false) {
        this.seq += 1
        const changes: [string, string, Row | undefined][] = []
        const touch = (collection: string, id: string, next: Row | null) => {
            const old = this.table(collection).get(id)
            if (next === null) {
                if (collection !== NOTES) {
                    this.seen.relatedDeletes += 1
                }
                this.remove(collection, id)
            } else {
                this.put(collection, next)
            }
            changes.push([collection, id, old])
        }
        const roll = this.pick()
        const note = NOTE_IDS[Math.floor(this.pick() * NOTE_IDS.length)] as string
        const comment = COMMENT_IDS[Math.floor(this.pick() * COMMENT_IDS.length)] as string
        const authorId = AUTHOR_IDS[Math.floor(this.pick() * AUTHOR_IDS.length)] as string
        if (roll < 0.3) {
            const old = this.table(NOTES).get(note)
            touch(NOTES, note, old !== undefined && this.pick() < 0.25 ? null : { id: note, title: 'x', author: this.any(AUTHOR_IDS), parent: null })
        } else if (roll < 0.55) {
            const old = this.table(COMMENTS).get(comment)
            touch(COMMENTS, comment, old !== undefined && this.pick() < 0.25 ? null : { id: comment, note: this.any(NOTE_IDS) ?? note, author: this.any(AUTHOR_IDS), body: 'b' })
        } else if (roll < 0.75) {
            const old = this.table(AUTHORS).get(authorId)
            touch(AUTHORS, authorId, old !== undefined && this.pick() < 0.3 ? null : { id: authorId, name: `name ${this.seq}`, user: null })
        } else {
            // One commit: a note comes in, and a comment moves to it (the comment leaves a live value of the comments'
            // key set while the new note's value is not answered yet).
            touch(NOTES, note, { id: note, title: 'x', author: this.any(AUTHOR_IDS), parent: null })
            touch(COMMENTS, comment, { id: comment, note, author: this.any(AUTHOR_IDS), body: 'b' })
        }
        this.record()
        if (down) {
            return
        }
        const broken = this.pick() < 0.03
        if (broken) {
            this.seen.broken += 1
        }
        const frames = changes.flatMap(([collection, id, old]) => this.live(collection, id, old, broken && collection === NOTES))
        const commit = { t: 'commit', seq: this.seq }
        this.queue([...frames, { make: () => commit }], true)
    }

    /** The socket is replaced: the server forgets its subscriptions and the frames that it did not read. */
    replace(socket: FakeSocket, resumed: boolean) {
        this.socket = socket
        this.subs.clear()
        this.inbox.length = 0
        this.outbox.length = 0
        this.read = 0
        this.seen[resumed ? 'resumed' : 'notResumed'] += 1
        if (!resumed) {
            this.session = this.session === 'a'.repeat(32) ? 'c'.repeat(32) : 'a'.repeat(32)
        }
    }

    /** The truth: the rows that the mounted query reaches through its paths, and the authors of the join's open loads. */
    truth(joinKeys: ReadonlySet<string>) {
        const notes = this.table(NOTES)
        const comments = [...this.table(COMMENTS).values()].filter((row) => notes.has(String(row.note)))
        const needed = new Set([...joinKeys, ...[...notes.values(), ...comments].map((row) => row.author).filter((value): value is string => typeof value === 'string')])
        const authors = [...this.table(AUTHORS).values()].filter((row) => needed.has(String(row.id)))
        const byId = (rows: Iterable<Row>) => Object.fromEntries([...rows].map((row): [string, Row] => [String(row.id), row]).sort(([a], [b]) => (a < b ? -1 : 1)))
        return {
            notes: byId(notes.values()),
            comments: byId(comments),
            authors: byId(authors),
            shown: [...notes.values()].map((row) => [row.id, typeof row.author !== 'string' ? null : (this.table(AUTHORS).get(row.author)?.name ?? 'no author')]).sort(),
        }
    }
}

// Resolves when the microtask queue is empty: every frame that the client makes in this tick is written then.
function settle(): Promise<void> {
    return new Promise((resolve) => setImmediate(resolve))
}

describe('filings against a seeded fake server', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    afterEach(() => {
        vi.useRealTimers()
    })

    async function run(seed: number) {
        const pick = random(seed)
        const fakes = fakeSockets()
        // The errors that the connection reports. A broken frame gives `handler_failed`; any other code is a defect of
        // the fake server or of the client.
        const protocolErrors: string[] = []
        // The test moves the clock: the back-off of a reconnect and the wait of a refused frame. The keepalive never
        // runs out.
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        // `random` gives the back-off no jitter: a reconnect comes after exactly RECONNECT_DELAYS_MS[0].
        const connection = connect({ url: 'ws://fake/ws', userId: testId('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => protocolErrors.push(error.code), random: () => 0.5, pingAfterMs: 1e9 })
        connections.push(connection)
        const first = fakes.sockets[0] as FakeSocket
        first.fireOpen()
        first.receive(ready())
        const authors = createFerrobaseCollection({ connection, package: 'expand', collection: schema.authors })
        const comments = createFerrobaseCollection({ connection, package: 'expand', collection: schema.comments })
        const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
        const server = new FakeServer(first, pick)
        // The open lazy loads of the join, as TanStack DB gives them to the client.
        const filing = registryOf(connection).filing
        // The key sets of the run, for the invariant.
        const sets = new Set<KeySet>()
        const keySet = filing.keySet.bind(filing)
        filing.keySet = (spec) => {
            const set = keySet(spec)
            sets.add(set)
            return set
        }
        const load = filing.load.bind(filing)
        const openLoads = new Set<readonly string[]>()
        filing.load = (spec, values, signal) => {
            const made = load(spec, values, signal)
            openLoads.add(values)
            return {
                ready: made.ready,
                release: () => {
                    openLoads.delete(values)
                    made.release()
                },
            }
        }
        // The expansion of the notes, and a join of the notes with their authors (its loads go to the authors' key set).
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: notes.fetchRelations('author', 'comments_via_note', 'comments_via_note.author') })
                .join({ author: authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, author: note.author, name: author?.name }))
        )
        const loaded = query.preload()
        // No row of a store points to a related row that the store does not have, when the server had the related
        // row at the last commit that the client got, and a key set of the client has the answer for its value. It
        // is checked at each idle point where the client has every commit up to its newest answer.
        const live = (address: string, field: string, value: unknown) =>
            typeof value === 'string' && [...sets].some((set) => set.spec.address === address && set.spec.field === field && set.ledger.isLive(value))
        const invariant = () => {
            if (!server.consistent) {
                return
            }
            server.seen.invariantChecks += 1
            const truthAuthors = server.delivered(AUTHORS)
            const truthComments = [...server.delivered(COMMENTS).values()]
            const missing: string[] = []
            for (const row of [...notes.state.values(), ...comments.state.values()]) {
                const value = row.author
                if (typeof value === 'string' && truthAuthors.has(value) && live(AUTHORS, 'id', value) && !authors.has(value)) {
                    missing.push(`${row.id} without author ${value}`)
                }
            }
            for (const row of notes.state.values()) {
                if (!live(COMMENTS, 'note', row.id)) {
                    continue
                }
                for (const comment of truthComments.filter((candidate) => candidate.note === row.id)) {
                    if (!comments.has(String(comment.id))) {
                        missing.push(`${row.id} without comment ${comment.id}`)
                    }
                }
            }
            expect(missing, `seed ${seed} at commit ${server.deliveredSeq}`).toEqual([])
        }
        // Settles; then the server takes the client's frames into its inbox, and the invariant is checked.
        const idle = async () => {
            await settle()
            server.collect()
            invariant()
        }
        const drain = async () => {
            for (;;) {
                await idle()
                if (server.lagging) {
                    server.deliver()
                } else if (server.inbox.length > 0) {
                    server.answerOne()
                } else if (server.retries > 0) {
                    // A refused frame goes again after RATE_RETRY_MS.
                    server.retries = 0
                    vi.advanceTimersByTime(RATE_RETRY_MS)
                } else {
                    return
                }
            }
        }
        // The socket closes; the server changes rows while it is down; a new socket opens with a `ready`.
        const reconnect = (resumed: boolean) => {
            server.socket.fireClose()
            const downChanges = Math.floor(pick() * 3)
            for (let index = 0; index < downChanges; index += 1) {
                server.change(true)
            }
            vi.advanceTimersByTime(RECONNECT_DELAYS_MS[0] ?? 0)
            const socket = fakes.sockets.at(-1) as FakeSocket
            server.replace(socket, resumed)
            socket.fireOpen()
            socket.receive(ready(server.seq, server.session, resumed))
            server.deliveredSeq = server.seq
        }
        await drain()
        await loaded
        for (let step = 0; step < 40; step += 1) {
            await idle()
            const roll = pick()
            // A change can come while frames of the client wait: the server reads them later. The frames of the
            // server go out some steps late.
            if (roll < 0.05) {
                reconnect(pick() < 0.5)
            } else if (roll < 0.1) {
                server.retries = 0
                vi.advanceTimersByTime(RATE_RETRY_MS)
            } else if (server.lagging && roll < 0.35) {
                server.deliver(1 + Math.floor(pick() * 2))
            } else if (server.inbox.length > 0 && roll < 0.6) {
                server.answerOne()
            } else {
                server.change()
            }
            if (server.lagging && pick() < 0.5) {
                server.seen.lagged += 1
            } else {
                server.deliver()
            }
        }
        await drain()
        const plain = (collection: { state: Map<string, object> }) =>
            Object.fromEntries(
                [...collection.state].map(([id, row]) => [id, Object.fromEntries(Object.entries(row).filter(([field]) => !field.startsWith('$')))]).sort(([a], [b]) => (String(a) < String(b) ? -1 : 1))
            )
        const actual = {
            notes: plain(notes),
            comments: plain(comments),
            authors: plain(authors),
            shown: query.toArray.map((row) => [row.id, row.author === null ? null : (row.name ?? 'no author')]).sort(),
        }
        const expected = server.truth(new Set([...openLoads].flat()))
        await query.cleanup()
        await drain()
        // The end of the query lets go of everything: no row and no server subscription stays.
        const after = { notes: notes.size, comments: comments.size, authors: authors.size, subs: server.subs.size }
        const errors = protocolErrors.filter((code) => code !== 'handler_failed')
        return { expected: { ...expected, after: { notes: 0, comments: 0, authors: 0, subs: 0 }, errors: [] }, actual: { ...actual, after, errors }, seen: server.seen }
    }

    it('the stores hold exactly the rows that the mounted query reaches, at their newest versions', async () => {
        const total: Record<string, number> = {}
        // The seeds whose stores differ from the truth while the query is mounted (the main state), and those that keep
        // something after the end of the query. The first seed of each list shows its difference.
        const failed: { main: number[]; after: number[] } = { main: [], after: [] }
        const first: { main?: [object, object]; after?: [object, object] } = {}
        for (let seed = 1; seed <= 150; seed += 1) {
            const { expected, actual, seen } = await run(seed)
            const { after: actualAfter, ...actualMain } = actual
            const { after: expectedAfter, ...expectedMain } = expected
            if (!isDeepStrictEqual(actualMain, expectedMain)) {
                failed.main.push(seed)
                first.main ??= [{ seed, ...actualMain }, { seed, ...expectedMain }]
            }
            if (!isDeepStrictEqual(actualAfter, expectedAfter)) {
                failed.after.push(seed)
                first.after ??= [{ seed, ...actualAfter }, { seed, ...expectedAfter }]
            }
            for (const [name, count] of Object.entries(seen)) {
                total[name] = (total[name] ?? 0) + count
            }
        }
        expect(first.main?.[0]).toEqual(first.main?.[1])
        expect(first.after?.[0]).toEqual(first.after?.[1])
        expect(failed).toEqual({ main: [], after: [] })
        // Every case of the model ran in some seed.
        expect(Object.entries(total).filter(([, count]) => count === 0)).toEqual([])
    })
})
