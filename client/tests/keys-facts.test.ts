// The facts about TanStack DB 1.0.0-rc.1.6 and about today's adapter that Part B (key subscriptions)
// depends on (spec docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md, section 17, items 4
// to 12; item 3 is about SQLite: crates/ferrobase-data/tests/key_facts.rs; the server half of item 7 is in
// crates/ferrobase-sync/tests/sub_queries.rs). Each test asserts what the code DOES today, also where
// that is not what the spec wants. The answers are in section 17 of the spec, "Answers (Part B, found
// 2026-12-04)".
//
// The first part makes TanStack DB collections in `on-demand` mode with the settings of the adapter, as
// tests/expand-facts.test.ts does. Each `loadSubset` records its options, whether its signal aborted, and
// each `unloadSubset`; a load answers from an in-memory table, or with `true`, or waits until the test
// releases or rejects it. The second part runs today's adapter on a fake socket, so that every frame and
// its order is exact.

import {
    and,
    BasicIndex,
    createCollection,
    createLiveQueryCollection,
    DuplicateKeySyncError,
    eq,
    IR,
    inArray,
    type LoadSubsetOptions,
    toArray,
} from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, type FerrobaseError, RATE_RETRY_MS, type Row } from '../src/index.ts'
import { SubsetRows } from '../src/subset-rows.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { nameOf, testId, untilChanged } from './helpers.ts'

interface Note {
    id: string
    title: string
    author: string | null
}

interface Author {
    id: string
    name: string
}

interface Comment {
    id: string
    note: string
    body: string
}

type Tree = { ref: string } | { val: unknown } | { [name: string]: Tree[] }

/** A value with each test id in it (also in a list) given as its name. */
function named(value: unknown): unknown {
    if (typeof value === 'string') return nameOf(value)
    return Array.isArray(value) ? value.map(named) : value
}

/** An expression as a JSON tree: `{ref: 'author'}`, `{val: 'a1'}`, `{in: [..]}`. */
function tree(expression: IR.BasicExpression): Tree {
    if (expression.type === 'ref') {
        return { ref: expression.path.join('.') }
    }
    if (expression.type === 'val') {
        return { val: named(expression.value) }
    }
    return { [expression.name]: expression.args.map(tree) }
}

/** What one `loadSubset` call receives, as JSON; a key that is `undefined` is left out. */
function recorded(options: LoadSubsetOptions): unknown {
    return JSON.parse(
        JSON.stringify({
            where: options.where ? tree(options.where) : undefined,
            orderBy: options.orderBy?.map((clause) => ({ expression: tree(clause.expression), direction: clause.compareOptions.direction })),
            limit: options.limit,
            offset: options.offset,
            cursor: options.cursor !== undefined,
        })
    )
}

/** The `where` of a load as one line, with each test id given as its name: `in(author, [a1,a2])`. */
function line(options: LoadSubsetOptions): string {
    const print = (expression: IR.BasicExpression): string => {
        if (expression.type === 'ref') return expression.path.join('.')
        if (expression.type === 'val') return JSON.stringify(named(expression.value)).replaceAll('"', '')
        return `${expression.name}(${expression.args.map(print).join(', ')})`
    }
    const parts = [options.where ? print(options.where) : 'no where']
    if (options.orderBy) parts.push(`orderBy ${options.orderBy.map((clause) => `${print(clause.expression)} ${clause.compareOptions.direction}`).join(', ')}`)
    if (options.limit !== undefined) parts.push(`limit ${options.limit}`)
    if (options.offset !== undefined) parts.push(`offset ${options.offset}`)
    if (options.cursor !== undefined) parts.push('cursor')
    return parts.join('; ')
}

/** The value of an expression for a row, for the operators that these loads use. */
function evaluate(expression: IR.BasicExpression, row: object): unknown {
    if (expression.type === 'ref') {
        return (row as Record<string, unknown>)[expression.path[expression.path.length - 1] ?? '']
    }
    if (expression.type === 'val') {
        return expression.value
    }
    const args = expression.args.map((argument) => evaluate(argument, row))
    const [a, b] = args
    switch (expression.name) {
        case 'eq':
            return a === b
        case 'and':
            return args.every(Boolean)
        case 'in':
            return Array.isArray(b) && b.includes(a)
        default:
            throw new Error(`the fake table cannot evaluate "${expression.name}"`)
    }
}

interface Handles {
    begin: (options?: { snapshot?: boolean }) => void
    truncate: () => void
    write: (message: { type: 'insert' | 'update'; value: object } | { type: 'delete'; key: string }) => void
    commit: () => unknown
}

interface Settings {
    /** `table` (default): the rows that match, after a microtask. `true`: nothing to load. `hold`: the load waits for the test. `reject`: the load rejects. */
    answer?: 'table' | 'true' | 'hold' | 'reject'
    gcTime?: number
}

/** A load that waits for the test (`answer: 'hold'`). */
interface Held {
    options: LoadSubsetOptions
    /** Writes the rows of the table that match, then resolves the load. */
    release(): Promise<void>
    reject(error: Error): void
}

/** An on-demand collection whose `loadSubset` and `unloadSubset` record what they receive. */
function recordingCollection<R extends { id: string }>(id: string, rows: readonly R[], settings: Settings = {}) {
    const table = [...rows]
    const events: string[] = []
    const options: LoadSubsetOptions[] = []
    const held: Held[] = []
    // The waits of `heldCount`: each resolves when `held` has its count.
    const heldWaiters = new Set<{ count: number; resolve: () => void }>()
    const pending = new Set<Promise<void>>()
    // The loads that wait for the test (`hold`).
    const waiting = new Set<Promise<void>>()
    let syncCalls = 0
    let handles: Handles | undefined
    let answer = settings.answer ?? 'table'
    const collection = createCollection<R, string>({
        id,
        getKey: (row) => row.id,
        syncMode: 'on-demand',
        defaultStringCollation: { stringSort: 'lexical' },
        autoIndex: 'eager',
        defaultIndexType: BasicIndex,
        ...(settings.gcTime === undefined ? {} : { gcTime: settings.gcTime }),
        sync: {
            sync: ({ begin, write, commit, markReady, truncate }) => {
                syncCalls += 1
                const run = syncCalls
                handles = { begin, truncate, write: write as Handles['write'], commit }
                markReady()
                const writeMatching = async (load: LoadSubsetOptions) => {
                    const fresh = table.filter((row) => (load.where === undefined || Boolean(evaluate(load.where, row))) && !collection.has(row.id))
                    if (fresh.length === 0) return
                    begin()
                    for (const row of fresh) {
                        write({ type: 'insert', value: row })
                    }
                    await commit()
                }
                return {
                    loadSubset: (load) => {
                        options.push(load)
                        const index = options.length - 1
                        events.push(`run ${run} load ${index}: ${line(load)}`)
                        load.signal?.addEventListener('abort', () => events.push(`run ${run} abort ${index}`))
                        if (answer === 'true') return true
                        if (answer === 'reject') return Promise.reject(new Error(`load ${index} failed`))
                        let done: Promise<void>
                        if (answer === 'hold') {
                            done = new Promise<void>((resolve, reject) => {
                                held.push({
                                    options: load,
                                    release: async () => {
                                        await writeMatching(load)
                                        resolve()
                                    },
                                    reject,
                                })
                                for (const waiter of [...heldWaiters]) {
                                    if (held.length >= waiter.count) {
                                        heldWaiters.delete(waiter)
                                        waiter.resolve()
                                    }
                                }
                            })
                            waiting.add(done)
                        } else {
                            done = Promise.resolve().then(() => writeMatching(load))
                        }
                        pending.add(done)
                        const settle = () => {
                            pending.delete(done)
                            waiting.delete(done)
                        }
                        void done.then(settle, settle)
                        return done
                    },
                    unloadSubset: (load) => {
                        events.push(`run ${run} unload ${options.indexOf(load)}`)
                    },
                    cleanup: () => {
                        events.push(`run ${run} cleanup`)
                    },
                }
            },
        },
    })

    return {
        collection,
        events,
        options,
        held,
        /** Resolves when `count` loads are held: at once, or at the load that makes the count. */
        heldCount: (count: number) =>
            held.length >= count ? Promise.resolve() : new Promise<void>((resolve) => heldWaiters.add({ count, resolve })),
        table,
        syncCalls: () => syncCalls,
        setAnswer(next: Settings['answer']) {
            answer = next ?? 'table'
        },
        /** The `where` of each load, one line each. */
        loads: () => options.map(line),
        handles(): Handles {
            if (handles === undefined) throw new Error(`the sync of ${id} has not started`)
            return handles
        },
        /**
         * Waits until no load is in flight (but the held ones) and one macrotask turn starts no new load. A claim
         * that "no load comes" in this file holds for that one turn only: it is not shown by an event.
         */
        async idle(): Promise<void> {
            for (;;) {
                const before = options.length
                const running = [...pending].filter((load) => !waiting.has(load))
                await Promise.all(running.map((load) => load.catch(() => undefined)))
                await new Promise((resolve) => setTimeout(resolve, 0))
                if (options.length === before && [...pending].every((load) => waiting.has(load))) {
                    return
                }
            }
        },
        /** The server sends rows (inserts or updates) in one store transaction. */
        send(...rows: R[]) {
            const { begin, write, commit } = this.handles()
            begin()
            for (const row of rows) {
                write({ type: collection.has(row.id) ? 'update' : 'insert', value: row })
            }
            return commit()
        },
    }
}

const AUTHORS: Author[] = [
    { id: testId('a1'), name: 'Ann' },
    { id: testId('a2'), name: 'Bo' },
    { id: testId('a3'), name: 'Cy' },
]

/** 4 notes: two by `a1`, one by `a2`, one with no author. */
function notes(): Note[] {
    return [
        { id: testId('n1'), title: 'one', author: testId('a1') },
        { id: testId('n2'), title: 'two', author: testId('a2') },
        { id: testId('n3'), title: 'three', author: testId('a1') },
        { id: testId('n4'), title: 'four', author: null },
    ]
}

/** 3 comments on `n1`, 1 on `n2`. */
function comments(): Comment[] {
    return [
        { id: testId('c1'), note: testId('n1'), body: 'x' },
        { id: testId('c2'), note: testId('n1'), body: 'y' },
        { id: testId('c3'), note: testId('n1'), body: 'z' },
        { id: testId('c4'), note: testId('n2'), body: 'w' },
    ]
}

/** Fills a collection's store through its own sync, as rows that no load asked for. */
function prefill<R extends { id: string }>(source: ReturnType<typeof recordingCollection<R>>, rows: R[]) {
    source.collection.startSyncImmediate()
    const { begin, write, commit } = source.handles()
    begin()
    for (const row of rows) {
        write({ type: 'insert', value: row })
    }
    commit()
}

let warnings: string[] = []

beforeEach(() => {
    warnings = []
    vi.spyOn(console, 'warn').mockImplementation((...parts: unknown[]) => {
        warnings.push(parts.map(String).join(' '))
    })
})

afterEach(() => {
    vi.restoreAllMocks()
    // No test of this file expects a warning of TanStack DB: a new one fails the test.
    expect(warnings).toEqual([])
})

describe('items 6 and 8: the where of a lazy load (rc.1.6)', () => {
    it('rc.1.6: a join whose lazy side is a subquery with its own where gets and(<where>, in(key, values)), the where first', async () => {
        const noteSource = recordingCollection('k8-sub-notes', notes())
        const authorSource = recordingCollection('k8-sub-authors', AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join(
                    { author: q.from({ author: authorSource.collection }).where(({ author }) => eq(author.name, 'Ann')) },
                    ({ note, author }) => eq(note.author, author.id),
                    'left'
                )
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.name ?? null]))).toEqual({ n1: 'Ann', n2: null, n3: 'Ann', n4: null })
        expect({ notes: noteSource.loads(), authors: authorSource.loads() }).toMatchInlineSnapshot(`
          {
            "authors": [
              "and(eq(name, Ann), in(id, [a1,a2]))",
            ],
            "notes": [
              "no where",
            ],
          }
        `)
        expect(recorded(authorSource.options[0] as LoadSubsetOptions)).toMatchInlineSnapshot(`
          {
            "cursor": false,
            "where": {
              "and": [
                {
                  "eq": [
                    {
                      "ref": "name",
                    },
                    {
                      "val": "Ann",
                    },
                  ],
                },
                {
                  "in": [
                    {
                      "ref": "id",
                    },
                    {
                      "val": [
                        "a1",
                        "a2",
                      ],
                    },
                  ],
                },
              ],
            },
          }
        `)
        await view.cleanup()
    })

    it('rc.1.6: a where on the joined alias after a left join does not reach the lazy load', async () => {
        const noteSource = recordingCollection('k8-top-notes', notes())
        const authorSource = recordingCollection('k8-top-authors', AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'left')
                .where(({ author }) => eq(author?.name, 'Ann'))
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(view.toArray.map((row) => nameOf(row.id)).sort()).toEqual(['n1', 'n3'])
        expect({ notes: noteSource.loads(), authors: authorSource.loads() }).toMatchInlineSnapshot(`
          {
            "authors": [
              "in(id, [a1,a2])",
            ],
            "notes": [
              "no where",
            ],
          }
        `)
        await view.cleanup()
    })

    it('rc.1.6: an include with a second condition gets and(<condition>, in(note, values)), the condition first', async () => {
        const noteSource = recordingCollection('k8-inc-notes', notes())
        const commentSource = recordingCollection('k8-inc-comments', comments())
        const view = createLiveQueryCollection((q) =>
            q.from({ note: noteSource.collection }).select(({ note }) => ({
                id: note.id,
                comments: toArray(q.from({ comment: commentSource.collection }).where(({ comment }) => and(eq(comment.note, note.id), eq(comment.body, 'x')))),
            }))
        )
        await view.preload()
        await noteSource.idle()
        await commentSource.idle()
        expect(Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.comments.map((comment) => nameOf(comment.id))]))).toEqual({
            n1: ['c1'],
            n2: [],
            n3: [],
            n4: [],
        })
        expect(commentSource.loads()).toMatchInlineSnapshot(`
          [
            "and(eq(body, x), in(note, [n1,n2,n3,n4]))",
          ]
        `)
        await view.cleanup()
    })

    it('rc.1.6: an include with two where calls gets the same load as one and()', async () => {
        const noteSource = recordingCollection('k8-inc2-notes', notes())
        const commentSource = recordingCollection('k8-inc2-comments', comments())
        const view = createLiveQueryCollection((q) =>
            q.from({ note: noteSource.collection }).select(({ note }) => ({
                id: note.id,
                comments: toArray(
                    q
                        .from({ comment: commentSource.collection })
                        .where(({ comment }) => eq(comment.note, note.id))
                        .where(({ comment }) => eq(comment.body, 'x'))
                ),
            }))
        )
        await view.preload()
        await noteSource.idle()
        await commentSource.idle()
        expect(commentSource.loads()).toMatchInlineSnapshot(`
          [
            "and(eq(body, x), in(note, [n1,n2,n3,n4]))",
          ]
        `)
        await view.cleanup()
    })

    it('rc.1.6: one key is in(key, [value]), never eq, for a join, an include and the growth of a join', async () => {
        const oneNote = [{ id: testId('n1'), title: 'one', author: testId('a1') }]
        const noteSource = recordingCollection('k8-one-notes', oneNote)
        const authorSource = recordingCollection('k8-one-authors', AUTHORS)
        const commentSource = recordingCollection('k8-one-comments', comments())
        const joined = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await joined.preload()
        await authorSource.idle()
        const included = createLiveQueryCollection((q) =>
            q.from({ note: noteSource.collection }).select(({ note }) => ({
                id: note.id,
                comments: toArray(q.from({ comment: commentSource.collection }).where(({ comment }) => eq(comment.note, note.id))),
            }))
        )
        await included.preload()
        await commentSource.idle()
        // The author of the one note changes to a key that is not loaded: one more load of one key.
        await noteSource.send({ id: testId('n1'), title: 'one', author: testId('a2') })
        await authorSource.idle()
        expect(joined.toArray.map((row) => row.name)).toEqual(['Bo'])
        expect({ authors: authorSource.loads(), comments: commentSource.loads() }).toMatchInlineSnapshot(`
          {
            "authors": [
              "in(id, [a1])",
              "in(id, [a2])",
            ],
            "comments": [
              "in(note, [n1])",
            ],
          }
        `)
        await joined.cleanup()
        await included.cleanup()
    })

    it('rc.1.6: an include over 150 parents gets one in() of 150 values', async () => {
        const many = Array.from({ length: 150 }, (_, index) => ({ id: testId(`n${index}`), title: `t${index}`, author: null }))
        const noteSource = recordingCollection('k8-150-notes', many)
        const commentSource = recordingCollection<Comment>('k8-150-comments', [])
        const view = createLiveQueryCollection((q) =>
            q.from({ note: noteSource.collection }).select(({ note }) => ({
                id: note.id,
                comments: toArray(q.from({ comment: commentSource.collection }).where(({ comment }) => eq(comment.note, note.id))),
            }))
        )
        await view.preload()
        await noteSource.idle()
        await commentSource.idle()
        expect(commentSource.options.length).toBe(1)
        const where = tree((commentSource.options[0] as LoadSubsetOptions).where as IR.BasicExpression) as { in: [Tree, { val: string[] }] }
        expect(Object.keys(where)).toEqual(['in'])
        expect(where.in[0]).toEqual({ ref: 'note' })
        // The values are exactly the 150 parent ids (given as their names by `tree`), each once.
        expect([...where.in[1].val].sort()).toEqual(many.map((note) => nameOf(note.id)).sort())
        await view.cleanup()
    })

    it('rc.1.6: an inner join with the main store larger: the joined side loads with no where and the main side is lazy', async () => {
        const noteSource = recordingCollection<Note>('k8-inner-big-notes', [])
        const authorSource = recordingCollection<Author>('k8-inner-big-authors', AUTHORS)
        prefill(noteSource, notes())
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'inner')
                .select(({ note, author }) => ({ id: note.id, name: author.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(view.toArray.map((row) => nameOf(row.id)).sort()).toEqual(['n1', 'n2', 'n3'])
        expect({ notes: noteSource.loads(), authors: authorSource.loads() }).toMatchInlineSnapshot(`
          {
            "authors": [
              "no where",
            ],
            "notes": [
              "in(author, [a1,a2,a3])",
            ],
          }
        `)
        await view.cleanup()
    })

    it('rc.1.6: an inner join with the joined store larger: the main side loads with no where and the joined side is lazy', async () => {
        const noteSource = recordingCollection<Note>('k8-inner-small-notes', notes())
        const authorSource = recordingCollection<Author>('k8-inner-small-authors', [])
        prefill(authorSource, AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'inner')
                .select(({ note, author }) => ({ id: note.id, name: author.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(view.toArray.map((row) => nameOf(row.id)).sort()).toEqual(['n1', 'n2', 'n3'])
        expect({ notes: noteSource.loads(), authors: authorSource.loads() }).toMatchInlineSnapshot(`
          {
            "authors": [
              "in(id, [a1,a2])",
            ],
            "notes": [
              "no where",
            ],
          }
        `)
        await view.cleanup()
    })

    it('rc.1.6: an inner join with two empty stores: the joined side loads with no where and the main side is lazy', async () => {
        const noteSource = recordingCollection<Note>('k8-inner-empty-notes', notes())
        const authorSource = recordingCollection<Author>('k8-inner-empty-authors', AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'inner')
                .select(({ note, author }) => ({ id: note.id, name: author.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(view.toArray.map((row) => nameOf(row.id)).sort()).toEqual(['n1', 'n2', 'n3'])
        expect({ notes: noteSource.loads(), authors: authorSource.loads() }).toMatchInlineSnapshot(`
          {
            "authors": [
              "no where",
            ],
            "notes": [
              "in(author, [a1,a2,a3])",
            ],
          }
        `)
        await view.cleanup()
    })

    it('rc.1.6: an inner join with stores of the same size: the joined side loads with no where and the main side is lazy', async () => {
        const noteSource = recordingCollection<Note>('k8-inner-same-notes', [])
        const authorSource = recordingCollection<Author>('k8-inner-same-authors', [])
        prefill(noteSource, notes().slice(0, 3))
        prefill(authorSource, AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'inner')
                .select(({ note, author }) => ({ id: note.id, name: author.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(view.toArray.map((row) => nameOf(row.id)).sort()).toEqual(['n1', 'n2', 'n3'])
        expect({ notes: noteSource.loads(), authors: authorSource.loads() }).toMatchInlineSnapshot(`
          {
            "authors": [
              "no where",
            ],
            "notes": [
              "in(author, [a1,a2,a3])",
            ],
          }
        `)
        await view.cleanup()
    })

    it('rc.1.6: a joined subquery with orderBy and limit loads its window and then its tie with no key; no in() comes', async () => {
        const noteSource = recordingCollection('k8-win-notes', notes())
        const authorSource = recordingCollection('k8-win-authors', AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join(
                    {
                        author: q
                            .from({ author: authorSource.collection })
                            .orderBy(({ author }) => author.name)
                            .limit(1),
                    },
                    ({ note, author }) => eq(note.author, author.id),
                    'left'
                )
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect({ notes: noteSource.loads(), authors: authorSource.loads(), shown: view.toArray.map((row) => `${nameOf(row.id)}:${row.name ?? '-'}`).sort() }).toMatchInlineSnapshot(`
          {
            "authors": [
              "no where; orderBy name asc; limit 1; offset 0",
              "eq(name, Ann)",
            ],
            "notes": [
              "no where",
            ],
            "shown": [
              "n1:Ann",
              "n2:-",
              "n3:Ann",
              "n4:-",
            ],
          }
        `)
        await view.cleanup()
    })

    it('rc.1.6: an include with orderBy and limit loads in(note, values) with no order and no limit', async () => {
        const noteSource = recordingCollection('k8-incwin-notes', notes())
        const commentSource = recordingCollection('k8-incwin-comments', comments())
        const view = createLiveQueryCollection((q) =>
            q.from({ note: noteSource.collection }).select(({ note }) => ({
                id: note.id,
                comments: toArray(
                    q
                        .from({ comment: commentSource.collection })
                        .where(({ comment }) => eq(comment.note, note.id))
                        .orderBy(({ comment }) => comment.body)
                        .limit(1)
                ),
            }))
        )
        await view.preload()
        await noteSource.idle()
        await commentSource.idle()
        expect({
            comments: commentSource.loads(),
            shown: Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.comments.map((comment) => comment.body)])),
        }).toMatchInlineSnapshot(`
          {
            "comments": [
              "in(note, [n1,n2,n3,n4])",
            ],
            "shown": {
              "n1": [
                "x",
              ],
              "n2": [
                "w",
              ],
              "n3": [],
              "n4": [],
            },
          }
        `)
        await view.cleanup()
    })
})

/** A left join of notes to authors on note.author = author.id. */
function joinOf(noteSource: { collection: ReturnType<typeof recordingCollection<Note>>['collection'] }, authorSource: { collection: ReturnType<typeof recordingCollection<Author>>['collection'] }) {
    return createLiveQueryCollection((q) =>
        q
            .from({ note: noteSource.collection })
            .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'left')
            .select(({ note, author }) => ({ id: note.id, name: author?.name }))
    )
}

/** Starts a live query with a subscriber and returns its log of changes, as `<type> <key>`. */
function watched<T extends object>(view: { subscribeChanges(callback: (changes: { type: string; key: string | number; value: T }[]) => void, options?: { includeInitialState?: boolean }): { unsubscribe(): void } }) {
    const log: string[] = []
    const subscription = view.subscribeChanges(
        (changes) => {
            for (const change of changes) {
                log.push(`${change.type} ${String(change.key).replace(/0[0-9A-F]{25}/g, nameOf)}`)
            }
        },
        { includeInitialState: true }
    )
    return { log, subscription }
}

describe('item 9: the paths on which rc.1.6 ends a load, and if unloadSubset runs', () => {
    it('rc.1.6: unmount while the lazy load waits: the signal aborts and unloadSubset runs at once; a late answer still writes its rows', async () => {
        const noteSource = recordingCollection('k9-unmount-notes', notes())
        const authorSource = recordingCollection('k9-unmount-authors', AUTHORS, { answer: 'hold' })
        const view = joinOf(noteSource, authorSource)
        const { subscription } = watched(view)
        await authorSource.heldCount(1)
        subscription.unsubscribe()
        await view.cleanup()
        authorSource.events.push(`after cleanup: ${authorSource.collection.size} authors in the store`)
        await authorSource.held[0]?.release()
        authorSource.events.push(`after the late answer: ${authorSource.collection.size} authors in the store`)
        expect(authorSource.events).toMatchInlineSnapshot(`
          [
            "run 1 load 0: in(id, [a1,a2])",
            "run 1 abort 0",
            "run 1 unload 0",
            "after cleanup: 0 authors in the store",
            "after the late answer: 2 authors in the store",
          ]
        `)
    })

    it('rc.1.6: unmount after the lazy load settled: unloadSubset runs once for each load, with the same options object', async () => {
        const noteSource = recordingCollection('k9-settled-notes', notes())
        const authorSource = recordingCollection('k9-settled-authors', AUTHORS)
        const view = joinOf(noteSource, authorSource)
        await view.preload()
        await authorSource.idle()
        noteSource.send({ id: testId('n5'), title: 'five', author: testId('a3') })
        await authorSource.idle()
        await view.cleanup()
        expect(authorSource.events).toMatchInlineSnapshot(`
          [
            "run 1 load 0: in(id, [a1,a2])",
            "run 1 load 1: in(id, [a3])",
            "run 1 abort 0",
            "run 1 abort 1",
            "run 1 unload 0",
            "run 1 unload 1",
          ]
        `)
    })

    it('rc.1.6: a parent row that changes its key: a load of the new key, then the load of the old key is aborted and unloaded at once', async () => {
        const noteSource = recordingCollection<Note>('k9-change-notes', [{ id: testId('n1'), title: 'one', author: testId('a1') }])
        const authorSource = recordingCollection('k9-change-authors', AUTHORS)
        const view = joinOf(noteSource, authorSource)
        await view.preload()
        await authorSource.idle()
        await noteSource.send({ id: testId('n1'), title: 'one', author: testId('a2') })
        await authorSource.idle()
        authorSource.events.push(`before unmount: ${authorSource.collection.size} authors in the store`)
        await view.cleanup()
        expect(authorSource.events).toMatchInlineSnapshot(`
          [
            "run 1 load 0: in(id, [a1])",
            "run 1 load 1: in(id, [a2])",
            "run 1 abort 0",
            "run 1 unload 0",
            "before unmount: 2 authors in the store",
            "run 1 abort 1",
            "run 1 unload 1",
          ]
        `)
    })

    it('rc.1.6: a changed query, with the release path of useLiveQuery: the new query loads first, then the old query is collected and its load is aborted and unloaded', async () => {
        // useLiveQuery of react-db rc.1.6 makes its live queries with a gcTime of 1 ms (from its source,
        // DEFAULT_GC_TIME_MS); a changed query makes a new live query in the render, and the old one is
        // collected when its last subscriber is gone. The value a2 is in both queries.
        const noteSource = recordingCollection('k9-requery-notes', notes())
        const first = createLiveQueryCollection({ query: (q) => q.from({ note: noteSource.collection }).where(({ note }) => inArray(note.author, [testId('a1'), testId('a2')])), gcTime: 1 })
        const firstWatch = watched(first)
        await first.preload()
        await noteSource.idle()
        firstWatch.subscription.unsubscribe()
        const second = createLiveQueryCollection({ query: (q) => q.from({ note: noteSource.collection }).where(({ note }) => inArray(note.author, [testId('a2'), testId('a3')])), gcTime: 1 })
        const secondWatch = watched(second)
        await second.preload()
        await new Promise<void>((resolve) => {
            if (first.status === 'cleaned-up') resolve()
            else first.once('status:cleaned-up', () => resolve())
        })
        noteSource.events.push(`old query ${first.status}; new query shows ${second.toArray.map((row) => nameOf(row.id)).sort().join(' ')}`)
        secondWatch.subscription.unsubscribe()
        await second.cleanup()
        expect({ loads: noteSource.events, newQuery: secondWatch.log }).toMatchInlineSnapshot(`
          {
            "loads": [
              "run 1 load 0: in(author, [a1,a2])",
              "run 1 load 1: in(author, [a2,a3])",
              "run 1 abort 0",
              "run 1 unload 0",
              "old query cleaned-up; new query shows n2",
              "run 1 abort 1",
              "run 1 unload 1",
            ],
            "newQuery": [
              "insert n2",
            ],
          }
        `)
    })

    it('rc.1.6: a truncate while a load waits aborts that load and loads the same demand again in the same run', async () => {
        const noteSource = recordingCollection('k9-truncate-notes', notes())
        const authorSource = recordingCollection('k9-truncate-authors', AUTHORS, { answer: 'hold' })
        const view = joinOf(noteSource, authorSource)
        const { subscription } = watched(view)
        await authorSource.heldCount(1)
        const { begin, truncate, commit } = authorSource.handles()
        begin()
        truncate()
        await commit()
        await authorSource.heldCount(2)
        await authorSource.held[1]?.release()
        await authorSource.idle()
        authorSource.events.push(`shown: ${view.toArray.map((row) => `${nameOf(row.id)}:${row.name ?? '-'}`).sort().join(' ')}`)
        subscription.unsubscribe()
        await view.cleanup()
        expect(authorSource.events).toMatchInlineSnapshot(`
          [
            "run 1 load 0: in(id, [a1,a2])",
            "run 1 abort 0",
            "run 1 unload 0",
            "run 1 load 1: in(id, [a1,a2])",
            "shown: n1:Ann n2:Bo n3:Ann n4:-",
            "run 1 abort 1",
            "run 1 unload 1",
          ]
        `)
    })

    it('rc.1.6: cleanup of a source is refused while a live query has a subscriber; with none it cleans the sync run, aborts the loads and calls no unloadSubset', async () => {
        const noteSource = recordingCollection('k9-gc-notes', notes())
        const authorSource = recordingCollection('k9-gc-authors', AUTHORS)
        const view = joinOf(noteSource, authorSource)
        const { subscription } = watched(view)
        await view.preload()
        await authorSource.idle()
        const attempt = () =>
            authorSource.collection.cleanup().then(
                () => 'cleaned',
                (error: Error) => error.name
            )
        const errors: string[] = []
        vi.spyOn(console, 'error').mockImplementation((...parts: unknown[]) => {
            errors.push(parts.map(String).join(' '))
        })
        authorSource.events.push(`cleanup with a subscriber: ${await attempt()}`)
        subscription.unsubscribe()
        authorSource.events.push(`cleanup with no subscriber: ${await attempt()}`)
        authorSource.events.push(`authors ${authorSource.collection.status} with ${authorSource.collection.size} rows; query ${view.status}`)
        await view.cleanup()
        authorSource.events.push('query cleaned up')
        expect(errors).toEqual([expect.stringMatching(/^\[Live Query Error\] Source collection 'k9-gc-authors' was manually cleaned up while live query '[^']+' depends on it\./)])
        expect(authorSource.events).toMatchInlineSnapshot(`
          [
            "run 1 load 0: in(id, [a1,a2])",
            "cleanup with a subscriber: CollectionStateError",
            "run 1 abort 0",
            "run 1 cleanup",
            "cleanup with no subscriber: cleaned",
            "authors cleaned-up with 0 rows; query crashed",
            "query cleaned up",
          ]
        `)
    })

    it('rc.1.6: reload() of a source while a live query reads it: a new sync run, the old run cleaned, the demand loaded again; the old loads are never unloaded', async () => {
        const noteSource = recordingCollection('k9-reload-notes', notes())
        const authorSource = recordingCollection('k9-reload-authors', AUTHORS)
        const view = joinOf(noteSource, authorSource)
        const { subscription } = watched(view)
        await view.preload()
        await authorSource.idle()
        authorSource.events.push(`before reload: ${authorSource.collection.size} authors, sync runs ${authorSource.syncCalls()}`)
        await authorSource.collection.reload()
        await authorSource.idle()
        authorSource.events.push(`after reload: ${authorSource.collection.size} authors, sync runs ${authorSource.syncCalls()}, status ${authorSource.collection.status}`)
        subscription.unsubscribe()
        await view.cleanup()
        expect(authorSource.events).toMatchInlineSnapshot(`
          [
            "run 1 load 0: in(id, [a1,a2])",
            "before reload: 2 authors, sync runs 1",
            "run 1 cleanup",
            "run 1 abort 0",
            "run 2 load 1: in(id, [a1,a2])",
            "after reload: 2 authors, sync runs 2, status ready",
            "run 2 abort 1",
            "run 2 unload 1",
          ]
        `)
    })

    it('rc.1.6: reload() while a lazy load waits: the waiting load is aborted and never unloaded, and the new run loads the demand again', async () => {
        const noteSource = recordingCollection('k9-reloadwait-notes', notes())
        const authorSource = recordingCollection('k9-reloadwait-authors', AUTHORS, { answer: 'hold' })
        const view = joinOf(noteSource, authorSource)
        const { subscription } = watched(view)
        await authorSource.heldCount(1)
        const reloaded = authorSource.collection.reload()
        await authorSource.heldCount(2)
        await authorSource.held[1]?.release()
        await reloaded
        await authorSource.held[0]?.release()
        authorSource.events.push(`shown: ${view.toArray.map((row) => `${nameOf(row.id)}:${row.name ?? '-'}`).sort().join(' ')}`)
        subscription.unsubscribe()
        await view.cleanup()
        expect(authorSource.events).toMatchInlineSnapshot(`
          [
            "run 1 load 0: in(id, [a1,a2])",
            "run 1 cleanup",
            "run 1 abort 0",
            "run 2 load 1: in(id, [a1,a2])",
            "shown: n1:Ann n2:Bo n3:Ann n4:-",
            "run 2 abort 1",
            "run 2 unload 1",
          ]
        `)
    })
})

describe('item 10: a live query after a rejected first load (rc.1.6)', () => {
    // TanStack DB reports the failed load with console.error; the tests keep each message and assert it.
    let errors: string[] = []
    beforeEach(() => {
        errors = []
        vi.spyOn(console, 'error').mockImplementation((...parts: unknown[]) => {
            errors.push(parts.map(String).join(' '))
        })
    })

    it('rc.1.6: a rejected first load leaves the live query in error; later sync rows reach the store but not the query; reload() of the query recovers', async () => {
        const noteSource = recordingCollection('k10-notes', notes(), { answer: 'reject' })
        const view = createLiveQueryCollection((q) => q.from({ note: noteSource.collection }).where(({ note }) => eq(note.author, testId('a1'))))
        const { log } = watched(view)
        const preloaded = await view.preload().then(
            () => 'resolved',
            (error: Error) => `rejected: ${error.message}`
        )
        const steps: string[] = [`preload ${preloaded}; query ${view.status}; source ${noteSource.collection.status}`]
        noteSource.setAnswer('table')
        await noteSource.send({ id: testId('n1'), title: 'one', author: testId('a1') })
        steps.push(`after a sync write: store ${noteSource.collection.size}, query ${view.status} with ${view.size} rows`)
        await view.reload()
        await noteSource.idle()
        steps.push(`after reload(): query ${view.status} with ${view.size} rows`)
        expect(errors).toEqual(['[Live Query Error] Initial subset load failed: load 0 failed'])
        expect({ steps, loads: noteSource.events, log }).toMatchInlineSnapshot(`
          {
            "loads": [
              "run 1 load 0: eq(author, a1)",
              "run 1 abort 0",
              "run 1 unload 0",
              "run 1 load 1: eq(author, a1)",
            ],
            "log": [
              "insert n1",
              "insert n3",
            ],
            "steps": [
              "preload rejected: load 0 failed; query error; source ready",
              "after a sync write: store 1, query error with 0 rows",
              "after reload(): query ready with 2 rows",
            ],
          }
        `)
        await view.cleanup()
    })

    it('rc.1.6: a rejected lazy load of a join leaves the live query in error with its rows; it then shows no new parent row and asks for no load', async () => {
        const noteSource = recordingCollection('k10-join-notes', notes())
        const authorSource = recordingCollection('k10-join-authors', AUTHORS, { answer: 'reject' })
        const view = joinOf(noteSource, authorSource)
        const { log } = watched(view)
        const preloaded = await view.preload().then(
            () => 'resolved',
            (error: Error) => `rejected: ${error.message}`
        )
        const steps: string[] = [`preload ${preloaded}; query ${view.status} with ${view.size} rows; authors ${authorSource.collection.status}`]
        authorSource.setAnswer('table')
        await noteSource.send({ id: testId('n5'), title: 'five', author: testId('a3') })
        await authorSource.idle()
        steps.push(`after a new parent row: ${noteSource.collection.size} notes in the store; query ${view.status}, shown ${view.toArray.map((row) => `${nameOf(row.id)}:${row.name ?? '-'}`).sort().join(' ')}`)
        expect(errors).toEqual([expect.stringMatching(/^\[Live Query Error\] Subset demand '[^']+' failed: load 0 failed$/)])
        expect({ steps, loads: authorSource.events, log }).toMatchInlineSnapshot(`
          {
            "loads": [
              "run 1 load 0: in(id, [a1,a2])",
            ],
            "log": [
              "insert ["n1",null]",
              "insert ["n3",null]",
              "insert ["n2",null]",
              "insert ["n4",null]",
            ],
            "steps": [
              "preload rejected: load 0 failed; query error with 4 rows; authors ready",
              "after a new parent row: 5 notes in the store; query error, shown n1:- n2:- n3:- n4:-",
            ],
          }
        `)
        await view.cleanup()
    })
})

describe('item 11: a restarted sync run and the DuplicateKeySyncError (rc.1.6)', () => {
    it('rc.1.6: after reload() the rows stay; an insert of a kept row in the new run throws DuplicateKeySyncError and is dropped; an update does not', async () => {
        const authorSource = recordingCollection<Author>('k11-dup-authors', [])
        prefill(authorSource, AUTHORS)
        const hold = authorSource.collection.subscribeChanges(() => {}, { includeInitialState: false })
        await authorSource.collection.reload()
        const { begin, write, commit } = authorSource.handles()
        const steps: string[] = [`after reload: ${authorSource.collection.size} authors, sync runs ${authorSource.syncCalls()}`]
        begin()
        try {
            write({ type: 'insert', value: { id: testId('a1'), name: 'Ann again' } })
            steps.push('insert of a kept row: accepted')
        } catch (error) {
            steps.push(`insert of a kept row: ${error instanceof DuplicateKeySyncError ? 'DuplicateKeySyncError' : String(error)}`)
        }
        try {
            write({ type: 'update', value: { id: testId('a2'), name: 'Bo again' } })
            steps.push('update of a kept row: accepted')
        } catch (error) {
            steps.push(`update of a kept row: ${(error as Error).name}`)
        }
        await commit()
        steps.push(`names: ${authorSource.collection.toArray.map((row) => row.name).sort().join(', ')}`)
        expect(steps).toMatchInlineSnapshot(`
          [
            "after reload: 3 authors, sync runs 2",
            "insert of a kept row: DuplicateKeySyncError",
            "update of a kept row: accepted",
            "names: Ann, Bo again, Cy",
          ]
        `)
        hold.unsubscribe()
    })
})

describe('item 12: an optimistic insert and the settle of its write (rc.1.6)', () => {
    /** A collection whose `onInsert` waits for the test; a sync write comes from the test too. */
    function optimistic(id: string) {
        let settle: (() => void) | undefined
        let handles: Handles | undefined
        const collection = createCollection<Author, string>({
            id,
            getKey: (row) => row.id,
            syncMode: 'on-demand',
            sync: {
                sync: ({ begin, write, commit, markReady, truncate }) => {
                    handles = { begin, truncate, write: write as Handles['write'], commit }
                    markReady()
                    return { loadSubset: () => true }
                },
            },
            onInsert: () =>
                new Promise<void>((resolve) => {
                    settle = resolve
                }),
        })
        const log: string[] = []
        collection.subscribeChanges(
            (changes) => {
                for (const change of changes) log.push(`${change.type} ${nameOf(String(change.key))} ${change.value.name}`)
            },
            { includeInitialState: true }
        )
        const sync = (row: Author) => {
            if (!handles) throw new Error('no sync')
            handles.begin()
            handles.write({ type: 'insert', value: row })
            return handles.commit()
        }
        return { collection, log, sync, settle: () => settle?.() }
    }

    it('rc.1.6: a write that settles before its sync row arrives: the row leaves the store at the settle and comes back with the sync write', async () => {
        const { collection, log, sync, settle } = optimistic('k12-late')
        const tx = collection.insert({ id: testId('a9'), name: 'Ida' })
        settle()
        await tx.when('settled')
        log.push(`settled: ${collection.size} rows`)
        await sync({ id: testId('a9'), name: 'Ida' })
        log.push(`synced: ${collection.size} rows`)
        expect(log).toMatchInlineSnapshot(`
          [
            "insert a9 Ida",
            "delete a9 Ida",
            "settled: 0 rows",
            "insert a9 Ida",
            "synced: 1 rows",
          ]
        `)
    })

    it('rc.1.6: a sync row that arrives while the write persists: it shows at the settle, and the row never leaves', async () => {
        const { collection, log, sync, settle } = optimistic('k12-early')
        const tx = collection.insert({ id: testId('a9'), name: 'Ida' })
        const receipt = sync({ id: testId('a9'), name: 'Ida (server)' })
        log.push(`sync committed while persisting: receipt ${receipt === true ? 'true' : 'a promise'}`)
        settle()
        await tx.when('settled')
        await receipt
        log.push(`settled: ${collection.size} rows`)
        expect(log).toMatchInlineSnapshot(`
          [
            "insert a9 Ida",
            "sync committed while persisting: receipt a promise",
            "update a9 Ida (server)",
            "settled: 1 rows",
          ]
        `)
    })
})

const AUTHORS_ADDRESS = 'expand/authors'

interface SubFrame {
    t: 'sub'
    id: string
    collection: string
    where: unknown
    since?: number
}

const authorRow = (name: string, version: number, label = name.toUpperCase()): Row => ({ id: testId(name), name: label, user: null, _version: version })

/** The rows of a collection's store, as `<name>:<label>:v<version>`, in key order. */
function storeOf(collection: { toArray: readonly object[] }): string[] {
    return (collection.toArray as Row[]).map((row) => `${nameOf(String(row.id))}:${String(row.name)}:v${String(row._version)}`).sort()
}

describe('today\'s adapter on a fake socket', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    function setup() {
        const fakes = fakeSockets()
        const reported: FerrobaseError[] = []
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, onProtocolError: (error) => reported.push(error) })
        connections.push(connection)
        const socket = (): FakeSocket => {
            const found = fakes.sockets.at(-1)
            if (!found) throw new Error('no socket')
            return found
        }
        socket().fireOpen()
        socket().receive(ready())
        const authors = createFerrobaseCollection({ connection, package: 'expand', collection: schema.authors })
        const subs = () => socket().frames().filter((frame) => frame.t === 'sub') as unknown as SubFrame[]
        /** The next `sub` that the client sends after the frames that it sent so far. */
        const nextSub = () => socket().sentFrame((frame) => frame.t === 'sub', socket().sent.length) as unknown as Promise<SubFrame>
        const sent = () => socket().frames().map((frame) => `${frame.t} ${frame.id ?? ''}`.trim())
        // Every change of the store, in order.
        const log: string[] = []
        authors.subscribeChanges((changes) => {
            for (const change of changes) log.push(`store ${change.type} ${nameOf(String(change.key))}`)
        })
        return { connection, socket, authors, subs, nextSub, sent, reported, log }
    }

    type Setup = ReturnType<typeof setup>

    /** A live query of every author; it answers its `sub` with `rows` and returns the query and its sub. */
    async function allAuthors(s: Setup, rows: Row[], seq = 1, gcTime?: number) {
        const subSent = s.nextSub()
        const query = createLiveQueryCollection({ query: (q) => q.from({ author: s.authors }), ...(gcTime === undefined ? {} : { gcTime }) })
        const loaded = query.preload()
        const sub = await subSent
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows, seq })
        await loaded
        return { query, sub }
    }

    it('item 4, the version rule: a change whose _version is lower than the stored one does not replace the stored row', async () => {
        const s = setup()
        const { query, sub } = await allAuthors(s, [authorRow('a1', 3, 'Ann v3')])
        s.socket().receive({ t: 'change', sub: sub.id, seq: 2, event: 'update', row: authorRow('a1', 2, 'Ann v2') })
        s.socket().receive({ t: 'commit', seq: 2 })
        // Frames apply in order: when the insert of a2 is in the store, the update of a1 was applied before it.
        s.socket().receive({ t: 'change', sub: sub.id, seq: 3, event: 'insert', row: authorRow('a2', 1, 'Bob v1') })
        s.socket().receive({ t: 'commit', seq: 3 })
        await untilChanged([s.authors], () => storeOf(s.authors).length === 2)
        expect(storeOf(s.authors)).toEqual(['a1:Ann v3:v3', 'a2:Bob v1:v1'])
        expect(s.reported).toEqual([])
        await query.cleanup()
    })

    it('item 4, the version rule: a second snapshot with a lower _version does not replace the stored row', async () => {
        const s = setup()
        const first = await allAuthors(s, [authorRow('a1', 3, 'Ann v3')])
        const subSent = s.nextSub()
        const other = createLiveQueryCollection((q) => q.from({ author: s.authors }).where(({ author }) => eq(author.id, testId('a1'))))
        const loaded = other.preload()
        s.socket().receive({ t: 'snapshot', sub: (await subSent).id, rows: [authorRow('a1', 1, 'Ann v1')], seq: 1 })
        await loaded
        expect(storeOf(s.authors)).toEqual(['a1:Ann v3:v3'])
        await other.cleanup()
        await first.query.cleanup()
    })

    it('item 4, the version rule: SubsetRows writes no row whose _version is lower than the stored one', () => {
        const stored = authorRow('a1', 3)
        const rows = new SubsetRows((id) => (id === stored.id ? stored : undefined))
        rows.applySnapshot('a', [stored])
        expect(rows.applyUpdate('a', authorRow('a1', 2))).toEqual([])
        expect(rows.applySnapshot('b', [authorRow('a1', 1)])).toEqual([])
    })

    it('item 5, today: unloadSubset has no grace time: at the end of the live query the unsub goes out and the rows leave, with no timer', async () => {
        const s = setup()
        const { query, sub } = await allAuthors(s, [authorRow('a1', 1)])
        vi.useFakeTimers()
        try {
            await query.cleanup()
            // No timer ran: the frames and the store changes happened in the cleanup itself.
            expect({ sent: s.sent().slice(-1), store: storeOf(s.authors), log: s.log }).toEqual({
                sent: [`unsub ${sub.id}`],
                store: [],
                log: ['store insert a1', 'store delete a1'],
            })
        } finally {
            vi.useRealTimers()
        }
    })

    it('item 11, today: a remount that subscribes before the old live query is collected keeps the rows and sends no second sub', async () => {
        const s = setup()
        // The gcTime of useLiveQuery (react-db rc.1.6, DEFAULT_GC_TIME_MS) is 1 ms.
        const first = await allAuthors(s, [authorRow('a1', 1)], 1, 1)
        const firstWatch = first.query.subscribeChanges(() => {})
        firstWatch.unsubscribe()
        const second = createLiveQueryCollection({ query: (q) => q.from({ author: s.authors }), gcTime: 1 })
        const { log } = watched(second)
        await second.preload()
        await new Promise<void>((resolve) => {
            if (first.query.status === 'cleaned-up') resolve()
            else first.query.once('status:cleaned-up', () => resolve())
        })
        expect({ subs: s.subs().length, sent: s.sent().filter((frame) => frame.startsWith('unsub')), store: s.log, query: log }).toMatchInlineSnapshot(`
          {
            "query": [
              "insert a1",
            ],
            "sent": [],
            "store": [
              "store insert a1",
            ],
            "subs": 1,
          }
        `)
        await second.cleanup()
    })

    it('item 11, today: a remount after the old live query was collected: the row leaves the store, a new sub goes out, and the new query shows the row only at its snapshot', async () => {
        const s = setup()
        const first = await allAuthors(s, [authorRow('a1', 1)], 1, 1)
        await first.query.cleanup()
        const subSent = s.nextSub()
        const second = createLiveQueryCollection({ query: (q) => q.from({ author: s.authors }), gcTime: 1 })
        const { log } = watched(second)
        await subSent
        expect(s.subs().length).toBe(2)
        log.push(`before the snapshot: ${second.size} rows`)
        s.socket().receive({ t: 'snapshot', sub: (s.subs().at(-1) as SubFrame).id, rows: [authorRow('a1', 1)], seq: 1 })
        await second.preload()
        expect({ sent: s.sent().filter((frame) => !frame.startsWith('hello')).map((frame) => frame.split(' ')[0]), store: s.log, query: log }).toMatchInlineSnapshot(`
          {
            "query": [
              "before the snapshot: 0 rows",
              "insert a1",
            ],
            "sent": [
              "sub",
              "unsub",
              "sub",
            ],
            "store": [
              "store insert a1",
              "store delete a1",
              "store insert a1",
            ],
          }
        `)
        await second.cleanup()
    })

    it('item 11, after Task 9: reload() of an adapter collection: a new sync run sends a new sub; its snapshot writes the kept row as an update with the newest version, no error; the row leaves when the query ends', async () => {
        const s = setup()
        const { query, sub } = await allAuthors(s, [authorRow('a1', 1)])
        const watch = query.subscribeChanges(() => {})
        const subSent = s.nextSub()
        const reloaded = s.authors.reload()
        await subSent
        expect(s.subs().length).toBe(2)
        const steps: string[] = [`after reload(): sent ${s.sent().filter((frame) => !frame.startsWith('hello')).join(', ').replaceAll(sub.id, 'first').replaceAll((s.subs().at(-1) as SubFrame).id, 'second')}`]
        s.socket().receive({ t: 'snapshot', sub: (s.subs().at(-1) as SubFrame).id, rows: [authorRow('a1', 2, 'Ann v2')], seq: 2 })
        const outcome = await reloaded.then(
            () => 'resolved',
            (error: Error) => `rejected: ${error.name}`
        )
        steps.push(`reload ${outcome}; store ${storeOf(s.authors).join(' ')}; collection ${s.authors.status}; query ${query.status}`)
        steps.push(`reported: ${s.reported.map((error) => `${error.code} (${/DuplicateKeySync|already exists|duplicate/i.test(error.message) ? 'a duplicate key' : 'another cause'})`).join(', ') || 'nothing'}`)
        watch.unsubscribe()
        await query.cleanup()
        steps.push(`after the query ended: store ${storeOf(s.authors).join(' ') || 'empty'}; sent ${s.sent().filter((frame) => frame.startsWith('unsub')).length} unsub`)
        expect({ steps, store: s.log }).toMatchInlineSnapshot(`
          {
            "steps": [
              "after reload(): sent sub first, unsub first, sub second",
              "reload resolved; store a1:Ann v2:v2; collection ready; query ready",
              "reported: nothing",
              "after the query ended: store empty; sent 2 unsub",
            ],
            "store": [
              "store insert a1",
              "store update a1",
              "store delete a1",
            ],
          }
        `)
    })

    it('item 12, today: an insert whose commit settles with no change of its row: the row leaves the store until a later frame brings it', async () => {
        const s = setup()
        const { query, sub } = await allAuthors(s, [])
        const tx = s.authors.insert({ id: testId('a9'), name: 'Ida', user: null })
        const write = (await s.socket().sentFrame((frame) => frame.t === 'write')) as { id: string }
        s.socket().receive({ t: 'writeResult', id: write.id, ok: true, seq: 2 })
        s.socket().receive({ t: 'commit', seq: 2 })
        await tx.when('settled')
        s.log.push(`settled: ${s.authors.size} rows`)
        s.socket().receive({ t: 'change', sub: sub.id, seq: 3, event: 'insert', row: { id: testId('a9'), name: 'Ida', user: null, _version: 1 } })
        s.socket().receive({ t: 'commit', seq: 3 })
        await untilChanged([s.authors], () => s.authors.size === 1)
        expect(s.log).toMatchInlineSnapshot(`
          [
            "store insert a9",
            "store delete a9",
            "settled: 0 rows",
            "store insert a9",
          ]
        `)
        await query.cleanup()
    })
})

describe('item 7: the order of frames that the client sends, today', () => {
    const connections: Connection[] = []

    beforeEach(() => {
        vi.useFakeTimers()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    const NOOP = { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {} }
    const insertOps = (name: string) => [{ op: 'insert' as const, collection: 'notes/notes', row: { id: testId(name), title: 'x' } as Row }]

    function open() {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, random: () => 0.5, now: () => Date.now(), onProtocolError: () => {} })
        connections.push(connection)
        const socket = () => fakes.sockets[0] as FakeSocket
        socket().fireOpen()
        return { connection, socket }
    }

    /** `sub <where title>` or `write <row name>` for each frame after `hello`. */
    function described(socket: FakeSocket): string[] {
        return socket
            .frames()
            .slice(1)
            .map((frame) => {
                const message = frame as unknown as { t: string; where?: { title: { _eq: string } }; ops?: { row: Row }[] }
                if (message.t === 'sub') return `sub ${message.where?.title._eq}`
                if (message.t === 'write') return `write ${nameOf(String(message.ops?.[0]?.row.id))}`
                return message.t
            })
    }

    it('sendPaced, today: with no token, a sub and a write wait in one queue and leave in the order that they were made', async () => {
        const { connection, socket } = open()
        // A burst of 2 gives a capacity of 1 token, which hello takes; 1 frame a second (0.8 with the margin).
        socket().receive(ready(0, 'a'.repeat(32), false, { ...LIMITS, rateBurst: 2, ratePerSecond: 1 }))
        connection.subscribe('notes/notes', { where: { eq: [{ field: 'title' }, { value: 'A' }] } }, NOOP)
        void connection.write(insertOps('w1')).catch(() => undefined)
        connection.subscribe('notes/notes', { where: { eq: [{ field: 'title' }, { value: 'B' }] } }, NOOP)
        void connection.write(insertOps('w2')).catch(() => undefined)
        expect(described(socket())).toEqual([])
        await vi.advanceTimersByTimeAsync(10_000)
        expect(described(socket())).toEqual(['sub A', 'write w1', 'sub B', 'write w2'])
    })

    it('sendPaced, today: a sub refused with rate_limited goes out again with a new id after the frames that were sent after it', async () => {
        const { connection, socket } = open()
        socket().receive(ready())
        connection.subscribe('notes/notes', { where: { eq: [{ field: 'title' }, { value: 'A' }] } }, NOOP)
        connection.subscribe('notes/notes', { where: { eq: [{ field: 'title' }, { value: 'B' }] } }, NOOP)
        const [first] = socket().frames().filter((frame) => frame.t === 'sub')
        socket().receive({ t: 'error', id: first?.id, code: 'rate_limited', message: 'slow down' })
        await vi.advanceTimersByTimeAsync(RATE_RETRY_MS)
        const subs = socket().frames().filter((frame) => frame.t === 'sub')
        expect(described(socket())).toEqual(['sub A', 'sub B', 'sub A'])
        expect(subs[2]?.id).not.toBe(first?.id)
    })
})
