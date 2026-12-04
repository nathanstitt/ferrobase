// The value of a comparison of two literals, by the rules of the server's `eval`
// (crates/ferrobase-data/src/expr.rs: `kind`, `compare`, `equal`). A filter folds such a comparison before it is
// sent, because the JSON form of a filter has none (spec section 6).
//
// The schema is compiled in QuickJS, so this module is pure ES2023, with only type imports.

import type { Scalar } from './protocol.ts'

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
function compare(a: Scalar, b: Scalar): number | null {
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

/** The server's `equal`: null equals null; else the two values are of one kind and compare equal. */
function equal(a: Scalar, b: Scalar): boolean {
    return (a === null && b === null) || compare(a, b) === 0
}

/** The value of `operator(a, b)` for two literals: `ne` is not `eq`; an ordering is false with null or with two kinds. */
export function foldComparison(operator: ComparisonOperator, a: Scalar, b: Scalar): boolean {
    switch (operator) {
        case 'eq':
            return equal(a, b)
        case 'ne':
            return !equal(a, b)
    }
    const order = compare(a, b)
    if (order === null) {
        return false
    }
    switch (operator) {
        case 'lt':
            return order < 0
        case 'lte':
            return order <= 0
        case 'gt':
            return order > 0
        case 'gte':
            return order >= 0
    }
}
