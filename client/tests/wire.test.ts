import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import type { Expr, Scalar } from '../src/protocol.ts'
import type { RuleExpr } from '../src/schema.ts'
import { ruleToWire, toWire } from '../src/wire.ts'

interface Vector {
    name: string
    tree: Expr
    wire: Record<string, unknown>
}

// The vectors that the Rust writer also reads (`crates/ferrobase-data/tests/wire.rs`).
const vectors: Vector[] = JSON.parse(readFileSync(join(import.meta.dirname, '../../crates/ferrobase-data/tests/fixtures/wire_vectors.json'), 'utf8'))

const NOT_VALID = 'the tree is not valid'
const TWO_LITERALS = 'a comparison of two literals has no JSON form'
const NULL_ORDERING = 'an ordering with null has no JSON form'

const field = (name: string): Expr => ({ field: name })
const user = (key: string): Expr => ({ user: key })
const value = (literal: Scalar): Expr => ({ value: literal })

/** Asserts the result as a value and as text, so that the order of the keys is fixed too. */
function expectWire(actual: unknown, expected: unknown): void {
    expect(actual).toEqual(expected)
    expect(JSON.stringify(actual)).toBe(JSON.stringify(expected))
}

describe('toWire', () => {
    it('every vector', () => {
        expect(vectors.length).toBeGreaterThan(20)
        for (const vector of vectors) {
            const actual = toWire(vector.tree)
            expect(actual, vector.name).toEqual(vector.wire)
            expect(JSON.stringify(actual), vector.name).toBe(JSON.stringify(vector.wire))
        }
    })

    it('writes the keys of an _and in the order of its parts', () => {
        const tree: Expr = { and: [{ eq: [field('b'), value(2)] }, { eq: [field('a'), value(1)] }] }
        expect(JSON.stringify(toWire(tree))).toBe('{"_and":[{"b":{"_eq":2}},{"a":{"_eq":1}}]}')
    })

    it('turns each ordering when the field is on the right', () => {
        const turned: [string, string][] = [
            ['lt', '_gt'],
            ['lte', '_gte'],
            ['gt', '_lt'],
            ['gte', '_lte'],
            ['eq', '_eq'],
            ['ne', '_neq'],
        ]
        for (const [operator, written] of turned) {
            const tree = { [operator]: [value(3), field('a')] } as Expr
            expectWire(toWire(tree), { a: { [written]: 3 } })
            const userTree = { [operator]: [value(3), user('role')] } as Expr
            expectWire(toWire(userTree), { _user: { role: { [written]: 3 } } })
        }
    })

    it('puts the field left of a user value on either side', () => {
        expectWire(toWire({ lt: [user('id'), field('owner')] }), { owner: { _gt: { _user: 'id' } } })
        expectWire(toWire({ lt: [field('owner'), user('id')] }), { owner: { _lt: { _user: 'id' } } })
    })

    it('keeps the left of two fields and of two user values', () => {
        expectWire(toWire({ gt: [field('b'), field('a')] }), { b: { _gt: { _field: 'a' } } })
        expectWire(toWire({ lte: [user('id'), user('role')] }), { _user: { id: { _lte: { _user: 'role' } } } })
    })

    it('writes null on either side as _is_null', () => {
        expectWire(toWire({ ne: [value(null), field('a')] }), { a: { _is_null: false } })
        expectWire(toWire({ ne: [value(null), user('role')] }), { _user: { role: { _is_null: false } } })
    })

    it('writes not(in) as _nin and not(not(in)) as _not of _nin', () => {
        const inside: Expr = { in: [field('s'), [value('a')]] }
        expectWire(toWire({ not: inside }), { s: { _nin: ['a'] } })
        expectWire(toWire({ not: { not: inside } }), { _not: { s: { _nin: ['a'] } } })
        expectWire(toWire({ not: { in: [field('s'), []] } }), { s: { _nin: [] } })
    })

    it('writes the empty and, the and of one, the or of none and the or of one', () => {
        expectWire(toWire({ and: [] }), {})
        expectWire(toWire({ and: [{ eq: [field('a'), value(1)] }] }), { _and: [{ a: { _eq: 1 } }] })
        expectWire(toWire({ or: [] }), { _or: [] })
        expectWire(toWire({ or: [{ eq: [field('a'), value(1)] }] }), { _or: [{ a: { _eq: 1 } }] })
        expectWire(toWire({ not: { and: [] } }), { _not: {} })
    })

    it('a large integer', () => {
        // `Scalar` holds a `number`, never a `bigint`: an integer above 2^53 is already the nearest double when
        // the tree holds it, and is written as that double. JSON.parse of the vector loses 9007199254740993 too.
        const vector = vectors.find((each) => each.name === 'a large integer')
        expect(vector?.tree).toEqual({ eq: [field('n'), value(9007199254740992)] })
        expect(JSON.stringify(toWire({ eq: [field('n'), value(2 ** 53 + 2)] }))).toBe('{"n":{"_eq":9007199254740994}}')
    })

    it('no JSON form', () => {
        const cases: [Expr, string][] = [
            [{ eq: [value(1), value(2)] }, TWO_LITERALS],
            [{ lt: [value(null), value(1)] }, TWO_LITERALS],
            [{ lt: [field('a'), value(null)] }, NULL_ORDERING],
            [{ gte: [value(null), field('a')] }, NULL_ORDERING],
            [{ gt: [user('role'), value(null)] }, NULL_ORDERING],
            [{ in: [value(1), [value(1)]] }, NOT_VALID],
            [{ in: [user('id'), [value('x')]] }, NOT_VALID],
            [{ not: { in: [user('id'), [value('x')]] } }, NOT_VALID],
            [{ in: [field('a'), [field('b')]] }, NOT_VALID],
            [{ eq: [field('a'), { eq: [field('b'), value(1)] }] }, NOT_VALID],
            [{ and: [field('a')] }, NOT_VALID],
            [field('a'), NOT_VALID],
            [value(true), NOT_VALID],
            [{ not: user('id') }, NOT_VALID],
        ]
        for (const [tree, message] of cases) {
            expect(() => toWire(tree), JSON.stringify(tree)).toThrow(new Error(message))
        }
    })

    it('refuses a field name that does not match ^[a-z][a-z0-9_]*$ and a user value other than id or role', () => {
        for (const name of ['A', 'a-b', '', '1a', '_a', '__proto__', 'aé']) {
            expect(() => toWire({ eq: [field(name), value(1)] }), name).toThrow(new Error(NOT_VALID))
            expect(() => toWire({ eq: [field('a'), field(name)] }), name).toThrow(new Error(NOT_VALID))
            expect(() => toWire({ in: [field(name), [value(1)]] }), name).toThrow(new Error(NOT_VALID))
        }
        for (const key of ['name', 'ID', '']) {
            expect(() => toWire({ eq: [user(key), field('owner')] }), key).toThrow(new Error(NOT_VALID))
            expect(() => toWire({ eq: [field('owner'), user(key)] }), key).toThrow(new Error(NOT_VALID))
        }
        // The shape is checked before the two literals, as in the Rust writer.
        expect(() => toWire({ eq: [user('name'), value(1)] })).toThrow(new Error(NOT_VALID))
    })

    it('refuses a node that is not one of the tree, and a literal that JSON cannot carry', () => {
        const bad: unknown[] = [
            null,
            [],
            'a',
            {},
            { field: 'a', value: 1 },
            { other: 'a' },
            { exists: { collection: 'members', where: [] } },
            { eq: [field('a')] },
            { and: {} },
            { in: [field('a'), value(1)] },
            { eq: [field('a'), value(Number.NaN)] },
            { eq: [field('a'), value(Number.POSITIVE_INFINITY)] },
            { eq: [field('a'), { value: { x: 1 } }] },
            { in: [field('a'), [{ value: [1] }]] },
        ]
        for (const tree of bad) {
            expect(() => toWire(tree as Expr), JSON.stringify(tree)).toThrow(new Error(NOT_VALID))
        }
    })

    it('never puts a literal in the text of an error', () => {
        const secret = 'secret-literal-text'
        for (const tree of [
            { eq: [value(secret), value(secret)] },
            { lt: [value(null), value(secret)] },
            { eq: [{ field: secret }, value(secret)] },
            { in: [value(secret), [value(secret)]] },
        ] as Expr[]) {
            expect(() => toWire(tree)).toThrow()
            try {
                toWire(tree)
            } catch (error) {
                expect((error as Error).message).not.toContain(secret)
            }
        }
    })

    it('does not change the tree', () => {
        const tree: Expr = { and: [{ lt: [value(3), field('a')] }, { not: { in: [field('s'), [value(null)]] } }] }
        const copy = JSON.parse(JSON.stringify(tree))
        toWire(tree)
        expect(tree).toEqual(copy)
    })
})

describe('ruleToWire', () => {
    const members = (where: [RuleExpr, RuleExpr][]): RuleExpr => ({ exists: { collection: 'members', where } })

    it('writes the filter nodes as toWire does', () => {
        for (const vector of vectors) {
            expectWire(ruleToWire(vector.tree), vector.wire)
        }
    })

    it('exists', () => {
        const rule = members([
            [{ other: 'project' }, { field: 'project' }],
            [{ other: 'user' }, { user: 'id' }],
        ])
        expectWire(ruleToWire(rule), { _exists: { _collection: 'members', _on: { project: { _field: 'project' }, user: { _user: 'id' } } } })
    })

    it('keeps the order of the pairs in _on', () => {
        const rule = members([
            [{ other: 'user' }, { user: 'id' }],
            [{ other: 'project' }, { field: 'project' }],
        ])
        expect(JSON.stringify(ruleToWire(rule))).toBe('{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"},"project":{"_field":"project"}}}}')
    })

    it('writes a literal of a pair, null included', () => {
        const rule = members([
            [{ other: 'kind' }, { value: null }],
            [{ other: 'rank' }, { value: 2 }],
            [{ other: 'role' }, { user: 'role' }],
        ])
        expectWire(ruleToWire(rule), { _exists: { _collection: 'members', _on: { kind: null, rank: 2, role: { _user: 'role' } } } })
    })

    it('writes the or of a condition and an exists', () => {
        const rule: RuleExpr = {
            or: [{ eq: [{ field: 'owner' }, { user: 'id' }] }, members([[{ other: 'user' }, { user: 'id' }]])],
        }
        expectWire(ruleToWire(rule), {
            _or: [{ owner: { _eq: { _user: 'id' } } }, { _exists: { _collection: 'members', _on: { user: { _user: 'id' } } } }],
        })
    })

    it('writes an exists under not and and', () => {
        const exists = members([[{ other: 'user' }, { user: 'id' }]])
        expectWire(ruleToWire({ not: { and: [exists] } }), { _not: { _and: [{ _exists: { _collection: 'members', _on: { user: { _user: 'id' } } } }] } })
    })

    it('refuses the same other field twice', () => {
        const rule = members([
            [{ other: 'user' }, { user: 'id' }],
            [{ other: 'user' }, { value: 'x' }],
        ])
        expect(() => ruleToWire(rule)).toThrow(new Error('an exists names the field "user" of the other collection twice'))
    })

    it('refuses { other } anywhere but the first part of a pair', () => {
        const bad: RuleExpr[] = [
            { other: 'a' },
            { eq: [{ other: 'a' }, { value: 1 }] },
            { eq: [{ field: 'a' }, { other: 'b' }] },
            { in: [{ other: 'a' }, [{ value: 1 }]] },
            members([[{ field: 'a' }, { other: 'b' }]]),
            members([[{ other: 'a' }, { other: 'b' }]]),
            members([[{ user: 'id' }, { field: 'a' }]]),
        ]
        for (const rule of bad) {
            expect(() => ruleToWire(rule), JSON.stringify(rule)).toThrow(new Error(NOT_VALID))
        }
    })

    it('refuses a pair whose parts are not valid', () => {
        const bad: RuleExpr[] = [
            members([[{ other: 'A' }, { field: 'a' }]]),
            members([[{ other: 'a' }, { field: 'B' }]]),
            members([[{ other: 'a' }, { user: 'name' }]]),
            members([[{ other: 'a' }, { eq: [{ field: 'a' }, { value: 1 }] }]]),
            members([[{ other: 'a' }, { value: Number.NaN }]]),
            { exists: { collection: 1, where: [] } } as unknown as RuleExpr,
            { exists: { collection: 'members', where: {} } } as unknown as RuleExpr,
            { exists: { collection: 'members', where: [[{ other: 'a' }]] } } as unknown as RuleExpr,
        ]
        for (const rule of bad) {
            expect(() => ruleToWire(rule), JSON.stringify(rule)).toThrow(new Error(NOT_VALID))
        }
    })

    it('toWire refuses an exists', () => {
        expect(() => toWire(members([[{ other: 'a' }, { value: 1 }]]) as Expr)).toThrow(new Error(NOT_VALID))
    })
})
