// Proof 4 of the null design (spec section 9): for random `where` trees with null literals, the rows that `holds` keeps
// for the folded filter (`translateWhere`) are the rows that TanStack DB keeps for the `where` itself. TanStack DB
// evaluates each `where` by its real path, a live query over a local collection, with no index and with the eager
// BasicIndex of `ferrobaseCollection`.
//
// The one known limit in this domain is decision D11: a comparison of values of two kinds (a boolean, a number and a
// text against each other). There the server's rule and TanStack DB's can differ. The test does not skip it: it asks
// TanStack DB for the three values of each leaf (the rows of the leaf and of its `not`), and it accepts a different row
// only when a leaf of two kinds differs on that row. It counts each such row. A leaf of one kind must agree on each row.
// The rows hold `null` for no value, as the server's rows do; a field left out (`undefined`) is not in this domain.
import { BasicIndex, createCollection, createLiveQueryCollection, IR, localOnlyCollectionOptions, not } from '@tanstack/db'
import { describe, expect, it } from 'vitest'
import { holds, translateWhere } from '../src/collection.ts'
import type { Expr, Scalar } from '../src/protocol.ts'
import { build, type FieldSpec, random, type Refs, type TreeOptions, type Where } from './null-trees.ts'

type Name = 'a' | 'b' | 'n' | 'f'
type Item = { id: string } & Record<Name, Scalar>

const FIELDS: readonly FieldSpec<Name>[] = [
    { name: 'a', kind: 'text', literals: ['', '1', 'a', 'b'] },
    { name: 'b', kind: 'text', literals: ['', '1', 'a', 'b'] },
    { name: 'n', kind: 'number', literals: [0, 1, 2] },
    { name: 'f', kind: 'boolean', literals: [true, false] },
]
const OPTIONS: TreeOptions<Name> = { fields: FIELDS, twoKinds: 0.1 }

// Each combination of the values of the four fields, null among them: 5 * 5 * 4 * 3 rows.
const valuesOf = (spec: FieldSpec<Name>): Scalar[] => [null, ...spec.literals]
const [A, B, N, F] = FIELDS.map(valuesOf) as [Scalar[], Scalar[], Scalar[], Scalar[]]
const ROWS: Item[] = A.flatMap((a) => B.flatMap((b) => N.flatMap((n) => F.map((f) => ({ id: JSON.stringify([a, b, n, f]), a, b, n, f })))))

// The fields as IR references of one segment, the form that `translateWhere` reads (a builder keeps an IR node that it gets).
const REFS = { a: new IR.PropRef(['a']), b: new IR.PropRef(['b']), n: new IR.PropRef(['n']), f: new IR.PropRef(['f']) } as unknown as Refs<Name>

const INDEXES = ['no index', 'eager BasicIndex'] as const
const SEEDS = 1000

type Truth = boolean | null

/** The three values of a client tree by the server's rules (`holds`): true, false, or null for unknown. */
function truthOf(tree: Expr, row: Item): Truth {
    return holds(tree, row) ? true : holds({ not: tree }, row) ? false : null
}

describe.each(INDEXES)('the fold of a null literal, %s', (index) => {
    it(`keeps the rows that TanStack DB keeps, for ${SEEDS} random trees with null literals`, async () => {
        const indexOptions = index === 'eager BasicIndex' ? { autoIndex: 'eager' as const, defaultIndexType: BasicIndex } : {}
        const local = createCollection(localOnlyCollectionOptions({ getKey: (row: Item) => row.id, initialData: ROWS, ...indexOptions }))
        const keptBy = async (where: Where<Name>): Promise<Set<string>> => {
            const view = createLiveQueryCollection((q) => q.from({ row: local }).where(({ row }) => where(row as never)))
            await view.preload()
            const ids = new Set(view.toArray.map((row) => row.id))
            await view.cleanup()
            return ids
        }
        // The three values of a leaf in TanStack DB: the rows of the leaf are true, the rows of its `not` are false.
        const leafTruths = new Map<string, Map<string, Truth>>()
        const tanstackTruthOf = async (text: string, where: Where<Name>): Promise<Map<string, Truth>> => {
            const known = leafTruths.get(text)
            if (known) {
                return known
            }
            const yes = await keptBy(where)
            const no = await keptBy((row) => not(where(row)))
            const truths = new Map(ROWS.map((row): [string, Truth] => [row.id, yes.has(row.id) ? true : no.has(row.id) ? false : null]))
            leafTruths.set(text, truths)
            return truths
        }

        const failures: string[] = []
        const exceptions = new Map<string, number>()
        const truths = { true: 0, false: 0, unknown: 0 }
        let foldChanged = 0
        let nullEven = 0
        let nullOdd = 0
        let deepNot = 0
        let leavesOfTwoKinds = 0
        for (let seed = 1; seed <= SEEDS; seed++) {
            const tree = build(random(seed), 3, OPTIONS)
            const kept = await keptBy(tree.where)
            const folded = translateWhere(tree.where(REFS))
            expect(folded, tree.text).not.toBeNull()
            if (folded === null) {
                continue
            }
            nullEven += Number(tree.nullEven > 0)
            nullOdd += Number(tree.nullOdd > 0)
            deepNot += Number(tree.notDepth >= 3)
            const leaves = await Promise.all(tree.leaves.map(async (leaf) => ({ leaf, truths: await tanstackTruthOf(leaf.text, leaf.where) })))
            leavesOfTwoKinds += leaves.filter(({ leaf }) => leaf.twoKinds !== null).length
            for (const row of ROWS) {
                const raw = truthOf(tree.raw, row)
                truths[raw === null ? 'unknown' : raw ? 'true' : 'false'] += 1
                foldChanged += Number(truthOf(folded, row) !== raw)
                // Each leaf: TanStack DB's three values against the server's rules, on the tree before the fold.
                const differing = leaves.filter(({ leaf, truths: of }) => of.get(row.id) !== truthOf(leaf.raw, row))
                for (const { leaf } of differing.filter(({ leaf }) => leaf.twoKinds === null)) {
                    failures.push(`seed ${seed}: the leaf ${leaf.text} differs on the row ${row.id}`)
                }
                if (holds(folded, row) === kept.has(row.id)) {
                    continue
                }
                const limit = differing.find(({ leaf }) => leaf.twoKinds !== null)
                if (limit === undefined) {
                    failures.push(`seed ${seed}: ${tree.text} on the row ${row.id}: TanStack DB ${kept.has(row.id) ? 'keeps' : 'drops'} it`)
                    continue
                }
                const kinds = limit.leaf.twoKinds ?? ''
                exceptions.set(kinds, (exceptions.get(kinds) ?? 0) + 1)
            }
        }
        expect(failures.slice(0, 20)).toEqual([])
        // The generator reaches each hard case: null literals at each polarity, `not` to depth 3, each of the three values,
        // and rows whose three-valued value the fold changed (unknown made true or false) while the kept rows stay the same.
        // The seeds are fixed, so the counts are too (1000 seeds: 209 trees with a null at an even depth, 96 at an odd
        // depth, 10 with `not` at depth 3, 34269 rows that the fold changed); the bounds are below them.
        expect(nullEven).toBeGreaterThan(150)
        expect(nullOdd).toBeGreaterThan(60)
        expect(deepNot).toBeGreaterThanOrEqual(5)
        expect(truths.true).toBeGreaterThan(ROWS.length * SEEDS * 0.1)
        expect(truths.false).toBeGreaterThan(ROWS.length * SEEDS * 0.1)
        expect(truths.unknown).toBeGreaterThan(ROWS.length * SEEDS * 0.1)
        expect(foldChanged).toBeGreaterThan(20_000)
        // D11, the one known limit, is reached and counted; it is the only reason for a different row. TanStack DB orders
        // two kinds with JavaScript's `<` and `>` (`'' < 1`, `true > 0`), gives true for `gte` and `lte` of two values that
        // JavaScript cannot order (`gte(0, 'a')`), and keeps `eq(true, 1)` false. The server gives false for an ordering of
        // two kinds and true for `eq(true, 1)`.
        expect(leavesOfTwoKinds).toBeGreaterThan(50)
        expect([...exceptions.keys()].sort()).toEqual(['boolean and number', 'boolean and string', 'number and string'])
    })
})
