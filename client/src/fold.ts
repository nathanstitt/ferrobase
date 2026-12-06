// The order and the equality of two values, by the rules of the server's `eval`
// (crates/ferrobase-data/src/expr.rs: `kind`, `compare`, `equal`). This is the one place in the client that
// orders as the server does. A filter folds a comparison of two literals, and a comparison with a null literal, with
// it before it is sent, because the JSON form of a filter has neither (spec section 6 of the sync spec, and section
// 7.1 of the null spec). `holds` evaluates the adapter's window ranges with it. A comparison with null is unknown
// (`null`): the logic has three values.
//
// The schema is compiled in QuickJS, so this module is pure ES2023, with only type imports.

import type { Expr, Scalar } from './protocol.ts'

export type ComparisonOperator = 'eq' | 'ne' | 'lt' | 'lte' | 'gt' | 'gte'

/** A literal as the server sees its kind: a boolean is the number 0 or 1, like an integer and a real. */
function kindOf(value: Scalar): { kind: 'null' } | { kind: 'number'; value: number } | { kind: 'text'; value: string } {
    if (value === null) {
        return { kind: 'null' }
    }
    if (typeof value === 'boolean') {
        return { kind: 'number', value: value ? 1 : 0 }
    }
    if (typeof value === 'number') {
        return { kind: 'number', value }
    }
    return { kind: 'text', value }
}

/** The order of two texts by the bytes of their UTF-8 form, which is the order of their code points. */
function compareText(a: string, b: string): number {
    const left = Array.from(a, (character) => character.codePointAt(0) ?? 0)
    const right = Array.from(b, (character) => character.codePointAt(0) ?? 0)
    const length = Math.min(left.length, right.length)
    for (let index = 0; index < length; index++) {
        const difference = (left[index] ?? 0) - (right[index] ?? 0)
        if (difference !== 0) {
            return difference < 0 ? -1 : 1
        }
    }
    return left.length === right.length ? 0 : left.length < right.length ? -1 : 1
}

/** The order of two values of one kind; null when either is null or the kinds differ (the server's `compare`). */
export function compareAsServer(a: Scalar, b: Scalar): number | null {
    const x = kindOf(a)
    const y = kindOf(b)
    if (x.kind === 'number' && y.kind === 'number') {
        return x.value === y.value ? 0 : x.value < y.value ? -1 : 1
    }
    if (x.kind === 'text' && y.kind === 'text') {
        return compareText(x.value, y.value)
    }
    return null
}

/** The server's `_eq` for two values that are not null: of one kind, and equal. */
export function equalAsServer(a: Scalar, b: Scalar): boolean {
    return compareAsServer(a, b) === 0
}

/** The value of `operator(a, b)` for two literals, by the server's rules: null (unknown) when one is null. */
export function foldComparison(operator: ComparisonOperator, a: Scalar, b: Scalar): boolean | null {
    if (a === null || b === null) {
        return null
    }
    const order = compareAsServer(a, b)
    switch (operator) {
        case 'eq':
            return order === 0
        case 'ne':
            return order !== 0
        case 'lt':
            return order !== null && order < 0
        case 'lte':
            return order !== null && order <= 0
        case 'gt':
            return order !== null && order > 0
        case 'gte':
            return order !== null && order >= 0
    }
}

/**
 * The constant that stands for a part with no row in it (spec section 7.1). The wire has no constant for unknown.
 * A filter is used only as "true or not true": under an even number of `not`, unknown and false both give
 * "not true"; under an odd number, unknown and true both do.
 */
export function constantOf(value: boolean | null, negated: boolean): Expr {
    return (value ?? negated) ? { and: [] } : { or: [] }
}

/** The literals of an `in` list without the nulls: TanStack DB removes them, and a null can never equal a value. */
export function foldList(literals: readonly Scalar[]): Scalar[] {
    return literals.filter((literal) => literal !== null)
}
