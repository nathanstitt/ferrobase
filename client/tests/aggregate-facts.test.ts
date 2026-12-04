// The facts about TanStack DB 1.0.0-rc.1.6 that sync part 2b-1 (aggregates) depends on (spec
// docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md, section 13, item 2, facts A-a, A-b and A-d;
// fact A-c is about SQLite: crates/ferrobase-data/tests/sqlite_facts.rs).
//
// The tests assert what the installed release candidate does, so that a later release candidate shows each change.

import { count, createCollection, createLiveQueryCollection, eq, IR, type LoadSubsetOptions } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { testId } from './helpers.ts'

interface Note {
    id: string
    owner: string
    private: boolean
}

type Tree = { ref: string } | { val: unknown } | { [name: string]: Tree[] }

/** An expression as a JSON tree: `{ref: 'owner'}`, `{val: 'e'}`, `{eq: [..]}`. */
function tree(expression: IR.BasicExpression): Tree {
    if (expression.type === 'ref') {
        return { ref: expression.path.join('.') }
    }
    if (expression.type === 'val') {
        return { val: expression.value }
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

// The names of the owners; a user id is `testId(name)`.
const OWNERS = ['alice', 'bob', 'carol']

/** 20 notes: `n00` to `n19`, owners in turn, every third one private. */
function notes(): Note[] {
    return Array.from({ length: 20 }, (_, index) => ({
        id: testId(`n${String(index).padStart(2, '0')}`),
        owner: testId(OWNERS[index % 3] as string),
        private: index % 3 === 0,
    }))
}

/** `eq(ref, val)` of a load as a row test, or `undefined` for any other expression. */
function equalsTest(expression: IR.BasicExpression | undefined): ((row: Note) => boolean) | undefined {
    if (expression?.type !== 'func' || expression.name !== 'eq') {
        return undefined
    }
    const [left, right] = expression.args
    if (left?.type !== 'ref' || right?.type !== 'val') {
        return undefined
    }
    const name = left.path[left.path.length - 1] as keyof Note
    return (row) => row[name] === right.value
}

/** An on-demand collection of notes. `answer` says which rows a load gets from the 20 rows of the table. */
function sourceOf(id: string, answer: (options: LoadSubsetOptions, table: Note[]) => Note[]) {
    const table = notes()
    const loads: unknown[] = []
    const collection = createCollection<Note, string>({
        id,
        getKey: (row) => row.id,
        syncMode: 'on-demand',
        sync: {
            sync: ({ begin, write, commit, markReady }) => {
                markReady()
                return {
                    loadSubset: (options) => {
                        loads.push(recorded(options))
                        const rows = answer(options, table)
                        return Promise.resolve().then(async () => {
                            begin()
                            for (const row of rows) {
                                write({ type: 'insert', value: row })
                            }
                            await commit()
                        })
                    },
                    unloadSubset: () => {},
                }
            },
        },
    })
    return { collection, loads }
}

/** Waits for the loads to settle: a macrotask turn that starts no new load. */
async function idle(loads: unknown[]): Promise<void> {
    for (;;) {
        const before = loads.length
        await new Promise((resolve) => setTimeout(resolve, 0))
        if (loads.length === before) {
            return
        }
    }
}

/** The `console.warn` calls of the running test, as text. Each test asserts the ones it expects (none by default), so a new TanStack DB warning fails a test. */
let warnings: string[] = []
/** The warnings that the running test expects; set by the test before it ends. */
let expectedWarnings: string[] = []

beforeEach(() => {
    warnings = []
    expectedWarnings = []
    vi.spyOn(console, 'warn').mockImplementation((...args: unknown[]) => {
        warnings.push(args.map(String).join(' '))
    })
})

afterEach(() => {
    vi.restoreAllMocks()
    expect(warnings).toEqual(expectedWarnings)
})

describe('fact A-a: a live query with groupBy and count over an on-demand collection', () => {
    it('loads rows with a plain where and counts only the rows that the loads returned', async () => {
        // The table answers a load with the rows that its `eq` selects, as a server would.
        const source = sourceOf('a-a-1', (options, table) => {
            const test = equalsTest(options.where)
            return test === undefined ? table : table.filter(test)
        })
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: source.collection })
                .where(({ note }) => eq(note.private, false))
                .groupBy(({ note }) => note.owner)
                .select(({ note }) => ({ owner: note.owner, notes: count(note.id) }))
        )
        await view.preload()
        await idle(source.loads)
        // The load has the `where` only: no group and no aggregate (types.ts 338-379 has no field for them).
        expect(source.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
              "where": {
                "eq": [
                  {
                    "ref": "private",
                  },
                  {
                    "val": false,
                  },
                ],
              },
            },
          ]
        `)
        const counts = Object.fromEntries(view.toArray.map((row) => [row.owner, row.notes]))
        // 20 rows: 7 private (index 0, 3, ..., 18), so 13 public. The count is over the loaded rows.
        expect(counts).toMatchInlineSnapshot(`
          {
            "0626F620000000000000000000": 7,
            "06361726F6C000000000000000": 6,
          }
        `)
        expect(Object.values(counts).reduce((sum, n) => sum + n, 0)).toBe(13)
    })

    it('counts only part of the table when the loads return only part of it', async () => {
        // The answer holds the first 7 rows only (a server that pages, or a load that has not finished).
        const source = sourceOf('a-a-2', (_options, table) => table.slice(0, 7))
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: source.collection })
                .groupBy(({ note }) => note.owner)
                .select(({ note }) => ({ owner: note.owner, notes: count(note.id) }))
        )
        await view.preload()
        await idle(source.loads)
        expect(source.loads).toMatchInlineSnapshot(`
          [
            {
              "cursor": false,
              "signal": true,
              "subscription": true,
            },
          ]
        `)
        const counts = Object.fromEntries(view.toArray.map((row) => [row.owner, row.notes]))
        // The table has 20 rows (alice 7, bob 7, carol 6); the count shows the 7 that came.
        expect(counts).toMatchInlineSnapshot(`
          {
            "0616C696365000000000000000": 3,
            "0626F620000000000000000000": 2,
            "06361726F6C000000000000000": 2,
          }
        `)
        expect(Object.values(counts).reduce((sum, n) => sum + n, 0)).toBe(7)
    })
})

describe('fact A-b: a collection with no onInsert, onUpdate and onDelete', () => {
    it('throws on insert, update and delete', async () => {
        const source = sourceOf('a-b', (_options, table) => table)
        const collection = source.collection
        await collection.preload()
        // The preload of an on-demand collection loads nothing, and TanStack DB says so.
        expectedWarnings = [
            '[a-b] Calling .preload() on a collection with syncMode "on-demand" is a no-op. In on-demand mode, data is only loaded when queries request it. Instead, create a live query and call .preload() on that to load the specific data you need. See https://tanstack.com/blog/tanstack-db-0.5-query-driven-sync for more details.',
        ]
        const failure = (action: () => unknown) => {
            try {
                action()
            } catch (error) {
                return { class: (error as object).constructor.name, message: (error as Error).message }
            }
            return 'did not throw'
        }
        const results = {
            insert: failure(() => collection.insert({ id: testId('x'), owner: testId('alice'), private: false })),
            update: failure(() =>
                collection.update(testId('n01'), (draft) => {
                    draft.owner = testId('bob')
                })
            ),
            delete: failure(() => collection.delete(testId('n01'))),
        }
        expect(results).toMatchInlineSnapshot(`
          {
            "delete": {
              "class": "MissingDeleteHandlerError",
              "message": "Collection.delete called directly (not within an explicit transaction) but no 'onDelete' handler is configured.",
            },
            "insert": {
              "class": "MissingInsertHandlerError",
              "message": "Collection.insert called directly (not within an explicit transaction) but no 'onInsert' handler is configured.",
            },
            "update": {
              "class": "MissingUpdateHandlerError",
              "message": "Collection.update called directly (not within an explicit transaction) but no 'onUpdate' handler is configured.",
            },
          }
        `)
    })
})

describe('fact A-d: an eager collection that is ready after a first frame, or that fails before it', () => {
    beforeEach(() => {
        vi.useFakeTimers()
    })
    afterEach(() => {
        vi.useRealTimers()
    })

    interface Handles {
        markReady: () => void
        fail: (error: unknown) => void
        reportError: (error: unknown) => void
    }

    function eager(id: string, firstFrame: (handles: Handles) => void) {
        return createCollection<Note, string>({
            id,
            getKey: (row) => row.id,
            syncMode: 'eager',
            startSync: false,
            sync: {
                sync: ({ begin, write, commit, markReady, fail, reportError }) => {
                    // The first frame comes after 100 ms of the fake clock.
                    setTimeout(() => {
                        begin()
                        write({ type: 'insert', value: { id: testId('n00'), owner: testId('alice'), private: true } })
                        commit()
                        firstFrame({ markReady, fail, reportError })
                    }, 100)
                },
            },
        })
    }

    function state(collection: ReturnType<typeof eager>) {
        return {
            status: collection.status,
            isReady: collection.isReady(),
            failureReason: collection.health.failureReason?.message ?? null,
            error: collection.health.error?.message ?? null,
            rows: collection.size,
        }
    }

    it('markReady() after the first frame: loading, then ready, and preload() resolves', async () => {
        const collection = eager('a-d-1', ({ markReady }) => markReady())
        let preloaded = false
        void collection.preload().then(() => {
            preloaded = true
        })
        const before = { ...state(collection), preloaded }
        await vi.advanceTimersByTimeAsync(99)
        const justBefore = { ...state(collection), preloaded }
        await vi.advanceTimersByTimeAsync(1)
        const after = { ...state(collection), preloaded }
        expect({ before, justBefore, after }).toMatchInlineSnapshot(`
          {
            "after": {
              "error": null,
              "failureReason": null,
              "isReady": true,
              "preloaded": true,
              "rows": 1,
              "status": "ready",
            },
            "before": {
              "error": null,
              "failureReason": null,
              "isReady": false,
              "preloaded": false,
              "rows": 0,
              "status": "loading",
            },
            "justBefore": {
              "error": null,
              "failureReason": null,
              "isReady": false,
              "preloaded": false,
              "rows": 0,
              "status": "loading",
            },
          }
        `)
    })

    it('fail(error) before the first ready: status error, and preload() rejects with the error', async () => {
        const collection = eager('a-d-2', ({ fail }) => fail(new Error('refused')))
        let rejection: string | undefined
        void collection.preload().catch((error: Error) => {
            rejection = error.message
        })
        const before = { ...state(collection), rejection }
        await vi.advanceTimersByTimeAsync(100)
        const after = { ...state(collection), rejection }
        expect({ before, after }).toMatchInlineSnapshot(`
          {
            "after": {
              "error": "refused",
              "failureReason": null,
              "isReady": false,
              "rejection": "refused",
              "rows": 1,
              "status": "error",
            },
            "before": {
              "error": null,
              "failureReason": null,
              "isReady": false,
              "rejection": undefined,
              "rows": 0,
              "status": "loading",
            },
          }
        `)
    })

    it('reportError(error) before the first ready throws', async () => {
        let thrown: string | undefined
        const collection = eager('a-d-3', ({ reportError }) => {
            try {
                reportError(new Error('late'))
            } catch (error) {
                thrown = (error as Error).message
            }
        })
        void collection.preload()
        await vi.advanceTimersByTimeAsync(100)
        expect({ thrown, ...state(collection) }).toMatchInlineSnapshot(`
          {
            "error": null,
            "failureReason": null,
            "isReady": false,
            "rows": 1,
            "status": "loading",
            "thrown": "reportError() reports on sync after the first ready, but Collection "a-d-3" is loading. Before the first ready, retry without reporting, or call fail() when the sync adapter stops.",
          }
        `)
    })

    it('reportError(error) after the first ready: status stays ready and health.failureReason holds the error', async () => {
        const collection = eager('a-d-4', ({ markReady, reportError }) => {
            markReady()
            reportError(new Error('later'))
        })
        void collection.preload()
        await vi.advanceTimersByTimeAsync(100)
        expect(state(collection)).toMatchInlineSnapshot(`
          {
            "error": null,
            "failureReason": "later",
            "isReady": true,
            "rows": 1,
            "status": "ready",
          }
        `)
    })
})
