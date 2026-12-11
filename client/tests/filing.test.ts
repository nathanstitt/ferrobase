// A seeded model test of the filings at the collection level (spec section 11): a fake server on a fake socket holds
// random notes, comments and authors, changes them at random, and answers the client's frames in the order of the
// real server (see `FakeServer`): one pending query at a time, read from the newest state, then the commits that
// the connection queued meanwhile, with the rules that skip the commits that an answer has read. The mounted query
// reads the notes through a forward path (`author`), a back path (`comments_via_note`) and a nested path
// (`comments_via_note.author`), and joins the notes with their authors.
// The fake server also deletes related rows, sends a frame with an older version of a row after a newer one on the
// same subscription (the version rule must keep the newer row, and the filings must follow it), sends a
// broken frame now and then (a row with no `_version`), and drops the socket (a resumed `ready`, answered with
// `delta` frames from the `since` of each subscription, or a `ready` of a new session). A `sub` or `keys` frame that
// carries `since` gets a delta from that number (the rows that changed after it, and the rows that left), as the real
// server gives; the `add` of a `keys` whose `since` is above the last commit that the connection handled gets the
// full answer. The frames go out in the order that the connection made them, some steps later. It refuses some
// frames for a time (`rate_limited`, and `storage` for a key subscription), and the client sends them again after
// RATE_RETRY_MS.
//
// At each point where the client is idle, no row of the store points to a related row that the store does not have,
// when the server had that related row at the last commit that the client got and the client's key set has the answer
// for its value. It is checked only when no frame that the client got read a state after that commit (an answer or
// a prefetch reads the newest state).
//
// The oracle is the fake server's data, not the client: after each run, when no frame waits, the stores must hold
// exactly the rows that the mounted query reaches through its paths, each at its newest version. One documented
// exception: the lazy loads of the join. TanStack DB asks for them with the keys of the parent rows that it saw, and
// keeps a load of old keys until it asks for a new one (spec section 21), so the authors of the join's open loads are
// needed too. The test records those loads at TanStack DB's boundary (`_sync.loadSubset` without its
// `_sync.unloadSubset`, in the current sync run of the authors): this is the demand that the client gets, not a state
// that the client computes.
//
// At each idle point the records of each key set that hold the same fact agree (`Filing.consistencyProblems`). After the
// end of the query every internal record of the client is empty: the key sets, their ledgers and maps, the recovery's
// owners, the connection's deferred calls and key parts, and the written rows of the version rule.

import { createLiveQueryCollection, eq } from '@tanstack/db'
import { isDeepStrictEqual } from 'node:util'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, RATE_RETRY_MS, RECONNECT_DELAYS_MS, type Row } from '../src/index.ts'
import type { KeySet } from '../src/filing.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { keyLoadOf, testId } from './helpers.ts'
import { registryOf } from '../src/registry.ts'
import { sendStateOf } from '../src/connection.ts'
import { writtenSizeOf } from '../src/collection.ts'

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

/** A subscription that the fake server holds: the notes' query, or a key subscription. */
type ServerSub =
    | { kind: 'notes'; synced: number }
    | {
          kind: 'keys'
          synced: number
          collection: string
          field: string
          expand: readonly string[]
          // Each value, with the number after which it is live (the `seq` of the answer that added it).
          values: Map<string, number>
          // The ids of the rows of each `keyed` whose commit the server has not handled yet.
          unsettled: { seq: number; ids: Set<string> }[]
      }

/** One change of a commit: the row before and after it. */
interface CommitChange {
    collection: string
    id: string
    old: Row | undefined
    row: Row | undefined
}

/** A commit that the database made and the connection has not handled yet. */
interface Unhandled {
    seq: number
    changes: CommitChange[]
    broken: boolean
    // The connection took it while a query was pending: it goes before the client frames that wait.
    queued: boolean
}

/** The query of the one pending slot: a `sub`, or the `add` of a `keys`. */
type Pending = { kind: 'sub'; frame: Frame & { id: string } } | { kind: 'keys'; sub: string; n: number | undefined; values: string[]; since: number | undefined }

// The most rows of one answer of a key subscription for more than one value (see `FakeServer.tooManyRows`).
const ANSWER_ROWS = 2

const AUTHOR_IDS = ['a0', 'a1', 'a2', 'a3', 'a4', 'a5'].map(testId)
const NOTE_IDS = ['n0', 'n1', 'n2', 'n3', 'n4', 'n5'].map(testId)
const COMMENT_IDS = ['c0', 'c1', 'c2', 'c3', 'c4', 'c5'].map(testId)

/**
 * The fake server: the rows, and one connection with the order of the real server (crates/ferrobase-sync, server.rs).
 * The database commits at once; the connection handles its commits one at a time, later. A `sub` or the `add` of a
 * `keys` becomes the one pending query: while it is pending, the connection handles no commit and no client frame.
 * The answer reads the newest state, which can be ahead of the commits that the connection handled. After the
 * answer, the connection handles the commits that it queued meanwhile, then the client frames: a commit at or
 * below the answer's number gives the answered subscription no frame (`synced_seq`), a row of a `keyed` gets no
 * frame of a commit at or below the answer (`skips`), and a value is live only for commits after its answer
 * (`member`). The frames go on the socket in the order that the connection made them, some steps late.
 */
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
        aheadAnswers: 0,
        aheadFull: 0,
        syncedSkips: 0,
        keyedSkips: 0,
        rowRefusals: 0,
        joinLoads: 0,
    }
    // The frames that the connection made and that are not on the socket yet, in groups (one answer, or one commit).
    // `read`: the newest state that the frames of the group read.
    private outbox: { seq: number; read: number; frames: object[]; commit: boolean }[] = []
    // The commits that the connection did not handle yet, in order.
    private commits: Unhandled[] = []
    private pending: Pending | null = null
    // The last commit that the connection handled, and the `ready` of the socket.
    private lastHandled = 1
    private readySeq = 0
    private resumed = false
    // The tables at each commit, the last commit that the client got, and the newest state that a frame which the
    // client got has read. An answer, and the prefetch of a live frame, read the newest state, which can be after
    // commits that the client did not get yet: until they arrive, the client's view mixes two states of the server.
    readonly history = new Map<number, Map<string, Map<string, Row>>>()
    deliveredSeq = 1
    readSeq = 1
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

    /** The client has every commit up to the newest state that a frame which it got has read. */
    get consistent(): boolean {
        return this.readSeq <= this.deliveredSeq
    }

    /** The tables at the last commit that the client got. */
    delivered(collection: string): Map<string, Row> {
        return this.history.get(this.deliveredSeq)?.get(collection) ?? new Map()
    }

    private emit(frame: object, seq = this.lastHandled) {
        if (seq > this.lastHandled) {
            this.seen.aheadAnswers += 1
        }
        this.outbox.push({ seq, read: seq, frames: [frame], commit: false })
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
            }
            this.readSeq = Math.max(this.readSeq, group.read)
            for (const frame of group.frames) {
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

    /** A query is pending: the connection waits for its answer. */
    get asking(): boolean {
        return this.pending !== null
    }

    /** The connection has a commit to handle now. */
    get behind(): boolean {
        return this.pending === null && this.commits.length > 0
    }

    /** The connection reads a client frame now: no query is pending, and no commit that it queued waits. */
    get reading(): boolean {
        return this.pending === null && !this.commits.some((commit) => commit.queued) && this.inbox.length > 0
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
        this.versions += 1
        const row = { ...fields, _version: this.versions }
        this.table(collection).set(id, row)
        this.changedAt.set(`${collection}|${id}`, this.seq)
        return row
    }

    private remove(collection: string, id: string) {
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

    // The expanded nodes of notes rows, for the notes' paths, read from the newest state.
    private notesExpanded(rows: readonly Row[]) {
        const comments = this.commentsOf(rows)
        return [
            { path: 'author', collection: AUTHORS, rows: this.authorsOf(rows) },
            { path: 'comments_via_note', collection: COMMENTS, rows: comments, capped: [] },
            { path: 'comments_via_note.author', collection: AUTHORS, rows: this.authorsOf(comments) },
        ]
    }

    private expandedOf(sub: ServerSub, rows: readonly Row[]) {
        if (sub.kind === 'notes') {
            return { expanded: this.notesExpanded(rows) }
        }
        return sub.expand.includes('author') ? { expanded: [{ path: 'author', collection: AUTHORS, rows: this.authorsOf(rows) }] } : {}
    }

    private collectionOf(sub: ServerSub): string {
        return sub.kind === 'notes' ? NOTES : sub.collection
    }

    // The row is in the subscription for the commit `seq`: a value of a key set is live only after its answer.
    private member(sub: ServerSub, collection: string, row: Row | undefined, seq: number): boolean {
        if (row === undefined || this.collectionOf(sub) !== collection) {
            return false
        }
        if (sub.kind === 'notes') {
            return true
        }
        const liveAfter = sub.values.get(String(row[sub.field]))
        return liveAfter !== undefined && seq > liveAfter
    }

    // The rows of `values` now, and (with `since`) only those that changed after it, with the deletes: every row that
    // changed after `since` and that is not under `values` now. The client may hold such a row from a later frame,
    // so the server cannot leave out a row that came in and left after `since`.
    private answerRows(collection: string, inSet: (row: Row) => boolean, since: number | undefined): { rows: Row[]; deletes: string[] } {
        const changed = (id: string) => since === undefined || (this.changedAt.get(`${collection}|${id}`) ?? 0) > since
        const rows = [...this.table(collection).values()].filter((row) => inSet(row) && changed(String(row.id)))
        const deletes =
            since === undefined
                ? []
                : [...this.changedAt.keys()]
                      .filter((key) => key.startsWith(`${collection}|`))
                      .map((key) => key.slice(collection.length + 1))
                      .filter((id) => {
                          const row = this.table(collection).get(id)
                          return changed(id) && (row === undefined || !inSet(row))
                      })
        return { rows, deletes }
    }

    // `since` is used only on a resumed socket, or when it is at or above the `seq` of `ready` (Session::resume_from).
    private resumeFrom(since: number | undefined): number | undefined {
        return since !== undefined && (this.resumed || since >= this.readySeq) ? since : undefined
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

    /** Reads the oldest client frame, when the connection reads (see `reading`). */
    answerOne() {
        if (!this.reading) {
            return
        }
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
            this.pending = { kind: 'sub', frame: { ...frame, id: frame.id } }
        } else if (frame.t === 'keys' && frame.sub !== undefined) {
            const sub = this.subs.get(frame.sub)
            if (sub === undefined || sub.kind !== 'keys') {
                return
            }
            const added = frame.add ?? []
            const removed = frame.remove ?? []
            // `rate_limited` changes nothing; `storage` applies the removes and not the adds.
            const refused = added.length > 0 ? this.refusal(true) : null
            if (refused === 'rate_limited') {
                this.emit({ t: 'error', code: refused, message: 'refused for a time', id: frame.sub, n: frame.n })
                return
            }
            // The values of `add` that are not in the set after the remove (KeySet::plan); the remove applies at once.
            const fresh = added.filter((value) => !sub.values.has(value) || removed.includes(value))
            for (const value of removed) {
                sub.values.delete(value)
            }
            if (refused !== null) {
                this.emit({ t: 'error', code: refused, message: 'refused for a time', id: frame.sub, n: frame.n })
                return
            }
            if (added.length === 0) {
                return
            }
            if (fresh.length === 0) {
                this.emit({ t: 'keyed', sub: frame.sub, n: frame.n, seq: this.lastHandled, values: [], rows: [], full: true })
                return
            }
            this.pending = { kind: 'keys', sub: frame.sub, n: frame.n, values: fresh, since: frame.since }
        } else if (frame.t === 'unsub' && frame.id !== undefined) {
            this.subs.delete(frame.id)
        }
    }

    /**
     * The pending query reads the newest state and is answered. Before the read, the connection took some of the
     * commits that wait (the oldest ones): they are queued, and the client frames wait until they are handled.
     */
    finishPending() {
        const pending = this.pending
        if (pending === null) {
            return
        }
        const taken = Math.floor(this.pick() * (this.commits.length + 1))
        for (const commit of this.commits.slice(0, taken)) {
            commit.queued = true
        }
        this.pending = null
        this.seen.keyedAnswers += pending.kind === 'keys' ? 1 : 0
        if (pending.kind === 'sub') {
            const { frame } = pending
            const sub: ServerSub =
                frame.keys === undefined
                    ? { kind: 'notes', synced: this.seq }
                    : {
                          kind: 'keys',
                          synced: this.seq,
                          collection: String(frame.collection),
                          field: frame.keys.field,
                          expand: frame.expand ?? [],
                          values: new Map(frame.keys.values.map((value) => [value, this.seq])),
                          unsettled: [],
                      }
            const collection = this.collectionOf(sub)
            const since = this.resumeFrom(frame.since)
            const { rows, deletes } = this.answerRows(collection, (row) => sub.kind === 'notes' || sub.values.has(String(row[sub.field])), since)
            if (sub.kind === 'keys' && this.tooManyRows(sub.values.size, rows.length)) {
                // The server keeps nothing for the id; the `keys` frames behind it get no answer here.
                this.emit({ t: 'error', code: 'too_many_rows', message: 'too many rows', id: frame.id, limit: 'answer' })
                return
            }
            this.subs.set(frame.id, sub)
            if (since === undefined) {
                this.emit({ t: 'snapshot', sub: frame.id, rows, seq: this.seq, ...this.expandedOf(sub, rows) }, this.seq)
            } else {
                this.seen.deltas += 1
                this.emit({ t: 'delta', sub: frame.id, since, rows, deletes, seq: this.seq, ...this.expandedOf(sub, rows) }, this.seq)
            }
            return
        }
        const sub = this.subs.get(pending.sub)
        if (sub === undefined || sub.kind !== 'keys') {
            return
        }
        // A `since` above the last handled commit gets the full answer: a commit that is still to be handled can
        // have moved a row into a new value at or below `since`, and a delta from `since` does not hold that row.
        const ahead = pending.since !== undefined && pending.since > this.lastHandled
        if (ahead) {
            this.seen.aheadFull += 1
        }
        const since = ahead ? undefined : this.resumeFrom(pending.since)
        const values = new Set(pending.values)
        const { rows, deletes } = this.answerRows(sub.collection, (row) => values.has(String(row[sub.field])), since)
        if (this.tooManyRows(values.size, rows.length)) {
            // The remove of the frame stays applied; no value joins.
            this.emit({ t: 'error', code: 'too_many_rows', message: 'too many rows', id: pending.sub, n: pending.n, limit: 'answer' })
            return
        }
        for (const value of pending.values) {
            sub.values.set(value, this.seq)
        }
        sub.unsettled.push({ seq: this.seq, ids: new Set(rows.map((row) => String(row.id))) })
        sub.unsettled = sub.unsettled.filter((answer) => answer.seq > this.lastHandled)
        const full = since === undefined
        if (!full) {
            this.seen.keyedDeltas += 1
        }
        this.emit({ t: 'keyed', sub: pending.sub, n: pending.n, seq: this.seq, values: pending.values, rows, ...(full ? {} : { deletes }), full, ...this.expandedOf(sub, rows) }, this.seq)
    }

    // An answer of more than ANSWER_ROWS rows for more than one value is refused with `too_many_rows`, as the real
    // server refuses an answer over its row limit. One value is never refused here: the model's truth has no refused
    // value (the FakeSocket tests of key-subscriptions cover that case).
    private tooManyRows(values: number, rows: number): boolean {
        if (values > 1 && rows > ANSWER_ROWS) {
            this.seen.rowRefusals += 1
            return true
        }
        return false
    }

    /** The connection handles its oldest commit: the frames of each subscription, then the `commit` marker. */
    handleCommit() {
        if (!this.behind) {
            return
        }
        const commit = this.commits.shift() as Unhandled
        const frames: object[] = []
        let prefetched = false
        for (const [wireId, sub] of this.subs) {
            if (commit.seq <= sub.synced) {
                this.seen.syncedSkips += 1
                continue
            }
            for (const { collection, id, old, row } of commit.changes) {
                if (sub.kind === 'keys' && sub.unsettled.some((answer) => answer.seq >= commit.seq && answer.ids.has(id))) {
                    this.seen.keyedSkips += 1
                    continue
                }
                const had = this.member(sub, collection, old, commit.seq)
                const has = this.member(sub, collection, row, commit.seq)
                if (has && row !== undefined) {
                    const broken = commit.broken && collection === NOTES
                    const sent = broken ? Object.fromEntries(Object.entries(row).filter(([field]) => field !== '_version')) : row
                    // The prefetch reads the newest state when the connection handles the commit.
                    const expanded = this.expandedOf(sub, [row])
                    prefetched ||= 'expanded' in expanded
                    frames.push({ t: 'change', sub: wireId, seq: commit.seq, event: had ? 'update' : 'insert', row: sent, ...expanded })
                    // Now and then the version before it follows on the same subscription: a frame older than one
                    // applied. For a key subscription only when both versions have the same key value: a newer frame
                    // that takes the row out of the client's set leaves no stored version for the rule.
                    const sameValue = sub.kind === 'notes' || old?.[sub.field] === row[sub.field]
                    if (old !== undefined && sameValue && !broken && this.pick() < 0.15) {
                        this.seen.stale += 1
                        frames.push({ t: 'change', sub: wireId, seq: commit.seq, event: 'update', row: old, ...this.expandedOf(sub, [old]) })
                    }
                } else if (had) {
                    if (sub.kind === 'keys') {
                        this.seen.keyDeletes += 1
                    }
                    frames.push({ t: 'change', sub: wireId, seq: commit.seq, event: 'delete', id })
                }
            }
        }
        for (const sub of this.subs.values()) {
            if (sub.kind === 'keys') {
                sub.unsettled = sub.unsettled.filter((answer) => answer.seq > commit.seq)
            }
        }
        frames.push({ t: 'commit', seq: commit.seq })
        this.lastHandled = commit.seq
        this.outbox.push({ seq: commit.seq, read: prefetched ? this.seq : commit.seq, frames, commit: true })
    }

    /** One random change in one commit; with `down`, the socket is closed and the connection gets no commit. */
    change(down = false) {
        this.seq += 1
        const changes: CommitChange[] = []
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
            changes.push({ collection, id, old, row: this.table(collection).get(id) })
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
        // The connection takes the commit later: while a query is pending it queues it (see `finishPending`).
        this.commits.push({ seq: this.seq, changes, broken, queued: false })
    }

    /** The socket is replaced: the server forgets its subscriptions and the frames and commits that it did not handle. */
    replace(socket: FakeSocket, resumed: boolean) {
        this.socket = socket
        this.subs.clear()
        this.inbox.length = 0
        this.outbox.length = 0
        this.commits.length = 0
        this.pending = null
        this.read = 0
        this.lastHandled = this.seq
        this.readySeq = this.seq
        this.resumed = resumed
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
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => protocolErrors.push(error.code), random: () => 0.5, pingAfterMs: 1e9 })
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
        // The open key loads of the join, recorded at TanStack DB's boundary (as in tests/keys-property.test.ts): what
        // core asked the authors to load (`_sync.loadSubset`) and has not unloaded (`_sync.unloadSubset`) in the
        // current sync run. The client under test does not write this record.
        const openLoads = new Map<object, { values: readonly unknown[]; generation: number }>()
        const authorsSync = authors._sync
        const loadSubset = authorsSync.loadSubset.bind(authorsSync)
        const unloadSubset = authorsSync.unloadSubset.bind(authorsSync)
        authorsSync.loadSubset = (options) => {
            const key = keyLoadOf(options.where)
            if (key !== null) {
                server.seen.joinLoads += 1
                openLoads.set(options, { values: key.values, generation: authorsSync.getSyncRunGeneration() })
            }
            return loadSubset(options)
        }
        authorsSync.unloadSubset = (options) => {
            openLoads.delete(options)
            unloadSubset(options)
        }
        const joinKeys = () =>
            new Set(
                [...openLoads.values()]
                    .filter((open) => open.generation === authorsSync.getSyncRunGeneration())
                    .flatMap((open) => open.values)
                    .filter((value): value is string => typeof value === 'string')
            )
        // The expansion of the notes, and a join of the notes with their authors (its loads go to the authors' key set).
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: notes.fetchRelations('author', 'comments_via_note', 'comments_via_note.author') })
                .join({ author: authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, author: note.author, name: author?.name }))
        )
        // The subscriber of a mounted component: with none, TanStack DB cleans the query up after its gcTime (5000 ms),
        // at a time that only the clock fixes.
        const subscription = query.subscribeChanges(() => {})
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
            expect(filing.consistencyProblems(), `seed ${seed}`).toEqual([])
        }
        const drain = async () => {
            for (;;) {
                await idle()
                if (server.lagging) {
                    server.deliver()
                } else if (server.asking) {
                    server.finishPending()
                } else if (server.reading && (!server.behind || pick() < 0.5)) {
                    // A client frame and a commit that the connection did not queue come in either order.
                    server.answerOne()
                } else if (server.behind) {
                    server.handleCommit()
                } else if (sendStateOf(connection).timers > 0) {
                    // A refused frame goes again after its wait: RATE_RETRY_MS, longer after a repeated `storage`
                    // (STORAGE_RETRY_ATTEMPTS). The next armed timer of the connection runs.
                    server.retries = 0
                    vi.advanceTimersToNextTimer()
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
            // A change can come while frames of the client wait, and the connection handles its commits and reads the
            // client's frames some steps later, in the order of the real server. Its frames go out some steps late.
            if (roll < 0.05) {
                reconnect(pick() < 0.5)
            } else if (roll < 0.1) {
                server.retries = 0
                vi.advanceTimersByTime(RATE_RETRY_MS)
            } else if (server.lagging && roll < 0.3) {
                server.deliver(1 + Math.floor(pick() * 2))
            } else if (server.asking && roll < 0.4) {
                server.finishPending()
            } else if (server.behind && roll < 0.55) {
                server.handleCommit()
            } else if (server.reading && roll < 0.7) {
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
        const expected = server.truth(joinKeys())
        subscription.unsubscribe()
        await query.cleanup()
        await drain()
        // The end of the query lets go of everything: no row and no server subscription stays, and no internal record
        // of the client holds anything.
        // Also no frame waits in the send queue and no timer of the connection is armed (fix pass 2, F9).
        const records = {
            ...filing.leftovers(),
            ...sendStateOf(connection),
            written: writtenSizeOf(notes) + writtenSizeOf(comments) + writtenSizeOf(authors),
        }
        const after = { notes: notes.size, comments: comments.size, authors: authors.size, subs: server.subs.size, records }
        const errors = protocolErrors.filter((code) => code !== 'handler_failed')
        const emptyRecords = { queued: 0, timers: 0, sets: 0, total: 0, loads: 0, valueOf: 0, rowsOf: 0, waiters: 0, skipped: 0, refused: 0, filedAt: 0, ledger: 0, waiting: 0, deferred: 0, keyParts: 0, written: 0 }
        return { expected: { ...expected, after: { notes: 0, comments: 0, authors: 0, subs: 0, records: emptyRecords }, errors: [] }, actual: { ...actual, after, errors }, seen: server.seen }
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
