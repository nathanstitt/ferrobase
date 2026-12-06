// Facts about TanStack DB 1.0.0-rc.1.6 that the null plan depends on (docs/plans/2026-12-06-null-three-valued-logic.md).
// Each test states what TanStack DB does today. When one fails after an upgrade, the plan's decision D1, D8 or D11 changes.
// The rows hold `null`, as the server's rows do. Only the last test has a field that is left out (`undefined`).
import { and, BasicIndex, createCollection, createLiveQueryCollection, eq, gt, inArray, isNull, isUndefined, localOnlyCollectionOptions, lt, not, or } from '@tanstack/db'
import type { IR } from '@tanstack/db'
import { describe, expect, it } from 'vitest'

type Fact = { id: string; t: string | null; u: string | null; n: number | null; b: boolean | null }
type Ref = { t: never; u: never; n: never; b: never; m: never }
const ROWS: Fact[] = [
    { id: 'a', t: 'x', u: 'x', n: 1, b: true },
    { id: 'b', t: 'y', u: 'z', n: 5, b: false },
    { id: 'c', t: null, u: null, n: null, b: null },
]

/** The two index modes: none (the default of a local collection), and the eager BasicIndex of `ferrobaseCollection`. */
const INDEXES = ['no index', 'eager BasicIndex'] as const
type IndexMode = (typeof INDEXES)[number]

async function keptOf<R extends { id: string }>(rows: R[], where: (row: Ref) => IR.BasicExpression<boolean>, index: IndexMode): Promise<string[]> {
    const indexOptions = index === 'eager BasicIndex' ? { autoIndex: 'eager' as const, defaultIndexType: BasicIndex } : {}
    const local = createCollection(localOnlyCollectionOptions({ getKey: (row: R) => row.id, initialData: rows, ...indexOptions }))
    const view = createLiveQueryCollection((q) => q.from({ row: local }).where(({ row }) => where(row as never)))
    await view.preload()
    return view.toArray.map((row) => row.id).sort()
}

const kept = (where: (row: Ref) => IR.BasicExpression<boolean>, index: IndexMode = 'no index') => keptOf(ROWS, where, index)

describe.each(INDEXES)('TanStack DB and null, %s', (index) => {
    it.each<[string, (row: Ref) => IR.BasicExpression<boolean>, string[]]>([
        ['not(eq(f, v)) keeps no row where f is null', (row) => not(eq(row.t, 'x')), ['b']],
        ['eq(f, null) keeps no row', (row) => eq(row.t, null), []],
        ['not(eq(f, null)) keeps no row', (row) => not(eq(row.t, null)), []],
        ['inArray drops a null of the list', (row) => inArray(row.t, ['x', null]), ['a']],
        ['D1: not(inArray(f, [v, null])) keeps a row whose value is not in the list', (row) => not(inArray(row.t, ['x', null])), ['b']],
        ['D8: inArray(f, []) is unknown on a null field', (row) => not(inArray(row.t, [])), ['a', 'b']],
        ['isNull is never unknown', (row) => not(isNull(row.t)), ['a', 'b']],
        ['or with a true part is true', (row) => or(eq(row.t, 'x'), isNull(row.t)), ['a', 'c']],
        ['not(and(..)) with an unknown part and no false part keeps no such row', (row) => not(and(eq(row.t, 'x'), eq(row.n, 1))), ['b']],
        ['eq(f, g) is unknown when both fields are null', (row) => eq(row.t, row.u), ['a']],
        ['not(eq(f, g)) keeps no row where both fields are null', (row) => not(eq(row.t, row.u)), ['b']],
        ['not(or(..)) with an unknown part and no true part keeps no such row', (row) => not(or(eq(row.t, 'w'), eq(row.n, 1))), ['b']],
        ['not(gt(f, v)) on a number field keeps no row where f is null', (row) => not(gt(row.n, 1)), ['a']],
        // A run-time `undefined` is unknown, as null is.
        ['eq(f, undefined) keeps no row', (row) => eq(row.t, undefined as never), []],
        ['not(eq(f, undefined)) keeps no row', (row) => not(eq(row.t, undefined as never)), []],
        ['not(gt(undefined, f)) keeps no row', (row) => not(gt(undefined as never, row.n)), []],
        ['inArray drops an undefined of the list', (row) => inArray(row.t, ['x', undefined]), ['a']],
        ['not(inArray(f, [v, undefined])) keeps a row whose value is not in the list', (row) => not(inArray(row.t, ['x', undefined])), ['b']],
        // A list that is not an array is the empty list: false on a value, unknown on a null field.
        ['inArray(f, undefined) keeps no row', (row) => inArray(row.t, undefined as never), []],
        ['not(inArray(f, undefined)) keeps each row with a value', (row) => not(inArray(row.t, undefined as never)), ['a', 'b']],
        ['not(inArray(f, null)) keeps each row with a value', (row) => not(inArray(row.t, null as never)), ['a', 'b']],
    ])('%s', async (_name, where, expected) => {
        expect(await kept(where, index)).toEqual(expected)
    })

    // A field that a row leaves out is `undefined`. Server rows hold every field (null for no value); only an optimistic
    // row whose insert left a field out has `undefined`. isNull and isUndefined tell the two apart; a comparison does not.
    it('isNull of a field that is left out, and isUndefined of a null field', async () => {
        const rows: { id: string; m?: string | null }[] = [{ id: 'd' }, { id: 'e', m: null }, { id: 'f', m: 'v' }]
        const results = {
            'isNull(m)': await keptOf(rows, (row) => isNull(row.m), index),
            'isUndefined(m)': await keptOf(rows, (row) => isUndefined(row.m), index),
            'not(isNull(m))': await keptOf(rows, (row) => not(isNull(row.m)), index),
            'eq(m, v)': await keptOf(rows, (row) => eq(row.m, 'v'), index),
            'not(eq(m, v))': await keptOf(rows, (row) => not(eq(row.m, 'v')), index),
        }
        expect(results).toEqual({
            'isNull(m)': ['e'],
            'isUndefined(m)': ['d'],
            'not(isNull(m))': ['d', 'f'],
            'eq(m, v)': ['f'],
            'not(eq(m, v))': [],
        })
    })
})

describe('TanStack DB and values of two kinds', () => {

    // D11. The server gives: eq of two kinds false, each ordering of two kinds false, a boolean equal to 0 or 1.
    // The values on the right are what TanStack DB gives today; a difference from the server is a known limit (README).
    it('records the result for values of two kinds', async () => {
        const results = {
            'eq(t, 5)': await kept((row) => eq(row.t, 5 as never)),
            'not(eq(t, 5))': await kept((row) => not(eq(row.t, 5 as never))),
            'gt(t, 5)': await kept((row) => gt(row.t, 5 as never)),
            'lt(t, 5)': await kept((row) => lt(row.t, 5 as never)),
            'not(gt(t, 5))': await kept((row) => not(gt(row.t, 5 as never))),
            'eq(b, 1)': await kept((row) => eq(row.b, 1 as never)),
        }
        expect(results).toMatchInlineSnapshot(`
          {
            "eq(b, 1)": [],
            "eq(t, 5)": [],
            "gt(t, 5)": [],
            "lt(t, 5)": [],
            "not(eq(t, 5))": [
              "a",
              "b",
            ],
            "not(gt(t, 5))": [
              "a",
              "b",
            ],
          }
        `)
    })
})
