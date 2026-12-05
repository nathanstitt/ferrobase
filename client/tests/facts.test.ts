// The facts about TanStack DB 1.0.0-rc.1.6 that sync part 2a depends on (spec
// docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md, section 16, facts B to E).
//
// Each test makes a TanStack DB collection in `on-demand` mode whose `loadSubset` records what it
// receives, as JSON with each expression printed as a tree, and answers from an in-memory table with
// the prefix rule of `LoadSubsetOptions` (types.ts): an ordered load with a limit returns the rows
// from the start of its order through the leading order value of its last row, ties included.
// The tests assert the recorded JSON, so that a later release candidate shows each change.

import { BasicIndex, createCollection, createLiveQueryCollection, eq, IR, type LoadSubsetOptions } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { testId } from './helpers.ts'

interface Note {
    id: string
    title: string
    private: boolean
    owner: string
}

interface User {
    id: string
    name: string
}

type Expression = IR.BasicExpression
type Tree = { ref: string } | { val: unknown } | { [name: string]: Tree[] }

/** An expression as a JSON tree: `{ref: 'title'}`, `{val: 'e'}`, `{gt: [..]}`. */
function tree(expression: Expression): Tree {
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
            cursor: options.cursor
                ? { whereFrom: tree(options.cursor.whereFrom), whereCurrent: tree(options.cursor.whereCurrent), lastKey: options.cursor.lastKey }
                : undefined,
            refetch: options.refetch,
            signal: options.signal !== undefined,
            subscription: options.subscription !== undefined,
        })
    )
}

function field(row: object, path: readonly string[]): unknown {
    // A query names a field with no alias (`['title']`); a joined source has one.
    const name = path[path.length - 1]
    return name === undefined ? undefined : (row as Record<string, unknown>)[name]
}

/** The value of an expression for a row, for the operators that core and the adapter use. */
function evaluate(expression: Expression, row: object): unknown {
    if (expression.type === 'ref') {
        return field(row, expression.path)
    }
    if (expression.type === 'val') {
        return expression.value
    }
    const args = expression.args.map((argument) => evaluate(argument, row))
    const [a, b] = args
    const comparable = a !== null && a !== undefined && b !== null && b !== undefined
    switch (expression.name) {
        case 'eq':
            return a === b
        case 'gt':
            return comparable && (a as string) > (b as string)
        case 'gte':
            return comparable && (a as string) >= (b as string)
        case 'lt':
            return comparable && (a as string) < (b as string)
        case 'lte':
            return comparable && (a as string) <= (b as string)
        case 'and':
            return args.every(Boolean)
        case 'or':
            return args.some(Boolean)
        case 'not':
            return !a
        case 'isNull':
            return a === null
        case 'isUndefined':
            return a === undefined
        case 'in':
            return Array.isArray(b) && b.includes(a)
        default:
            throw new Error(`the fake table cannot evaluate "${expression.name}"`)
    }
}

/** Compares two rows by an `orderBy`: text by UTF-16 code units (`lexical`) or by `localeCompare` (`locale`). */
function compareRows(orderBy: IR.OrderBy, x: object, y: object): number {
    for (const clause of orderBy) {
        const a = evaluate(clause.expression, x)
        const b = evaluate(clause.expression, y)
        const { direction, nulls, stringSort } = clause.compareOptions
        let order = 0
        if (a === b) {
            order = 0
        } else if (a === null || a === undefined) {
            order = nulls === 'first' ? -1 : 1
        } else if (b === null || b === undefined) {
            order = nulls === 'first' ? 1 : -1
        } else {
            if (typeof a === 'string' && typeof b === 'string' && stringSort !== 'lexical') {
                order = a.localeCompare(b)
            } else {
                order = (a as string) < (b as string) ? -1 : 1
            }
            if (direction === 'desc') {
                order = -order
            }
        }
        if (order !== 0) {
            return order
        }
    }
    return 0
}

/**
 * How the table answers a load with a cursor. `rows`: `fromAndCurrent` selects
 * `or(whereFrom, whereCurrent)` (the cursor value's tie and the rows after it), `from` selects
 * `whereFrom` only (the rows after it). `limit`: `asked` takes the load's `limit` (its `offset`
 * counts rows before the cursor, which the cursor skips); `continuation` takes at most
 * `CONTINUATION_LIMIT`; `open` takes every row.
 */
interface CursorPage {
    rows: 'fromAndCurrent' | 'from'
    limit: 'asked' | 'continuation' | 'open'
}

/** The test's stand-in for the adapter's `CONTINUATION_LIMIT` (100). */
const CONTINUATION_LIMIT = 2

/**
 * The rows that a load gets from the table: the rows that match `where` (and the cursor), in order.
 * With a limit, the first `offset + limit` rows and every row that ties with the last of them on the
 * first order term (the prefix rule). A load with a cursor gets what `cursorPage` says, with the
 * same tie rule.
 */
function answer<R extends object>(table: readonly R[], options: LoadSubsetOptions, cursorPage: CursorPage): R[] {
    const { cursor } = options
    const inCursor = (row: R) =>
        cursor === undefined || Boolean(evaluate(cursor.whereFrom, row)) || (cursorPage.rows === 'fromAndCurrent' && Boolean(evaluate(cursor.whereCurrent, row)))
    const matching = table.filter((row) => (options.where === undefined || Boolean(evaluate(options.where, row))) && inCursor(row))
    const orderBy = options.orderBy ?? []
    matching.sort((x, y) => compareRows(orderBy, x, y))
    let limit = options.limit === undefined ? undefined : (options.offset ?? 0) + options.limit
    if (cursor) {
        limit =
            cursorPage.limit === 'asked'
                ? options.limit
                : cursorPage.limit === 'continuation'
                  ? Math.min(options.limit ?? CONTINUATION_LIMIT, CONTINUATION_LIMIT)
                  : undefined
    }
    const first = orderBy[0]
    if (limit === undefined || matching.length <= limit) {
        return matching
    }
    const last = matching[limit - 1]
    if (last === undefined || first === undefined) {
        return matching.slice(0, limit)
    }
    const end = evaluate(first.expression, last)
    let count = limit
    while (count < matching.length && evaluate(first.expression, matching[count] as R) === end) {
        count += 1
    }
    return matching.slice(0, count)
}

interface Settings {
    /** `defaultStringCollation: { stringSort: 'lexical' }`; else the default, `locale`. */
    lexical?: boolean
    /** `autoIndex: 'eager'` with `defaultIndexType: BasicIndex`; else the default, `off`. */
    autoIndex?: boolean
    /** The default is `{ rows: 'from', limit: 'asked' }` (fact C). */
    cursorPage?: CursorPage
}

/** A collection whose `loadSubset` records its options and answers from `table`. */
function recordingCollection<R extends { id: string }>(id: string, rows: readonly R[], settings: Settings = {}) {
    const table = [...rows]
    const loads: unknown[] = []
    const pending = new Set<Promise<void>>()
    let held = new Set<string>()
    let push: ((change: { type: 'insert' | 'delete'; row: R }) => void) | undefined
    const collection = createCollection<R, string>({
        id,
        getKey: (row) => row.id,
        syncMode: 'on-demand',
        ...(settings.lexical ? { defaultStringCollation: { stringSort: 'lexical' as const } } : {}),
        ...(settings.autoIndex ? { autoIndex: 'eager' as const, defaultIndexType: BasicIndex } : {}),
        sync: {
            sync: ({ begin, write, commit, markReady }) => {
                held = new Set()
                push = (change) => {
                    begin()
                    if (change.type === 'insert') {
                        write({ type: 'insert', value: change.row })
                        held.add(change.row.id)
                    } else {
                        write({ type: 'delete', key: change.row.id })
                        held.delete(change.row.id)
                    }
                    void commit()
                }
                markReady()
                return {
                    loadSubset: (options) => {
                        loads.push(recorded(options))
                        // The answer comes later, as from a server.
                        const done = Promise.resolve().then(async () => {
                            const fresh = answer(table, options, settings.cursorPage ?? { rows: 'from', limit: 'asked' }).filter((row) => !held.has(row.id))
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

    /** Waits until no load is in flight and a macrotask turn starts no new load. */
    async function idle(): Promise<void> {
        for (;;) {
            const before = loads.length
            await Promise.all(pending)
            await new Promise((resolve) => setTimeout(resolve, 0))
            if (pending.size === 0 && loads.length === before) {
                return
            }
        }
    }

    return {
        collection,
        loads,
        idle,
        /** The server deletes a row, and the sync stream sends the delete when the client holds it. */
        remove(id: string) {
            const index = table.findIndex((row) => row.id === id)
            const [row] = table.splice(index, 1)
            if (row && held.has(id)) {
                push?.({ type: 'delete', row })
            }
        },
        /** The server inserts a row, and the sync stream sends it (a subscription whose range holds it). */
        add(row: R) {
            table.push(row)
            push?.({ type: 'insert', row })
        },
    }
}

// The names of the owners; a user id is `testId(name)`.
const OWNERS = ['alice', 'bob', 'carol']

/** 20 notes named `n00` to `n19` (the id is `testId(name)`), titles `a` to `t` in reverse id order, every third one private. */
function notes(): Note[] {
    return Array.from({ length: 20 }, (_, index) => ({
        id: testId(`n${String(index).padStart(2, '0')}`),
        title: String.fromCharCode('t'.charCodeAt(0) - index),
        private: index % 3 === 0,
        owner: testId(OWNERS[index % 3] as string),
    }))
}

function users(): User[] {
    return OWNERS.map((name) => ({ id: testId(name), name: name.toUpperCase() }))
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
})

describe('fact B: what loadSubset receives', () => {
    it('orderBy(title) with no limit: one load of the whole ordered set', async () => {
        const source = recordingCollection('b1', notes(), { lexical: true })
        const view = createLiveQueryCollection((q) => q.from({ note: source.collection }).orderBy(({ note }) => note.title))
        await view.preload()
        await source.idle()
        expect(view.toArray.map((row) => row.title).join('')).toBe('abcdefghijklmnopqrst')
        expect(source.loads).toMatchInlineSnapshot(`
          [
            {
              "orderBy": [
                {
                  "direction": "asc",
                  "expression": {
                    "ref": "title",
                  },
                  "nulls": "first",
                },
              ],
              "signal": true,
              "subscription": true,
            },
          ]
        `)
        await view.cleanup()
    })

    it('orderBy(title).limit(5), then a delete in the window, then an insert before its end', async () => {
        const source = recordingCollection('b2', notes(), { lexical: true })
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: source.collection })
                .orderBy(({ note }) => note.title)
                .limit(5)
        )
        await view.preload()
        await source.idle()
        expect(view.toArray.map((row) => row.title).join('')).toBe('abcde')
        expect(source.loads).toMatchInlineSnapshot(`
          [
            {
              "limit": 5,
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
              "signal": true,
              "subscription": true,
              "where": {
                "eq": [
                  {
                    "ref": "title",
                  },
                  {
                    "val": "e",
                  },
                ],
              },
            },
          ]
        `)

        // `c` (n17) leaves the window.
        source.remove(testId('n17'))
        await source.idle()
        expect(view.toArray.map((row) => row.title).join('')).toBe('abdef')
        expect(source.loads.slice(1)).toMatchInlineSnapshot(`
          [
            {
              "signal": true,
              "subscription": true,
              "where": {
                "eq": [
                  {
                    "ref": "title",
                  },
                  {
                    "val": "e",
                  },
                ],
              },
            },
            {
              "limit": 5,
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
              "refetch": true,
              "signal": true,
              "subscription": true,
            },
            {
              "refetch": true,
              "signal": true,
              "subscription": true,
              "where": {
                "eq": [
                  {
                    "ref": "title",
                  },
                  {
                    "val": "f",
                  },
                ],
              },
            },
          ]
        `)

        // `bb` enters before the end.
        const loadsBefore = source.loads.length
        source.add({ id: testId('x1'), title: 'bb', private: false, owner: testId('alice') })
        await source.idle()
        expect(view.toArray.map((row) => row.title)).toEqual(['a', 'b', 'bb', 'd', 'e'])
        expect(source.loads.slice(loadsBefore)).toMatchInlineSnapshot(`[]`)
        await view.cleanup()
    })

    it('where, orderBy and limit', async () => {
        const source = recordingCollection('b3', notes(), { lexical: true })
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: source.collection })
                .where(({ note }) => eq(note.private, false))
                .orderBy(({ note }) => note.title, 'desc')
                .limit(5)
        )
        await view.preload()
        await source.idle()
        expect(view.toArray.map((row) => row.title).join('')).toBe('srpom')
        expect(source.loads).toMatchInlineSnapshot(`
          [
            {
              "limit": 5,
              "orderBy": [
                {
                  "direction": "desc",
                  "expression": {
                    "ref": "title",
                  },
                  "nulls": "first",
                  "stringSort": "lexical",
                },
              ],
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
            {
              "signal": true,
              "subscription": true,
              "where": {
                "and": [
                  {
                    "eq": [
                      {
                        "ref": "private",
                      },
                      {
                        "val": false,
                      },
                    ],
                  },
                  {
                    "eq": [
                      {
                        "ref": "title",
                      },
                      {
                        "val": "m",
                      },
                    ],
                  },
                ],
              },
            },
          ]
        `)
        await view.cleanup()
    })

    it('a join loads the other side with inArray', async () => {
        const noteSource = recordingCollection('b4-notes', notes(), { lexical: true })
        const userSource = recordingCollection('b4-users', users(), { lexical: true })
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: noteSource.collection })
                .where(({ note }) => eq(note.private, true))
                .join({ user: userSource.collection }, ({ note, user }) => eq(note.owner, user.id))
                .select(({ note, user }) => ({ id: note.id, title: note.title, name: user.name }))
        )
        await view.preload()
        await noteSource.idle()
        await userSource.idle()
        expect(view.toArray.map((row) => `${row.title}:${row.name}`).sort()).toEqual(['b:ALICE', 'e:ALICE', 'h:ALICE', 'k:ALICE', 'n:ALICE', 'q:ALICE', 't:ALICE'])
        expect(noteSource.loads).toMatchInlineSnapshot(`
          [
            {
              "signal": true,
              "subscription": true,
              "where": {
                "eq": [
                  {
                    "ref": "private",
                  },
                  {
                    "val": true,
                  },
                ],
              },
            },
          ]
        `)
        expect(userSource.loads).toMatchInlineSnapshot(`
          [
            {
              "signal": true,
              "subscription": true,
              "where": {
                "in": [
                  {
                    "ref": "id",
                  },
                  {
                    "val": [
                      "0616C696365000000000000000",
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


/** A load, short: whether it has an order (and its `stringSort`), the tie value, limit, offset, cursor and refetch. */
function short(load: unknown): string {
    const { where, limit, offset, cursor, refetch, orderBy } = load as {
        where?: { eq?: [unknown, { val: unknown }] }
        limit?: number
        offset?: number
        cursor?: { whereFrom: unknown }
        refetch?: boolean
        orderBy?: { stringSort?: string }[]
    }
    const parts = [orderBy ? `ordered(${orderBy[0]?.stringSort ?? 'no stringSort'})` : 'unordered']
    if (where?.eq) parts.push(`tie=${JSON.stringify(where.eq[1].val)}`)
    if (limit !== undefined) parts.push(`limit=${limit}`)
    if (offset !== undefined) parts.push(`offset=${offset}`)
    if (cursor) parts.push(`cursor=${JSON.stringify(cursor.whereFrom)}`)
    if (refetch) parts.push('refetch')
    return parts.join(' ')
}

/**
 * A window of 5 by title; the server deletes 2 rows of the window (`c` and `d`); then the app moves
 * the window to 10 rows. Returns the loads (short) and the window's titles after each step.
 */
async function windowOf5(name: string, settings: Settings) {
    const source = recordingCollection(name, notes(), settings)
    const view = createLiveQueryCollection((q) =>
        q
            .from({ note: source.collection })
            .orderBy(({ note }) => note.title)
            .limit(5)
    )
    const titles = () => view.toArray.map((row) => row.title).join('')
    await view.preload()
    await source.idle()
    const first = { loads: source.loads.map(short), window: titles() }

    let before = source.loads.length
    source.remove(testId('n17'))
    source.remove(testId('n16'))
    await source.idle()
    const afterDelete = { loads: source.loads.slice(before).map(short), window: titles() }

    before = source.loads.length
    await view.utils.setWindow({ offset: 0, limit: 10 })
    await source.idle()
    const afterWindowOf10 = { loads: source.loads.slice(before).map(short), window: titles() }
    await view.cleanup()
    return { first, afterDelete, afterWindowOf10, warnings }
}

const NO_INDEX_WARNING = (name: string) =>
    `[TanStack DB] [${name}] orderBy with limit requires an index on "title" for efficient lazy loading. Consider collection.createIndex((row) => row.title) or autoIndex: 'eager' with a defaultIndexType. Local reads may scan or sort installed rows; an underfilled on-demand window may require a full-source request.`

describe('facts D and E: string collation, indexes, and a delete in a full window', () => {
    it('locale order, no index: after the first page, one load of the whole source; no load after the delete or the window move', async () => {
        expect(await windowOf5('d-locale', {})).toEqual({
            first: { loads: ['ordered(locale) limit=5', 'unordered'], window: 'abcde' },
            afterDelete: { loads: [], window: 'abefg' },
            afterWindowOf10: { loads: [], window: 'abefghijkl' },
            warnings: [NO_INDEX_WARNING('d-locale')],
        })
    })

    it('locale order, autoIndex eager: the same, one load of the whole source', async () => {
        expect(await windowOf5('d-locale-index', { autoIndex: true })).toEqual({
            first: { loads: ['ordered(locale) limit=5 offset=0', 'unordered'], window: 'abcde' },
            afterDelete: { loads: [], window: 'abefg' },
            afterWindowOf10: { loads: [], window: 'abefghijkl' },
            warnings: [],
        })
    })

    it('lexical order, no index: bounded prefixes from the start, never a cursor', async () => {
        expect(await windowOf5('d-lexical', { lexical: true })).toEqual({
            first: { loads: ['ordered(lexical) limit=5', 'unordered tie="e"'], window: 'abcde' },
            // Each delete starts a repair from the start of the order; the second replaces the first.
            afterDelete: { loads: ['ordered(lexical) limit=5 refetch', 'ordered(lexical) limit=5 refetch', 'unordered tie="g" refetch'], window: 'abefg' },
            afterWindowOf10: { loads: ['ordered(lexical) limit=10', 'unordered tie="l"'], window: 'abefghijkl' },
            warnings: [NO_INDEX_WARNING('d-lexical')],
        })
    })

    it('lexical order, autoIndex eager: the window move loads a cursor page with a limit and an offset', async () => {
        expect(await windowOf5('d-lexical-index', { lexical: true, autoIndex: true })).toEqual({
            first: { loads: ['ordered(lexical) limit=5 offset=0', 'unordered tie="e"'], window: 'abcde' },
            afterDelete: { loads: ['ordered(lexical) limit=5 refetch', 'ordered(lexical) limit=5 refetch', 'unordered tie="g" refetch'], window: 'abefg' },
            afterWindowOf10: { loads: ['ordered(lexical) limit=5 offset=5 cursor={"gt":[{"ref":"title"},{"val":"g"}]}', 'unordered tie="l"'], window: 'abefghijkl' },
            warnings: [],
        })
    })
})

describe('fact C: the cursor page of a window move to 10 rows (lexical order, autoIndex eager)', () => {
    const page = (cursor: string, limit: number, offset: number) =>
        `ordered(lexical) limit=${limit} offset=${offset} cursor={"gt":[{"ref":"title"},{"val":"${cursor}"}]}`
    const tie = (value: string) => `unordered tie="${value}"`
    const cases: { cursorPage: CursorPage; loads: string[]; window: string }[] = [
        // The rows of the cursor value's tie count against the limit: each page holds one row fewer
        // than core asks for, and the last page (`limit=1` from `k`) holds only `k`. Core takes it as
        // the end of the source: 9 rows for a window of 10, and no further load.
        { cursorPage: { rows: 'fromAndCurrent', limit: 'asked' }, loads: [page('g', 5, 5), tie('k'), page('k', 1, 9)], window: 'abefghijk' },
        {
            cursorPage: { rows: 'fromAndCurrent', limit: 'continuation' },
            loads: [page('g', 5, 5), tie('h'), page('h', 4, 6), tie('i'), page('i', 3, 7), tie('j'), page('j', 2, 8), tie('k'), page('k', 1, 9)],
            window: 'abefghijk',
        },
        { cursorPage: { rows: 'fromAndCurrent', limit: 'open' }, loads: [page('g', 5, 5), tie('l')], window: 'abefghijkl' },
        // `whereFrom` only: the page holds what core asks for, and the window fills.
        { cursorPage: { rows: 'from', limit: 'asked' }, loads: [page('g', 5, 5), tie('l')], window: 'abefghijkl' },
        // A page of CONTINUATION_LIMIT rows: core asks again from the page's end until the window is full.
        { cursorPage: { rows: 'from', limit: 'continuation' }, loads: [page('g', 5, 5), tie('i'), page('i', 3, 7), tie('k'), page('k', 1, 9), tie('l')], window: 'abefghijkl' },
        { cursorPage: { rows: 'from', limit: 'open' }, loads: [page('g', 5, 5), tie('l')], window: 'abefghijkl' },
    ]
    for (const { cursorPage, loads, window } of cases) {
        it(`a page of ${cursorPage.rows === 'from' ? 'whereFrom' : 'or(whereFrom, whereCurrent)'} with the ${cursorPage.limit} limit`, async () => {
            const result = await windowOf5(`c-${cursorPage.rows}-${cursorPage.limit}`, { lexical: true, autoIndex: true, cursorPage })
            expect(result.afterWindowOf10).toEqual({ loads, window })
        })
    }
})

describe('the full loads that the adapter receives (lexical order, autoIndex eager)', () => {
    // The whole JSON of one repair load and one cursor load, not the short form: a later release
    // candidate that changes any key shows here. The cursor load's `limit` is the rows still needed
    // plus the pending optimistic rows (none here), so it is not an exact page size.
    it('a repair after a delete in the window, and the cursor page of a move to 10 rows', async () => {
        const source = recordingCollection('full-loads', notes(), { lexical: true, autoIndex: true })
        const view = createLiveQueryCollection((q) =>
            q
                .from({ note: source.collection })
                .orderBy(({ note }) => note.title)
                .limit(5)
        )
        await view.preload()
        await source.idle()
        source.remove(testId('n17'))
        await source.idle()
        await view.utils.setWindow({ offset: 0, limit: 10 })
        await source.idle()
        const loads = source.loads as { refetch?: boolean; orderBy?: unknown; cursor?: unknown }[]
        expect(loads.find((load) => load.refetch && load.orderBy)).toMatchInlineSnapshot(`
          {
            "limit": 5,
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
            "refetch": true,
            "signal": true,
            "subscription": true,
          }
        `)
        expect(loads.find((load) => load.cursor)).toMatchInlineSnapshot(`
          {
            "cursor": {
              "whereCurrent": {
                "eq": [
                  {
                    "ref": "title",
                  },
                  {
                    "val": "f",
                  },
                ],
              },
              "whereFrom": {
                "gt": [
                  {
                    "ref": "title",
                  },
                  {
                    "val": "f",
                  },
                ],
              },
            },
            "limit": 5,
            "offset": 5,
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
          }
        `)
        await view.cleanup()
    })
})
