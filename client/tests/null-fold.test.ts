// Proof 4 of the null design (spec section 9): for random `where` trees with null literals, the rows that `holds` keeps
// for the folded filter (`translateWhere`) are the rows that TanStack DB keeps for the `where` itself. TanStack DB
// evaluates each `where` by its real path, a live query over a local collection, with no index and with the eager
// BasicIndex of `ferrobaseCollection`.
//
// Two checks on each row, with no exception:
// - the fold: the folded filter keeps the row exactly when the tree before the fold is true (`holds`);
// - TanStack DB: it keeps the row exactly when the tree before the fold is true with each leaf of two kinds at TanStack
//   DB's own value for that leaf on that row (the rows of the leaf and of its `not`, from its real evaluator).
// Decision D11 is the one known limit: a comparison of values of two kinds (a boolean, a number and a text against each
// other) can differ between the server's rule and TanStack DB's. The second check takes it into account leaf by leaf,
// and the test counts each leaf of two kinds whose value alone changes the tree's result. A leaf of one kind must agree
// with the server on each row.
// The rows hold `null` for no value, as the server's rows do; a field left out (`undefined`) is not in this domain.
import { BasicIndex, createCollection, createLiveQueryCollection, IR, localOnlyCollectionOptions, not } from '@tanstack/db'
import { describe, expect, it } from 'vitest'
import { holds, translateWhere } from '../src/collection.ts'
import type { Expr, Scalar } from '../src/protocol.ts'
import { build, type FieldSpec, type Leaf, random, type Refs, type TreeOptions, type Truth, type Where } from './null-trees.ts'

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
        const shapes = new Map<string, number>()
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
            const tanstack = new Map<Leaf<Name>, Map<string, Truth>>()
            for (const leaf of tree.leaves) {
                tanstack.set(leaf, await tanstackTruthOf(leaf.text, leaf.where))
                shapes.set(leaf.shape, (shapes.get(leaf.shape) ?? 0) + 1)
            }
            leavesOfTwoKinds += tree.leaves.filter((leaf) => leaf.twoKinds !== null).length
            for (const row of ROWS) {
                const where = `seed ${seed}: ${tree.text} on the row ${row.id}`
                const server = (leaf: Leaf<Name>) => truthOf(leaf.raw, row)
                const inTanstack = (leaf: Leaf<Name>) => tanstack.get(leaf)?.get(row.id) ?? null
                const raw = truthOf(tree.raw, row)
                if (tree.truth(server) !== raw) {
                    failures.push(`${where}: the generator's three values differ from holds`)
                }
                truths[raw === null ? 'unknown' : raw ? 'true' : 'false'] += 1
                foldChanged += Number(truthOf(folded, row) !== raw)
                // The fold theorem, with no exception: the folded filter keeps a row exactly when the tree before the fold is true.
                if (holds(folded, row) !== (raw === true)) {
                    failures.push(`${where}: the fold ${holds(folded, row) ? 'keeps' : 'drops'} it`)
                }
                // Each leaf of one kind: TanStack DB's three values are the server's.
                for (const leaf of tree.leaves.filter((leaf) => leaf.twoKinds === null && inTanstack(leaf) !== server(leaf))) {
                    failures.push(`seed ${seed}: the leaf ${leaf.text} differs on the row ${row.id}`)
                }
                // TanStack DB keeps the row exactly when the tree is true with each leaf of two kinds at TanStack DB's own value.
                const mixed = tree.truth((leaf) => (leaf.twoKinds === null ? server(leaf) : inTanstack(leaf)))
                if ((mixed === true) !== kept.has(row.id)) {
                    failures.push(`${where}: TanStack DB ${kept.has(row.id) ? 'keeps' : 'drops'} it`)
                }
                if ((mixed === true) === (raw === true)) {
                    continue
                }
                // D11: count each leaf of two kinds whose value alone changes the tree's result.
                for (const limit of tree.leaves.filter((leaf) => leaf.twoKinds !== null && inTanstack(leaf) !== server(leaf))) {
                    const alone = tree.truth((leaf) => (leaf === limit ? inTanstack(leaf) : server(leaf)))
                    if ((alone === true) !== (raw === true)) {
                        const kinds = limit.twoKinds ?? ''
                        exceptions.set(kinds, (exceptions.get(kinds) ?? 0) + 1)
                    }
                }
            }
        }
        expect(failures.slice(0, 20)).toEqual([])
        // The leaves of each form (1000 seeds: 139 `inArray` with a null item, 102 with an empty list, 415 `isNull`, 75 of
        // a field against a field).
        expect(shapes.get('in with null')).toBeGreaterThan(80)
        expect(shapes.get('empty in')).toBeGreaterThan(60)
        expect(shapes.get('isNull')).toBeGreaterThan(250)
        expect(shapes.get('two fields')).toBeGreaterThan(40)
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
