// The facts about TanStack DB 1.0.0-rc.1.6 that sync part 2b-2 (expand) depends on (spec
// docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md, section 13, item 3, facts X1 to X5 and X8;
// fact X6 is a tsc measure, fact X7 is about SQLite: crates/ferrobase-data/tests/sqlite_facts.rs).
//
// Each test makes TanStack DB collections in `on-demand` mode with the settings of the adapter (lexical text
// order, `autoIndex: 'eager'` with `BasicIndex`). Each `loadSubset` records what it receives, as JSON with
// each expression printed as a tree, and answers from an in-memory table (or with `true`, "nothing to load").
// The tests assert the recorded JSON, so that a later release candidate shows each change.

import {
    BasicIndex,
    createCollection,
    createLiveQueryCollection,
    eq,
    IR,
    type LoadSubsetOptions,
    materialize,
    toArray,
} from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nameOf, testId } from './helpers.ts'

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
    author: string
    body: string
}

/** The subscription that core passes to `loadSubset` (the type is not exported by name). */
type CollectionSubscription = NonNullable<LoadSubsetOptions['subscription']>

type Tree = { ref: string } | { val: unknown } | { [name: string]: Tree[] }

/** A value with each test id in it (also in a list) given as its name, so that a recorded load reads as the fixture. */
function named(value: unknown): unknown {
    if (typeof value === 'string') return nameOf(value)
    return Array.isArray(value) ? value.map(named) : value
}

/** A text with each test id in it given as its name. */
function namedText(text: string): string {
    return text.replace(/0[0-9A-F]{25}/g, nameOf)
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
            orderBy: options.orderBy?.map((clause) => ({ expression: tree(clause.expression), ...clause.compareOptions })),
            limit: options.limit,
            offset: options.offset,
            cursor: options.cursor !== undefined,
            refetch: options.refetch,
            signal: options.signal !== undefined,
            subscription: options.subscription !== undefined,
        })
    )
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

/** The sync callbacks that a collection's `sync` received: a writer from outside the collection uses them. */
interface Handles {
    begin: () => void
    write: (message: { type: 'insert'; value: object } | { type: 'delete'; key: string }) => void
    commit: () => unknown
}

interface Settings {
    /** `table` (default): the rows that match, written after a microtask. `true`: the load answers `true` and writes nothing. */
    answer?: 'table' | 'true'
    gcTime?: number
    /** Called inside `loadSubset`, before it answers. */
    onLoad?: (options: LoadSubsetOptions) => void
}

/** An on-demand collection whose `loadSubset` records its options and answers from `table`. */
function recordingCollection<R extends { id: string }>(id: string, rows: readonly R[], settings: Settings = {}) {
    const table = [...rows]
    const loads: unknown[] = []
    const options: LoadSubsetOptions[] = []
    const pending = new Set<Promise<void>>()
    const held = new Set<string>()
    let syncCalls = 0
    let handles: Handles | undefined
    const collection = createCollection<R, string>({
        id,
        getKey: (row) => row.id,
        syncMode: 'on-demand',
        defaultStringCollation: { stringSort: 'lexical' },
        autoIndex: 'eager',
        defaultIndexType: BasicIndex,
        ...(settings.gcTime === undefined ? {} : { gcTime: settings.gcTime }),
        sync: {
            sync: ({ begin, write, commit, markReady }) => {
                syncCalls += 1
                handles = { begin, write: write as Handles['write'], commit }
                markReady()
                return {
                    loadSubset: (load) => {
                        loads.push(recorded(load))
                        options.push(load)
                        settings.onLoad?.(load)
                        if (settings.answer === 'true') {
                            return true
                        }
                        const done = Promise.resolve().then(async () => {
                            const fresh = table.filter((row) => (load.where === undefined || Boolean(evaluate(load.where, row))) && !held.has(row.id))
                            if (fresh.length === 0) {
                                return
                            }
                            begin()
                            for (const row of fresh) {
                                write({ type: 'insert', value: row })
                                held.add(row.id)
                            }
                            await commit()
                        })
                        pending.add(done)
                        void done.finally(() => pending.delete(done))
                        return done
                    },
                    unloadSubset: () => {},
                }
            },
        },
    })

    return {
        collection,
        loads,
        options,
        table,
        syncCalls: () => syncCalls,
        /** The callbacks of the running sync; throws when the sync has not started. */
        handles(): Handles {
            if (handles === undefined) {
                throw new Error(`the sync of ${id} has not started`)
            }
            return handles
        },
        /** Waits until no load is in flight and a macrotask turn starts no new load. */
        async idle(): Promise<void> {
            for (;;) {
                const before = loads.length
                await Promise.all(pending)
                await new Promise((resolve) => setTimeout(resolve, 0))
                if (pending.size === 0 && loads.length === before) {
                    return
                }
            }
        },
        /** The server sends a row (an insert), in one store transaction. */
        send(row: R) {
            const { begin, write, commit } = this.handles()
            begin()
            write({ type: 'insert', value: row })
            held.add(row.id)
            commit()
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

/** 3 comments on `n1`, 1 on `n2`, none on `n3` and `n4`. */
function comments(): Comment[] {
    return [
        { id: testId('c1'), note: testId('n1'), author: testId('a2'), body: 'x' },
        { id: testId('c2'), note: testId('n1'), author: testId('a3'), body: 'y' },
        { id: testId('c3'), note: testId('n1'), author: testId('a1'), body: 'z' },
        { id: testId('c4'), note: testId('n2'), author: testId('a1'), body: 'w' },
    ]
}

/** The values of an `in` of a recorded load, or of the `in` that is a conjunct of its top `and`. */
function inValues(load: unknown): unknown[] | undefined {
    const where = (load as { where?: Tree }).where
    const terms = where && 'and' in where ? (where.and as Tree[]) : where ? [where] : []
    for (const term of terms) {
        if ('in' in term) {
            const value = (term.in as Tree[])[1] as { val: unknown[] }
            return value.val
        }
    }
    return undefined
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

describe('fact X1: what loadSubset receives on the joined side', () => {
    it('a forward join (notes to authors on note.author = author.id): inArray(id, keys); growth asks for the new key only', async () => {
        const noteSource = recordingCollection('x1-f-notes', notes())
        const authorSource = recordingCollection('x1-f-authors', AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.name ?? null]))).toEqual({ n1: 'Ann', n2: 'Bo', n3: 'Ann', n4: null })
        expect(noteSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
            },
          ]
        `)
        expect(authorSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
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
            },
          ]
        `)

        // A new note with a new author: the demand grows by one key.
        noteSource.send({ id: testId('n5'), title: 'five', author: testId('a3') })
        await authorSource.idle()
        expect(view.toArray.find((row) => row.id === testId('n5'))?.name).toBe('Cy')
        expect(authorSource.loads.slice(1)).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
                "in": [
                  {
                    "ref": "id",
                  },
                  {
                    "val": [
                      "a3",
                    ],
                  },
                ],
              },
            },
          ]
        `)
        await view.cleanup()
    })

    it('a back join (notes to comments on comment.note = note.id): the lazy side is comments, inArray(note, ids)', async () => {
        const noteSource = recordingCollection('x1-b-notes', notes())
        const commentSource = recordingCollection('x1-b-comments', comments())
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ comment: commentSource.collection }, ({ note, comment }) => eq(comment.note, note.id), 'left')
                .select(({ note, comment }) => ({ note: note.id, comment: comment?.id }))
        )
        await view.preload()
        await noteSource.idle()
        await commentSource.idle()
        expect(view.toArray.map((row) => namedText(`${row.note}:${row.comment ?? '-'}`)).sort()).toEqual(['n1:c1', 'n1:c2', 'n1:c3', 'n2:c4', 'n3:-', 'n4:-'])
        expect(noteSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
            },
          ]
        `)
        expect(commentSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
                "in": [
                  {
                    "ref": "note",
                  },
                  {
                    "val": [
                      "n1",
                      "n2",
                      "n3",
                      "n4",
                    ],
                  },
                ],
              },
            },
          ]
        `)
        await view.cleanup()
    })

    it('an inner join: core picks the lazy side by the size of each store when the query compiles', async () => {
        // Both stores are empty: `left.size < right.size` is false, so the joined side (authors) is active
        // and gets a load of every row, and the main side (notes) is lazy (`query/compiler/joins.ts`, inner).
        const noteSource = recordingCollection('x1-inner-notes', notes())
        const authorSource = recordingCollection('x1-inner-authors', AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'inner')
                .select(({ note, author }) => ({ id: note.id, name: author.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.name]))).toEqual({ n1: 'Ann', n2: 'Bo', n3: 'Ann' })
        expect({ notes: noteSource.loads, authors: authorSource.loads }).toMatchInlineSnapshot(`
          {
            "authors": [
              {
                "cursor": false,
                "signal": true,
                "subscription": true,
              },
            ],
            "notes": [
              {
                "cursor": false,
                "signal": true,
                "subscription": true,
                "where": {
                  "in": [
                    {
                      "ref": "author",
                    },
                    {
                      "val": [
                        "a1",
                        "a2",
                        "a3",
                      ],
                    },
                  ],
                },
              },
            ],
          }
        `)
        await view.cleanup()
    })

    it('an include toArray(...) correlated on eq(comment.note, note.id), with no orderBy', async () => {
        const noteSource = recordingCollection('x1-i-notes', notes())
        const commentSource = recordingCollection('x1-i-comments', comments())
        const view = createLiveQueryCollection((q) =>
            q.from({ note: noteSource.collection }).select(({ note }) => ({
                id: note.id,
                comments: toArray(q.from({ comment: commentSource.collection }).where(({ comment }) => eq(comment.note, note.id))),
            }))
        )
        await view.preload()
        await noteSource.idle()
        await commentSource.idle()
        expect(Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.comments.map((comment) => comment.id).sort()]))).toEqual({
            n1: [testId('c1'), testId('c2'), testId('c3')],
            n2: [testId('c4')],
            n3: [],
            n4: [],
        })
        expect(noteSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
            },
          ]
        `)
        expect(commentSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
                "in": [
                  {
                    "ref": "note",
                  },
                  {
                    "val": [
                      "n1",
                      "n2",
                      "n3",
                      "n4",
                    ],
                  },
                ],
              },
            },
          ]
        `)
        await view.cleanup()
    })

    it('an include toArray(...) correlated on eq(comment.note, note.id), with an orderBy', async () => {
        const noteSource = recordingCollection('x1-io-notes', notes())
        const commentSource = recordingCollection('x1-io-comments', comments())
        const view = createLiveQueryCollection((q) =>
            q.from({ note: noteSource.collection }).select(({ note }) => ({
                id: note.id,
                comments: toArray(
                    q
                        .from({ comment: commentSource.collection })
                        .where(({ comment }) => eq(comment.note, note.id))
                        .orderBy(({ comment }) => comment.body)
                ),
            }))
        )
        await view.preload()
        await noteSource.idle()
        await commentSource.idle()
        expect(Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.comments.map((comment) => comment.body)]))).toEqual({
            n1: ['x', 'y', 'z'],
            n2: ['w'],
            n3: [],
            n4: [],
        })
        expect(commentSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
                "in": [
                  {
                    "ref": "note",
                  },
                  {
                    "val": [
                      "n1",
                      "n2",
                      "n3",
                      "n4",
                    ],
                  },
                ],
              },
            },
          ]
        `)
        await view.cleanup()
    })

    it('an include materialize(... .findOne()) correlated on eq(author.id, note.author)', async () => {
        const noteSource = recordingCollection('x1-m-notes', notes())
        const authorSource = recordingCollection('x1-m-authors', AUTHORS)
        const view = createLiveQueryCollection((q) =>
            q.from({ note: noteSource.collection }).select(({ note }) => ({
                id: note.id,
                author: materialize(
                    q
                        .from({ author: authorSource.collection })
                        .where(({ author }) => eq(author.id, note.author))
                        .findOne()
                ),
            }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.author?.name ?? null]))).toEqual({ n1: 'Ann', n2: 'Bo', n3: 'Ann', n4: null })
        expect(authorSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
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
            },
          ]
        `)
        await view.cleanup()
    })
})

describe('fact X2: a load whose rows are already in the store', () => {
    it('core calls loadSubset; the answer true shows the rows from the store, with no other load', async () => {
        const noteSource = recordingCollection('x2-notes', notes())
        const authorSource = recordingCollection<Author>('x2-authors', [], { answer: 'true' })
        // The rows enter the authors store through its own sync, before any query uses it.
        authorSource.collection.startSyncImmediate()
        const { begin, write, commit } = authorSource.handles()
        begin()
        for (const author of AUTHORS) {
            write({ type: 'insert', value: author })
        }
        commit()
        expect(authorSource.collection.size).toBe(3)
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(Object.fromEntries(view.toArray.map((row) => [nameOf(row.id), row.name ?? null]))).toEqual({ n1: 'Ann', n2: 'Bo', n3: 'Ann', n4: null })
        expect(authorSource.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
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
            },
          ]
        `)
        await view.cleanup()
    })
})

describe('fact X3: a view Object.create(collection) in .from()', () => {
    /**
     * A view of `source` as pbtsdb makes it (`views.ts` of pbtsdb 2.1.5): `Object.create(collection)`
     * with its own `id`, and a `subscribeChanges` that calls the collection's own and records the
     * subscription that it returns. Each load of the source records whether it came while the view's
     * `subscribeChanges` ran, and whether its `options.subscription` was already a returned one.
     */
    function viewOf<R extends { id: string }>(id: string, rows: readonly R[]) {
        const subscriptions: CollectionSubscription[] = []
        let subscribing = false
        const atLoad: { insideSubscribeChanges: boolean; subscriptionReturnedYet: boolean }[] = []
        const source = recordingCollection<R>(id, rows, {
            onLoad: (load) =>
                atLoad.push({
                    insideSubscribeChanges: subscribing,
                    subscriptionReturnedYet: load.subscription !== undefined && subscriptions.includes(load.subscription),
                }),
        })
        const base = source.collection
        const view = Object.create(base) as typeof base
        Object.defineProperties(view, {
            id: { value: `${base.id}?expand=author` },
            subscribeChanges: {
                value: (...args: Parameters<typeof base.subscribeChanges>) => {
                    subscribing = true
                    try {
                        const subscription = base.subscribeChanges(...args)
                        subscriptions.push(subscription)
                        return subscription
                    } finally {
                        subscribing = false
                    }
                },
            },
        })
        return {
            source,
            view,
            subscriptions,
            /** For each load: what it saw at the time, and whether its subscription is one that the view returned (read now). */
            loads: () =>
                source.options.map((load, index) => ({
                    ...atLoad[index],
                    subscriptionReturnedByView: load.subscription !== undefined && subscriptions.includes(load.subscription),
                })),
        }
    }

    it('a where query: the query subscribes through the view, and its load carries the subscription that the view returns', async () => {
        const { source, view, subscriptions, loads } = viewOf('x3-notes', notes())
        expect({
            id: view.id,
            baseId: source.collection.id,
            prototypeIsBase: Object.getPrototypeOf(view) === source.collection,
            constructor: view.constructor.name,
        }).toMatchInlineSnapshot(`
          {
            "baseId": "x3-notes",
            "constructor": "CollectionImpl",
            "id": "x3-notes?expand=author",
            "prototypeIsBase": true,
          }
        `)
        const query = createLiveQueryCollection((q) => q.from({ note: view }).where(({ note }) => eq(note.author, testId('a1'))))
        await query.preload()
        await source.idle()
        expect(query.toArray.map((row) => row.id).sort()).toEqual([testId('n1'), testId('n3')])
        expect(subscriptions.length).toBe(1)
        expect(source.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
                "eq": [
                  {
                    "ref": "author",
                  },
                  {
                    "val": "a1",
                  },
                ],
              },
            },
          ]
        `)
        // The first load runs inside `subscribeChanges`, before it returns: its subscription is the one that
        // it will return, but a map filled after the return does not hold it yet.
        expect(loads()).toMatchInlineSnapshot(`
          [
            {
              "insideSubscribeChanges": true,
              "subscriptionReturnedByView": true,
              "subscriptionReturnedYet": false,
            },
          ]
        `)
        // The base collection and the view share one store.
        expect(source.collection.size).toBe(2)
        expect(view.size).toBe(2)
        await query.cleanup()
    })

    it('an ordered window: the loads come after subscribeChanges returns, with the subscription that the view returned', async () => {
        const { source, view, subscriptions, loads } = viewOf('x3-w-notes', notes())
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: view })
                .orderBy(({ note }) => note.title)
                .limit(2)
        )
        await query.preload()
        await source.idle()
        expect(query.toArray.map((row) => row.title)).toEqual(['four', 'one'])
        expect(subscriptions.length).toBe(1)
        expect(source.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "limit": 2,
              "offset": 0,
              "orderBy": [
                {
                  "direction": "asc",
                  "expression": {
                    "ref": "title",
                  },
                  "nulls": "first",
                  "stringSort": "lexical",
                },
              ],
              "signal": true,
              "subscription": true,
            },
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
                "eq": [
                  {
                    "ref": "title",
                  },
                  {
                    "val": "one",
                  },
                ],
              },
            },
          ]
        `)
        expect(loads()).toMatchInlineSnapshot(`
          [
            {
              "insideSubscribeChanges": false,
              "subscriptionReturnedByView": true,
              "subscriptionReturnedYet": true,
            },
            {
              "insideSubscribeChanges": false,
              "subscriptionReturnedByView": true,
              "subscriptionReturnedYet": true,
            },
          ]
        `)
        await query.cleanup()
    })

    it('the base collection and its view in two queries at once: each load carries its own subscription', async () => {
        const { source, view, subscriptions, loads } = viewOf('x3-two-notes', notes())
        const plain = createLiveQueryCollection((q) => q.from({ note: source.collection }).where(({ note }) => eq(note.author, testId('a2'))))
        const viewed = createLiveQueryCollection((q) => q.from({ note: view }).where(({ note }) => eq(note.author, testId('a1'))))
        await plain.preload()
        await viewed.preload()
        await source.idle()
        expect(plain.toArray.map((row) => row.id)).toEqual([testId('n2')])
        expect(viewed.toArray.map((row) => row.id).sort()).toEqual([testId('n1'), testId('n3')])
        expect(subscriptions.length).toBe(1)
        expect(source.loads.map((load) => (load as { where: Tree }).where)).toMatchInlineSnapshot(`
          [
            {
              "eq": [
                {
                  "ref": "author",
                },
                {
                  "val": "a2",
                },
              ],
            },
            {
              "eq": [
                {
                  "ref": "author",
                },
                {
                  "val": "a1",
                },
              ],
            },
          ]
        `)
        expect(loads()).toMatchInlineSnapshot(`
          [
            {
              "insideSubscribeChanges": false,
              "subscriptionReturnedByView": false,
              "subscriptionReturnedYet": false,
            },
            {
              "insideSubscribeChanges": true,
              "subscriptionReturnedByView": true,
              "subscriptionReturnedYet": false,
            },
          ]
        `)
        await plain.cleanup()
        await viewed.cleanup()
    })

    it('a view on the lazy side of a join: its load carries the view subscription too', async () => {
        const noteSource = recordingCollection('x3-j-notes', notes())
        const { source: authorSource, view, subscriptions, loads } = viewOf<Author>('x3-j-authors', AUTHORS)
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: view }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await query.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(Object.fromEntries(query.toArray.map((row) => [nameOf(row.id), row.name ?? null]))).toEqual({ n1: 'Ann', n2: 'Bo', n3: 'Ann', n4: null })
        expect(subscriptions.length).toBe(1)
        expect(authorSource.loads.map((load) => (load as { where: Tree }).where)).toMatchInlineSnapshot(`
          [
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
          ]
        `)
        expect(loads()).toMatchInlineSnapshot(`
          [
            {
              "insideSubscribeChanges": false,
              "subscriptionReturnedByView": true,
              "subscriptionReturnedYet": true,
            },
          ]
        `)
        await query.cleanup()
    })
})

describe('fact X4: a collection that no live query uses, written from another collection sync handler', () => {
    beforeEach(() => {
        vi.useFakeTimers()
    })
    afterEach(() => {
        vi.useRealTimers()
    })

    /** Notes whose first load also writes the authors of its rows into `authors`, as the registry will. */
    function connected(prefix: string, gcTime: number) {
        const authorSource = recordingCollection<Author>(`${prefix}-authors`, [], { answer: 'true', gcTime })
        const steps: unknown[] = []
        const noteSource = recordingCollection<Note>(`${prefix}-notes`, notes(), {
            // The answer comes as a socket frame does: after `loadSubset` returns, the node rows first (here,
            // in the microtask queued before the table's own answer), then the root rows.
            onLoad: () =>
                queueMicrotask(() => {
                    const before = { status: authorSource.collection.status, syncCalls: authorSource.syncCalls() }
                    authorSource.collection.startSyncImmediate()
                    steps.push({ before, after: { status: authorSource.collection.status, syncCalls: authorSource.syncCalls() } })
                    const { begin, write, commit } = authorSource.handles()
                    begin()
                    for (const author of AUTHORS) {
                        write({ type: 'insert', value: author })
                    }
                    commit()
                    steps.push({ authorsInStore: authorSource.collection.size, notesInStore: noteSource.collection.size })
                }),
        })
        return { authorSource, noteSource, steps }
    }

    it('startSyncImmediate runs the sync at once; the rows stay; a later query sees them; a hold keeps the collection past gcTime', async () => {
        const { authorSource, noteSource, steps } = connected('x4-hold', 10)
        const notesQuery = createLiveQueryCollection((q) => q.from({ note: noteSource.collection }))
        await notesQuery.preload()
        await vi.advanceTimersByTimeAsync(0)
        expect(steps).toMatchInlineSnapshot(`
          [
            {
              "after": {
                "status": "ready",
                "syncCalls": 1,
              },
              "before": {
                "status": "idle",
                "syncCalls": 0,
              },
            },
            {
              "authorsInStore": 3,
              "notesInStore": 0,
            },
          ]
        `)
        const hold = authorSource.collection.subscribeChanges(() => {}, { includeInitialState: false })
        await vi.advanceTimersByTimeAsync(5_000)
        expect({ status: authorSource.collection.status, size: authorSource.collection.size }).toEqual({ status: 'ready', size: 3 })

        const authorsQuery = createLiveQueryCollection((q) => q.from({ author: authorSource.collection }).where(({ author }) => eq(author.id, testId('a2'))))
        await authorsQuery.preload()
        expect(authorsQuery.toArray.map((row) => row.name)).toEqual(['Bo'])
        await authorsQuery.cleanup()
        await vi.advanceTimersByTimeAsync(5_000)
        expect({ status: authorSource.collection.status, size: authorSource.collection.size }).toEqual({ status: 'ready', size: 3 })

        // The hold ends: the collection is cleaned up after gcTime, and its rows go.
        hold.unsubscribe()
        await vi.advanceTimersByTimeAsync(5_000)
        expect({ status: authorSource.collection.status, size: authorSource.collection.size }).toEqual({ status: 'cleaned-up', size: 0 })
        await notesQuery.cleanup()
    })

    it('with no hold, the collection is cleaned up after gcTime and its rows go', async () => {
        const { authorSource, noteSource } = connected('x4-nohold', 10)
        const notesQuery = createLiveQueryCollection((q) => q.from({ note: noteSource.collection }))
        await notesQuery.preload()
        await vi.advanceTimersByTimeAsync(0)
        expect({ status: authorSource.collection.status, size: authorSource.collection.size }).toEqual({ status: 'ready', size: 3 })
        await vi.advanceTimersByTimeAsync(5_000)
        expect({ status: authorSource.collection.status, size: authorSource.collection.size }).toEqual({ status: 'cleaned-up', size: 0 })
        await notesQuery.cleanup()
    })
})

describe('fact X5: one handler writes into two collections, in two store transactions', () => {
    /** A join of notes to authors; authors answer `true` (covered). Returns the events in order. */
    async function run(prefix: string, order: 'target first' | 'parent first') {
        const events: string[] = []
        const authorSource = recordingCollection<Author>(`${prefix}-authors`, [], {
            answer: 'true',
            onLoad: (load) => {
                const keys = load.where ? (inValues(recorded(load)) ?? []) : []
                events.push(`authors.loadSubset(${JSON.stringify(named(keys))}): a9 in store ${authorSource.collection.has(testId('a9'))}`)
            },
        })
        const noteSource = recordingCollection<Note>(`${prefix}-notes`, [])
        authorSource.collection.startSyncImmediate()
        const query = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await query.preload()
        await noteSource.idle()
        query.subscribeChanges((changes) => {
            for (const change of changes) {
                events.push(`query ${change.type} ${namedText(String(change.key))}: name ${JSON.stringify(change.value.name ?? null)}`)
            }
        })
        const writeAuthor = () => {
            const { begin, write, commit } = authorSource.handles()
            begin()
            write({ type: 'insert', value: { id: testId('a9'), name: 'Ida' } })
            events.push('authors commit')
            commit()
            events.push('authors committed')
        }
        const writeNote = () => {
            const { begin, write, commit } = noteSource.handles()
            begin()
            write({ type: 'insert', value: { id: testId('n9'), title: 'nine', author: testId('a9') } })
            events.push('notes commit')
            commit()
            events.push('notes committed')
        }
        if (order === 'target first') {
            writeAuthor()
            writeNote()
        } else {
            writeNote()
            writeAuthor()
        }
        events.push('handler returned')
        await authorSource.idle()
        events.push(`final: ${JSON.stringify(query.toArray.map((row) => ({ id: nameOf(row.id), name: row.name ?? null })))}`)
        await query.cleanup()
        return events
    }

    it('the target first, then the parent: the join load of the new key runs inside the parent commit, with the target row in the store', async () => {
        expect(await run('x5-a', 'target first')).toMatchInlineSnapshot(`
          [
            "authors commit",
            "authors committed",
            "notes commit",
            "authors.loadSubset(["a9"]): a9 in store true",
            "query insert ["n9","a9"]: name "Ida"",
            "notes committed",
            "handler returned",
            "final: [{"id":"n9","name":"Ida"}]",
          ]
        `)
    })

    it('the parent first, then the target: the join load finds no row; the join shows no author, then the author', async () => {
        expect(await run('x5-b', 'parent first')).toMatchInlineSnapshot(`
          [
            "notes commit",
            "authors.loadSubset(["a9"]): a9 in store false",
            "query insert ["n9",null]: name null",
            "notes committed",
            "authors commit",
            "query insert ["n9","a9"]: name "Ida"",
            "query delete ["n9",null]: name null",
            "authors committed",
            "handler returned",
            "final: [{"id":"n9","name":"Ida"}]",
          ]
        `)
    })
})

describe('fact X8: a join over 150 distinct keys', () => {
    it('the joined side gets one inArray of 150 values', async () => {
        const many = Array.from({ length: 150 }, (_, index) => testId(`a${String(index).padStart(3, '0')}`))
        const noteSource = recordingCollection(
            'x8-notes',
            many.map((author, index) => ({ id: testId(`n${index}`), title: `t${index}`, author }))
        )
        const authorSource = recordingCollection(
            'x8-authors',
            many.map((id) => ({ id, name: id.toUpperCase() }))
        )
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .join({ author: authorSource.collection }, ({ note, author }) => eq(note.author, author.id), 'left')
                .select(({ note, author }) => ({ id: note.id, name: author?.name }))
        )
        await view.preload()
        await noteSource.idle()
        await authorSource.idle()
        expect(view.toArray.filter((row) => row.name !== undefined).length).toBe(150)
        expect(authorSource.loads.map((load) => ({ keys: inValues(load)?.length, where: Object.keys((load as { where: object }).where) }))).toMatchInlineSnapshot(`
          [
            {
              "keys": 150,
              "where": [
                "in",
              ],
            },
          ]
        `)
        expect(new Set(authorSource.loads.flatMap((load) => inValues(load) ?? [])).size).toBe(150)
        await view.cleanup()
    })
})
