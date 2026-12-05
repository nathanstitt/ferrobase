// A seeded model test of the filings at the collection level (spec section 11): a fake server on a fake socket holds
// random notes and authors, changes them at random, and answers the client's frames in a random order relative to
// the changes. After each step, when no frame waits, the stores must hold exactly the rows that the mounted queries
// reach through their paths, each at its newest version.

import { createLiveQueryCollection, eq } from '@tanstack/db'
import { afterEach, describe, expect, it } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, type Row } from '../src/index.ts'
import { registryOf } from '../src/registry.ts'
import { type FakeSocket, fakeSockets, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { testId } from './helpers.ts'

const NOTES = 'expand/notes'
const AUTHORS = 'expand/authors'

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
    id?: string
    sub?: string
    collection?: string
    keys?: { field: string; values: string[] }
    n?: number
    add?: string[]
    remove?: string[]
}

const AUTHOR_IDS = ['a0', 'a1', 'a2', 'a3', 'a4', 'a5'].map(testId)
const NOTE_IDS = ['n0', 'n1', 'n2', 'n3', 'n4', 'n5'].map(testId)

/** The fake server: the rows, the notes' subscriptions and the authors' key subscriptions of one socket. */
class FakeServer {
    seq = 1
    readonly authors = new Map<string, Row>()
    readonly notes = new Map<string, Row>()
    // The wire ids of the notes' subscriptions with `expand: ['author']` (or none).
    readonly noteSubs = new Map<string, boolean>()
    // The values of each key subscription of the authors, as the server holds them.
    readonly keySets = new Map<string, Set<string>>()
    private read = 0
    // Client frames that the server has not read yet.
    readonly inbox: Frame[] = []

    constructor(
        private readonly socket: FakeSocket,
        private readonly pick: () => number
    ) {
        for (const id of AUTHOR_IDS) {
            this.authors.set(id, { id, name: `name ${id.slice(0, 4)}`, user: null, _version: 1 })
        }
        for (const id of NOTE_IDS.slice(0, 4)) {
            this.notes.set(id, this.noteRow(id, this.anyAuthor(), 1))
        }
    }

    private anyAuthor(): string | null {
        const index = Math.floor(this.pick() * (AUTHOR_IDS.length + 1))
        return AUTHOR_IDS[index] ?? null
    }

    private noteRow(id: string, author: string | null, version: number): Row {
        return { id, title: 'x', author, parent: null, _version: version }
    }

    private expandedOf(rows: readonly Row[]) {
        const ids = new Set(rows.map((row) => row.author).filter((value): value is string => typeof value === 'string'))
        return [{ path: 'author', collection: AUTHORS, rows: [...ids].flatMap((id) => [this.authors.get(id) ?? []].flat()) }]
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
        if (frame.t === 'sub' && frame.collection === NOTES && frame.id !== undefined) {
            const rows = [...this.notes.values()]
            this.noteSubs.set(frame.id, true)
            this.socket.receive({ t: 'snapshot', sub: frame.id, rows, seq: this.seq, expanded: this.expandedOf(rows) })
        } else if (frame.t === 'sub' && frame.collection === AUTHORS && frame.keys !== undefined && frame.id !== undefined) {
            const values = new Set(frame.keys.values)
            this.keySets.set(frame.id, values)
            this.socket.receive({ t: 'snapshot', sub: frame.id, rows: this.rowsOf(values), seq: this.seq })
        } else if (frame.t === 'keys' && frame.sub !== undefined) {
            const values = this.keySets.get(frame.sub)
            if (values === undefined) {
                return
            }
            for (const value of frame.remove ?? []) {
                values.delete(value)
            }
            const added = (frame.add ?? []).filter((value) => !values.has(value) || (frame.remove ?? []).includes(value))
            for (const value of added) {
                values.add(value)
            }
            if ((frame.add ?? []).length > 0) {
                this.socket.receive({ t: 'keyed', sub: frame.sub, n: frame.n, seq: this.seq, values: added, rows: this.rowsOf(new Set(added)), full: true })
            }
        } else if (frame.t === 'unsub' && frame.id !== undefined) {
            this.noteSubs.delete(frame.id)
            this.keySets.delete(frame.id)
        }
    }

    private rowsOf(values: ReadonlySet<string>): Row[] {
        return [...values].flatMap((value) => [this.authors.get(value) ?? []].flat())
    }

    /** One random change in one commit. */
    change() {
        this.seq += 1
        const seq = this.seq
        const roll = this.pick()
        if (roll < 0.5) {
            // A note: a new author link, an insert, or a delete.
            const id = NOTE_IDS[Math.floor(this.pick() * NOTE_IDS.length)] as string
            const old = this.notes.get(id)
            if (old !== undefined && this.pick() < 0.25) {
                this.notes.delete(id)
                for (const sub of this.noteSubs.keys()) {
                    this.socket.receive({ t: 'change', sub, seq, event: 'delete', id })
                }
            } else {
                const row = this.noteRow(id, this.anyAuthor(), (Number(old?._version) || 0) + 1)
                this.notes.set(id, row)
                for (const sub of this.noteSubs.keys()) {
                    this.socket.receive({ t: 'change', sub, seq, event: old === undefined ? 'insert' : 'update', row, expanded: this.expandedOf([row]) })
                }
            }
        } else {
            // An author: a new name.
            const id = AUTHOR_IDS[Math.floor(this.pick() * AUTHOR_IDS.length)] as string
            const old = this.authors.get(id) as Row
            const row = { ...old, name: `name ${seq}`, _version: Number(old._version) + 1 }
            this.authors.set(id, row)
            for (const [sub, values] of this.keySets) {
                if (values.has(id)) {
                    this.socket.receive({ t: 'change', sub, seq, event: 'update', row })
                }
            }
        }
        this.socket.receive({ t: 'commit', seq })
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

    async function run(seed: number) {
        const pick = random(seed)
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', userId: testId('alice'), webSocketFactory: fakes.factory, onProtocolError: () => {} })
        connections.push(connection)
        const socket = fakes.sockets[0] as FakeSocket
        socket.fireOpen()
        socket.receive(ready())
        const authors = createFerrobaseCollection({ connection, package: 'expand', collection: schema.authors })
        const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
        const server = new FakeServer(socket, pick)
        // The expansion of the notes, and a join of the notes with their authors (its loads go to the same key set).
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: notes.fetchRelations('author') })
                .join({ author: authors }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, author: note.author, name: author?.name }))
        )
        const loaded = query.preload()
        const drain = async () => {
            for (;;) {
                await settle()
                server.collect()
                if (server.inbox.length === 0) {
                    return
                }
                server.answerOne()
            }
        }
        await drain()
        await loaded
        for (let step = 0; step < 40; step += 1) {
            await settle()
            server.collect()
            // A change can come while frames of the client wait: the server reads them later.
            if (server.inbox.length > 0 && pick() < 0.5) {
                server.answerOne()
            } else {
                server.change()
            }
        }
        await drain()
        // An author is needed by a note's link, or by a lazy load of the join that TanStack DB has not given back yet
        // (core keeps the join's loads of old keys while the query lives); the ledger counts both.
        const reachable = new Set([...server.notes.values()].map((row) => row.author).filter((value): value is string => typeof value === 'string'))
        const set = registryOf(connection).filing.keySet({ address: AUTHORS, field: 'id', paths: [] })
        const needed = new Set(AUTHOR_IDS.filter((id) => set.ledger.count(id) > 0))
        const linked = [...reachable].every((id) => needed.has(id))
        const expected = {
            notes: Object.fromEntries([...server.notes].sort()),
            linked: true,
            authors: Object.fromEntries([...server.authors].filter(([id]) => needed.has(id)).sort()),
            shown: [...server.notes.values()].map((row) => [row.id, row.author === null ? null : server.authors.get(String(row.author))?.name]).sort(),
        }
        const plain = (collection: { state: Map<string, object> }) => Object.fromEntries([...collection.state].map(([id, row]) => [id, Object.fromEntries(Object.entries(row).filter(([field]) => !field.startsWith('$')))]).sort())
        const actual = {
            linked,
            notes: plain(notes),
            authors: plain(authors),
            shown: query.toArray.map((row) => [row.id, row.author === null ? null : (row.name ?? 'no author')]).sort(),
        }
        await query.cleanup()
        await drain()
        // The end of the query lets go of everything: no row and no server subscription stays.
        const after = { notes: notes.size, authors: authors.size, subs: server.noteSubs.size + server.keySets.size }
        return { expected: { ...expected, after: { notes: 0, authors: 0, subs: 0 } }, actual: { ...actual, after } }
    }

    it('the stores hold exactly the rows that the mounted queries reach, at their newest versions', async () => {
        for (let seed = 1; seed <= 60; seed += 1) {
            const { expected, actual } = await run(seed)
            expect({ seed, ...actual }).toEqual({ seed, ...expected })
        }
    })
})
