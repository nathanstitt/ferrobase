// Proof 4 of the null design (spec section 9), with strict kinds: for random `where` trees with null and `undefined`
// literals and with comparisons of values of two kinds, `translateWhere` either refuses the tree, or gives a folded filter
// whose rows (by `holds`, the server's rules) are the rows that TanStack DB keeps for the `where` itself. TanStack DB
// evaluates each `where` by its real path, a live query over a local collection, with no index and with the eager
// BasicIndex of `ferrobaseCollection`.
//
// For each tree:
// - a tree with a leaf that compares values of two kinds is refused with `kind_mismatch`, and the error names the kinds
//   of the first such leaf. A tree with no such leaf is not refused.
// - for a tree that is not refused, on each row, with no exception:
//   - the fold: the folded filter keeps the row exactly when the tree before the fold is true (`holds`);
//   - each leaf: TanStack DB's three values (the rows of the leaf and of its `not`) are the server's;
//   - the whole tree: TanStack DB keeps the row exactly when the tree before the fold is true by the server's rules.
// An `undefined` literal (a variable with no value) folds as a null literal; an `undefined` list is the empty list.
// The rows hold `null` for no value, as the server's rows do; a field left out (`undefined`) is not in this domain.
import { BasicIndex, createCollection, createLiveQueryCollection, IR, localOnlyCollectionOptions, not } from '@tanstack/db'
import { describe, expect, it } from 'vitest'
import { holds, translateWhere } from '../src/collection.ts'
import { type Expr, FerrobaseError, type Scalar } from '../src/protocol.ts'
import { bool, collection, defineSchema, int, text } from '../src/schema.ts'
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

/** The schema of the rows, which `translateWhere` reads for the kind of each field. */
const DEFINITION = defineSchema({ rows: collection({ fields: { a: text(), b: text(), n: int(), f: bool() } }) }).rows.compiled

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

/** The error of `translateWhere`, or the folded filter. */
function translated(where: IR.BasicExpression): { folded: Expr | null; error: unknown } {
    try {
        return { folded: translateWhere(where, DEFINITION), error: null }
    } catch (error) {
        return { folded: null, error }
    }
}

/** The kinds of a leaf as the error names them: `string` of the generator is `text`. */
const kindWords = (twoKinds: string) => twoKinds.split(' and ').map((kind) => (kind === 'string' ? 'text' : kind))

describe.each(INDEXES)('the fold of null and undefined, and strict kinds, %s', (index) => {
    it(`refuses each tree with values of two kinds and keeps the rows that TanStack DB keeps for every other tree, for ${SEEDS} random trees`, async () => {
        const indexOptions = index === 'eager BasicIndex' ? { autoIndex: 'eager' as const, defaultIndexType: BasicIndex } : {}
        const local = createCollection(localOnlyCollectionOptions({ getKey: (row: Item) => row.id, initialData: ROWS, ...indexOptions }))
        // The rows that the live query of a `where` keeps, by the text that names the `where`. A text names one `where`, of a
        // tree or of a leaf: half of the trees are one leaf, `not(<leaf>)` is also the `not` query of that leaf, and trees
        // come back over the seeds. So each `where` runs one time (a live query is the cost of this test).
        const keptOf = new Map<string, Set<string>>()
        const keptBy = async (text: string, where: Where<Name>): Promise<Set<string>> => {
            const known = keptOf.get(text)
            if (known) {
                return known
            }
            const view = createLiveQueryCollection((q) => q.from({ row: local }).where(({ row }) => where(row as never)))
            await view.preload()
            const ids = new Set(view.toArray.map((row) => row.id))
            await view.cleanup()
            keptOf.set(text, ids)
            return ids
        }
        // The three values of a leaf in TanStack DB: the rows of the leaf are true, the rows of its `not` are false.
        const leafTruths = new Map<string, Map<string, Truth>>()
        const tanstackTruthOf = async (text: string, where: Where<Name>): Promise<Map<string, Truth>> => {
            const known = leafTruths.get(text)
            if (known) {
                return known
            }
            const yes = await keptBy(text, where)
            const no = await keptBy(`not(${text})`, (row) => not(where(row)))
            const truths = new Map(ROWS.map((row): [string, Truth] => [row.id, yes.has(row.id) ? true : no.has(row.id) ? false : null]))
            leafTruths.set(text, truths)
            return truths
        }
        // The three values of a leaf by the server's rules, on each row: a leaf comes back in many trees, and its text names
        // it (as for TanStack DB's values above), so each leaf is evaluated on the rows one time.
        const serverTruths = new Map<string, Map<string, Truth>>()
        const serverTruthOf = (leaf: Leaf<Name>): Map<string, Truth> => {
            const known = serverTruths.get(leaf.text)
            if (known) {
                return known
            }
            const truths = new Map(ROWS.map((row): [string, Truth] => [row.id, truthOf(leaf.raw, row)]))
            serverTruths.set(leaf.text, truths)
            return truths
        }

        const failures: string[] = []
        const truths = { true: 0, false: 0, unknown: 0 }
        const shapes = new Map<string, number>()
        const refusedKinds = new Set<string>()
        let refused = 0
        let checked = 0
        let foldChanged = 0
        let nullEven = 0
        let nullOdd = 0
        let undefinedEven = 0
        let undefinedOdd = 0
        let deepNot = 0
        for (let seed = 1; seed <= SEEDS; seed++) {
            const tree = build(random(seed), 3, OPTIONS)
            const { folded, error } = translated(tree.where(REFS))
            const firstOfTwoKinds = tree.leaves.find((leaf) => leaf.twoKinds !== null)
            for (const leaf of tree.leaves) {
                shapes.set(leaf.shape, (shapes.get(leaf.shape) ?? 0) + 1)
            }
            if (firstOfTwoKinds?.twoKinds) {
                refused += 1
                refusedKinds.add(firstOfTwoKinds.twoKinds)
                // The error names two of the leaf's kinds (an `inArray` list can hold a third).
                const words = kindWords(firstOfTwoKinds.twoKinds)
                const named = error instanceof FerrobaseError && error.code === 'kind_mismatch' && words.filter((word) => error.message.includes(`${word} `)).length >= 2
                if (!named) {
                    failures.push(`seed ${seed}: ${tree.text} is not refused with kind_mismatch for ${words.join(' and ')} (${error instanceof Error ? error.message : JSON.stringify(folded)})`)
                }
                continue
            }
            if (folded === null) {
                failures.push(`seed ${seed}: ${tree.text} is refused: ${error instanceof Error ? error.message : String(error)}`)
                continue
            }
            checked += 1
            nullEven += Number(tree.nullEven > 0)
            nullOdd += Number(tree.nullOdd > 0)
            undefinedEven += Number(tree.undefinedEven > 0)
            undefinedOdd += Number(tree.undefinedOdd > 0)
            deepNot += Number(tree.notDepth >= 3)
            const kept = await keptBy(tree.text, tree.where)
            const tanstack = new Map<Leaf<Name>, Map<string, Truth>>()
            for (const leaf of tree.leaves) {
                tanstack.set(leaf, await tanstackTruthOf(leaf.text, leaf.where))
            }
            const serverOf = new Map(tree.leaves.map((leaf) => [leaf, serverTruthOf(leaf)]))
            for (const row of ROWS) {
                // Made only for a failure: the text of a tree is long, and most rows pass.
                const where = () => `seed ${seed}: ${tree.text} on the row ${row.id}`
                // Null is a value (unknown) here, so a missing entry throws and is not read as one.
                const server = (leaf: Leaf<Name>): Truth => {
                    const truth = serverOf.get(leaf)?.get(row.id)
                    if (truth === undefined) throw new Error(`seed ${seed}: no server value of the leaf ${leaf.text} on the row ${row.id}`)
                    return truth
                }
                const raw = truthOf(tree.raw, row)
                if (tree.truth(server) !== raw) {
                    failures.push(`${where()}: the generator's three values differ from holds`)
                }
                truths[raw === null ? 'unknown' : raw ? 'true' : 'false'] += 1
                foldChanged += Number(truthOf(folded, row) !== raw)
                // The fold theorem: the folded filter keeps a row exactly when the tree before the fold is true.
                if (holds(folded, row) !== (raw === true)) {
                    failures.push(`${where()}: the fold ${holds(folded, row) ? 'keeps' : 'drops'} it`)
                }
                // Each leaf: TanStack DB's three values are the server's.
                for (const leaf of tree.leaves.filter((leaf) => tanstack.get(leaf)?.get(row.id) !== server(leaf))) {
                    failures.push(`seed ${seed}: the leaf ${leaf.text} differs on the row ${row.id}`)
                }
                // The whole tree: TanStack DB keeps the row exactly when the server's value is true.
                if (kept.has(row.id) !== (raw === true)) {
                    failures.push(`${where()}: TanStack DB ${kept.has(row.id) ? 'keeps' : 'drops'} it`)
                }
            }
        }
        expect(failures.slice(0, 20)).toEqual([])
        // Each form of leaf is drawn (the seeds are fixed, so the counts are too; the bounds are below them).
        expect(shapes.get('in with null')).toBeGreaterThan(80)
        expect(shapes.get('empty in')).toBeGreaterThan(60)
        expect(shapes.get('undefined list')).toBeGreaterThan(20)
        expect(shapes.get('isNull')).toBeGreaterThan(250)
        expect(shapes.get('two fields')).toBeGreaterThan(40)
        expect(shapes.get('two literals')).toBeGreaterThan(40)
        // Each pair of kinds is refused, and most trees are checked.
        expect([...refusedKinds]).toEqual(expect.arrayContaining(['boolean and number', 'boolean and string', 'number and string']))
        expect(refused).toBeGreaterThan(100)
        expect(checked).toBeGreaterThan(SEEDS / 2)
        // The checked trees reach each hard case: null and `undefined` literals at each polarity, `not` to depth 3, each of
        // the three values, and rows whose three-valued value the fold changed (unknown made true or false).
        expect(nullEven).toBeGreaterThan(150)
        expect(nullOdd).toBeGreaterThan(60)
        expect(undefinedEven).toBeGreaterThan(50)
        expect(undefinedOdd).toBeGreaterThan(20)
        expect(deepNot).toBeGreaterThanOrEqual(5)
        expect(truths.true).toBeGreaterThan(ROWS.length * checked * 0.1)
        expect(truths.false).toBeGreaterThan(ROWS.length * checked * 0.1)
        expect(truths.unknown).toBeGreaterThan(ROWS.length * checked * 0.1)
        expect(foldChanged).toBeGreaterThan(10_000)
    })
})
