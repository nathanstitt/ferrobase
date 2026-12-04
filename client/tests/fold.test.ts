// The fold of a comparison of two literals in a filter. It must give what the server's `eval` gives
// (crates/ferrobase-data/src/expr.rs: `kind`, `compare`, `equal`).
import { describe, expect, it } from 'vitest'
import { foldComparison } from '../src/fold.ts'
import type { Scalar } from '../src/protocol.ts'

type Operator = Parameters<typeof foldComparison>[0]

// U+1F600 is above U+FFFF; U+FFFD is in U+E000..U+FFFF. UTF-16 puts U+1F600 first (its first unit is 0xD83D); UTF-8 bytes put it last.
const ABOVE = '\u{1F600}'
const PRIVATE = '�'

const TABLE: [Operator, Scalar, Scalar, boolean][] = [
    // numbers, an integer against a real
    ['eq', 1, 1, true],
    ['eq', 2, 2.5, false],
    ['ne', 2, 2.5, true],
    ['lt', 2, 2.5, true],
    ['lte', 2.5, 2.5, true],
    ['gt', 3, 2.5, true],
    ['gte', 2, 2.5, false],
    // text, by the bytes of UTF-8
    ['eq', 'a', 'a', true],
    ['lt', 'a', 'b', true],
    ['gt', ABOVE, PRIVATE, true],
    ['lt', ABOVE, PRIVATE, false],
    ['gte', PRIVATE, ABOVE, false],
    // booleans are numbers: false is 0, true is 1
    ['gt', true, false, true],
    ['lt', false, true, true],
    ['eq', true, 1, true],
    ['eq', false, 0, true],
    ['lte', true, 0.5, false],
    ['eq', true, true, true],
    ['eq', true, false, false],
    // null
    ['eq', null, null, true],
    ['ne', null, null, false],
    ['eq', null, 1, false],
    ['ne', 'a', null, true],
    ['lt', null, 1, false],
    ['gte', null, null, false],
    ['gt', 'a', null, false],
    // values of different kinds
    ['eq', 'a', 1, false],
    ['ne', 'a', 1, true],
    ['eq', true, 'true', false],
    ['lt', 'a', 1, false],
    ['gt', 1, 'a', false],
    ['gte', '1', 1, false],
]

describe('foldComparison', () => {
    it.each(TABLE)('%s(%j, %j) is %s', (operator, a, b, expected) => {
        expect(foldComparison(operator, a, b)).toBe(expected)
    })

    it('orders text by UTF-8 bytes, where UTF-16 order differs', () => {
        expect(ABOVE < PRIVATE).toBe(true)
        expect(foldComparison('lt', ABOVE, PRIVATE)).toBe(false)
        expect(foldComparison('gt', ABOVE, PRIVATE)).toBe(true)
    })
})
