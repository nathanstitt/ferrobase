// Random `where` trees with null and `undefined` literals, for the proofs of the null design (spec section 9, proofs 1
// and 4): `null-fold.test.ts` (the fold against TanStack DB's evaluator) and `collection.test.ts` (against the real
// server). Each tree comes with its own client tree before the fold (`raw`), its leaves, and counts of the hard cases, so
// that a test can assert that the generator makes them. An `undefined` literal is a variable with no value at run time
// (`useState<string>()`): TanStack DB reads it as unknown, as a null, so its raw tree is the null literal.
import { and, eq, gt, gte, inArray, isNull, lt, lte, not, or } from '@tanstack/db'
import type { IR } from '@tanstack/db'
import type { Expr, Scalar } from '../src/protocol.ts'

/** A small seeded generator (mulberry32), as in keys-property.test.ts. */
export function random(seed: number): () => number {
    let state = seed >>> 0
    return () => {
        state = (state + 0x6d2b79f5) >>> 0
        let t = state
        t = Math.imul(t ^ (t >>> 15), t | 1)
        t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296
    }
}

/** A field of the rows: its name and the literals of its kind (without null). */
export interface FieldSpec<F extends string> {
    name: F
    kind: 'text' | 'number' | 'boolean'
    literals: readonly Scalar[]
}

/** The refs of a row, as a `where` callback gets them. */
export type Refs<F extends string> = Record<F, never>
export type Where<F extends string> = (row: Refs<F>) => IR.BasicExpression<boolean>

/** A literal of a `where`: a scalar, or `undefined` (a variable with no value). */
type Literal = Scalar | undefined

/** One leaf of a tree: a comparison, `inArray` or `isNull`. */
export interface Leaf<F extends string> {
    where: Where<F>
    raw: Expr
    text: string
    /**
     * For a leaf that compares values of two kinds, the kinds, as `boolean and number`; else null. The client refuses
     * such a leaf (`kind_mismatch`).
     */
    twoKinds: string | null
    /** The form of the leaf, for the coverage counts of a test. */
    shape: 'field and literal' | 'two literals' | 'two fields' | 'in' | 'in with null' | 'empty in' | 'undefined list' | 'isNull'
}

/** A three-valued value: `null` is unknown. */
export type Truth = boolean | null

/** A random tree: the `where`, the client tree before the fold, a text that names it, and its leaves. */
export interface Tree<F extends string> {
    where: Where<F>
    raw: Expr
    text: string
    leaves: Leaf<F>[]
    /** The three-valued value of the tree (spec 3.1), with the value of each leaf from `of`. */
    truth: (of: (leaf: Leaf<F>) => Truth) => Truth
    /** The parts of the top `and`, nested `and`s split, as TanStack DB splits a `where` (`splitAndClausesRecursive`). */
    conjuncts: Tree<F>[]
    /** Null and `undefined` literals under an even number of `not` (also zero), and under an odd number. */
    nullEven: number
    nullOdd: number
    /** Of those, the `undefined` literals (an `undefined` list counts as one). */
    undefinedEven: number
    undefinedOdd: number
    /** The most `not` on one path. */
    notDepth: number
}

/** How the generator draws: the fields, and the chance that an operand of a comparison is of another kind. */
export interface TreeOptions<F extends string> {
    fields: readonly FieldSpec<F>[]
    twoKinds: number
}

type Operator = typeof eq
const OPERATORS: readonly [Operator, 'eq' | 'gt' | 'gte' | 'lt' | 'lte'][] = [
    [eq, 'eq'],
    [gt, 'gt'],
    [gte, 'gte'],
    [lt, 'lt'],
    [lte, 'lte'],
]

const show = (value: Literal): string => (value === undefined ? 'undefined' : JSON.stringify(value))
const showList = (list: readonly Literal[] | undefined): string => (list === undefined ? 'undefined' : `[${list.map(show).join(', ')}]`)
const isUnknownLiteral = (value: Literal): boolean => value === null || value === undefined

/**
 * A random `where` of depth at most `depth`, with null and `undefined` literals at each polarity and `not` at each level.
 * A comparison has a field against a literal (on either side), a field against another field, or two literals. A
 * literal is null or `undefined` with a chance of one in four.
 */
export function build<F extends string>(pick: () => number, depth: number, options: TreeOptions<F>, negated = false): Tree<F> {
    const choose = <T>(items: readonly T[]): T => items[Math.floor(pick() * items.length)] as T
    const kinds = ['compare', 'compare', 'in', 'isNull'] as const
    const kind = depth === 0 ? choose(kinds) : choose([...kinds, 'and', 'or', 'not', 'not'] as const)
    if (kind === 'and' || kind === 'or') {
        const [head, ...tail] = Array.from({ length: 1 + Math.floor(pick() * 3) }, () => build(pick, depth - 1, options, negated))
        if (head === undefined) {
            throw new Error('a part list has at least one part')
        }
        const parts = [head, ...tail]
        const join = kind === 'and' ? and : or
        // A builder of TanStack DB takes at least two parts: one part stands alone.
        const where: Where<F> = (row) => {
            const [second, ...rest] = tail.map((part) => part.where(row))
            return second === undefined ? head.where(row) : join(head.where(row), second, ...rest)
        }
        const truth = (of: (leaf: Leaf<F>) => Truth): Truth => {
            const values = parts.map((part) => part.truth(of))
            const [decides, other] = kind === 'and' ? [false, true] : [true, false]
            return values.includes(decides) ? decides : values.includes(null) ? null : other
        }
        const sum = (count: (part: Tree<F>) => number) => parts.reduce((total, part) => total + count(part), 0)
        const tree: Tree<F> = {
            where,
            raw: tail.length === 0 ? head.raw : ({ [kind]: parts.map((part) => part.raw) } as Expr),
            text: `${kind}(${parts.map((part) => part.text).join(', ')})`,
            leaves: parts.flatMap((part) => part.leaves),
            truth,
            conjuncts: [],
            nullEven: sum((part) => part.nullEven),
            nullOdd: sum((part) => part.nullOdd),
            undefinedEven: sum((part) => part.undefinedEven),
            undefinedOdd: sum((part) => part.undefinedOdd),
            notDepth: Math.max(0, ...parts.map((part) => part.notDepth)),
        }
        tree.conjuncts = kind === 'and' ? parts.flatMap((part) => part.conjuncts) : tail.length === 0 ? head.conjuncts : [tree]
        return tree
    }
    if (kind === 'not') {
        const inner = build(pick, depth - 1, options, !negated)
        const tree: Tree<F> = {
            ...inner,
            where: (row) => not(inner.where(row)),
            raw: { not: inner.raw },
            text: `not(${inner.text})`,
            truth: (of) => {
                const value = inner.truth(of)
                return value === null ? null : !value
            },
            conjuncts: [],
            notDepth: inner.notDepth + 1,
        }
        tree.conjuncts = [tree]
        return tree
    }
    const { nulls, undefineds, ...leaf } = buildLeaf(pick, kind, options)
    const tree: Tree<F> = {
        where: leaf.where,
        raw: leaf.raw,
        text: leaf.text,
        leaves: [leaf],
        truth: (of) => of(leaf),
        conjuncts: [],
        nullEven: negated ? 0 : nulls,
        nullOdd: negated ? nulls : 0,
        undefinedEven: negated ? 0 : undefineds,
        undefinedOdd: negated ? undefineds : 0,
        notDepth: 0,
    }
    tree.conjuncts = [tree]
    return tree
}

function buildLeaf<F extends string>(pick: () => number, kind: 'compare' | 'in' | 'isNull', options: TreeOptions<F>): Leaf<F> & { nulls: number; undefineds: number } {
    const choose = <T>(items: readonly T[]): T => items[Math.floor(pick() * items.length)] as T
    const field = choose(options.fields)
    const name = field.name
    const ref: Expr = { field: name }
    const otherKinds = options.fields.filter((other) => other.kind !== field.kind)
    // A literal of the field's kind, of another kind with the chance `twoKinds`, null, or `undefined`.
    const literalFor = (spec: FieldSpec<F>): Literal => {
        const draw = pick()
        if (draw < 0.15) {
            return null
        }
        if (draw < 0.25) {
            return undefined
        }
        const others = options.fields.filter((other) => other.kind !== spec.kind)
        if (others.length > 0 && pick() < options.twoKinds) {
            return choose(choose(others).literals)
        }
        return choose(spec.literals)
    }
    // The kinds of the values that a leaf compares; null for one kind. A null or `undefined` literal has no kind.
    const kindsOf = (values: readonly (Literal | FieldSpec<F>)[]): string | null => {
        const kinds = new Set<string>()
        for (const value of values) {
            if (!isUnknownLiteral(value as Literal)) {
                kinds.add(typeof value === 'object' && value !== null ? (value.kind === 'text' ? 'string' : value.kind) : typeof value)
            }
        }
        return kinds.size > 1 ? [...kinds].sort().join(' and ') : null
    }
    const literalNode = (value: Literal): Expr => ({ value: value ?? null })
    const count = (values: readonly Literal[]) => ({
        nulls: values.filter(isUnknownLiteral).length,
        undefineds: values.filter((value) => value === undefined).length,
    })
    if (kind === 'isNull') {
        return { where: (row) => isNull(row[name]), raw: { isNull: ref }, text: `isNull(${name})`, twoKinds: null, shape: 'isNull', nulls: 0, undefineds: 0 }
    }
    if (kind === 'in') {
        // The whole list is `undefined` with a chance of one in ten: TanStack DB reads a list that is not an array as the
        // empty list (false on a value, unknown on a null field).
        if (pick() < 0.1) {
            return {
                where: (row) => inArray(row[name], undefined as never),
                raw: { in: [ref, []] },
                text: `inArray(${name}, undefined)`,
                twoKinds: null,
                shape: 'undefined list',
                nulls: 0,
                undefineds: 1,
            }
        }
        const list = Array.from({ length: Math.floor(pick() * 4) }, () => literalFor(field))
        // TanStack DB drops each null and `undefined` of a constant list before it evaluates (D1): the tree before the fold
        // does the same.
        const raw: Expr = { in: [ref, list.filter((value) => !isUnknownLiteral(value)).map(literalNode)] }
        return {
            where: (row) => inArray(row[name], list as never),
            raw,
            text: `inArray(${name}, ${showList(list)})`,
            twoKinds: kindsOf([field, ...list]),
            shape: list.length === 0 ? 'empty in' : list.some(isUnknownLiteral) ? 'in with null' : 'in',
            ...count(list),
        }
    }
    const [operator, operatorName] = choose(OPERATORS)
    const shape = pick()
    const sameKind = options.fields.filter((other) => other.kind === field.kind && other.name !== name)
    // A field of another kind with the chance `twoKinds`, else a field of the same kind if there is one.
    const twoFieldKinds = shape < 0.2 && otherKinds.length > 0 && pick() < options.twoKinds
    const fieldPool = twoFieldKinds ? otherKinds : sameKind
    if (shape < 0.2 && fieldPool.length > 0) {
        const twoKinds = twoFieldKinds
        const other = choose(fieldPool)
        return {
            where: (row) => operator(row[name], row[other.name]),
            raw: { [operatorName]: [ref, { field: other.name }] } as Expr,
            text: `${operatorName}(${name}, ${other.name})`,
            twoKinds: twoKinds ? kindsOf([field, other]) : null,
            shape: 'two fields',
            nulls: 0,
            undefineds: 0,
        }
    }
    if (shape < 0.3) {
        const first = literalFor(field)
        const second = literalFor(field)
        return {
            where: () => operator(first as never, second as never),
            raw: { [operatorName]: [literalNode(first), literalNode(second)] } as Expr,
            text: `${operatorName}(${show(first)}, ${show(second)})`,
            twoKinds: kindsOf([first, second]),
            shape: 'two literals',
            ...count([first, second]),
        }
    }
    const literal = literalFor(field)
    const left = shape < 0.45
    return {
        where: (row) => (left ? operator(literal as never, row[name]) : operator(row[name], literal as never)),
        raw: { [operatorName]: left ? [literalNode(literal), ref] : [ref, literalNode(literal)] } as Expr,
        text: left ? `${operatorName}(${show(literal)}, ${name})` : `${operatorName}(${name}, ${show(literal)})`,
        twoKinds: isUnknownLiteral(literal) ? null : kindsOf([field, literal]),
        shape: 'field and literal',
        ...count([literal]),
    }
}

/** The fields `user` and `value` of `kinds/words` (`collection.test.ts`): two text fields, no number field. */
const WORD_TEXTS: readonly Scalar[] = ['x', 'y', '', 'ann', 'bea']
const WORD_OPTIONS: TreeOptions<'user' | 'value'> = {
    fields: [
        { name: 'user', kind: 'text', literals: WORD_TEXTS },
        { name: 'value', kind: 'text', literals: WORD_TEXTS },
    ],
    twoKinds: 0,
}

/** A random tree over the fields of `kinds/words`. */
export function buildWordWhere(pick: () => number, depth: number): Tree<'user' | 'value'> {
    return build(pick, depth, WORD_OPTIONS)
}
