// Facts about TanStack DB 1.0.0-rc.1.6 that the null plan depends on (docs/plans/2026-12-06-null-three-valued-logic.md).
// Each test states what TanStack DB does today. When one fails after an upgrade, the plan's decision D1, D8 or D11 changes.
import { and, createCollection, createLiveQueryCollection, eq, gt, inArray, isNull, localOnlyCollectionOptions, lt, not, or } from '@tanstack/db'
import type { IR } from '@tanstack/db'
import { describe, expect, it } from 'vitest'

type Fact = { id: string; t: string | null; n: number | null; b: boolean | null }
type Ref = { t: never; n: never; b: never }
const ROWS: Fact[] = [
    { id: 'a', t: 'x', n: 1, b: true },
    { id: 'b', t: 'y', n: 5, b: false },
    { id: 'c', t: null, n: null, b: null },
]

async function kept(where: (row: Ref) => IR.BasicExpression<boolean>): Promise<string[]> {
    const local = createCollection(localOnlyCollectionOptions({ getKey: (row: Fact) => row.id, initialData: ROWS }))
    const view = createLiveQueryCollection((q) => q.from({ row: local }).where(({ row }) => where(row as never)))
    await view.preload()
    return view.toArray.map((row) => row.id).sort()
}

describe('TanStack DB and null', () => {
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
    ])('%s', async (_name, where, expected) => {
        expect(await kept(where)).toEqual(expected)
    })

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
