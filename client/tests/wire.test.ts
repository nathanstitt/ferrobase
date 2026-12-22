import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import type { ClientMessage, Expr, Scalar } from '../src/protocol.ts'
import type { RuleExpr } from '../src/schema.ts'
import { type Condition, ruleToWire, toWire } from '../src/wire.ts'

interface Vector {
    name: string
    tree: Expr
    wire: Record<string, unknown>
}

// The vectors that the Rust writer also reads (`crates/ferrobase-data/tests/wire.rs`).
const vectors: Vector[] = JSON.parse(readFileSync(join(import.meta.dirname, '../../crates/ferrobase-data/tests/fixtures/wire_vectors.json'), 'utf8'))

const NOT_VALID = 'the tree is not valid'
const TWO_LITERALS = 'a comparison of two literals has no JSON form'
const NULL_COMPARISON = 'a comparison with null has no JSON form'
const NULL_LIST = 'a list with null has no JSON form'
const NULL_PAIR = 'a pair of exists with null has no JSON form'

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

    it('writes isNull as _is_null true and not of isNull as _is_null false', () => {
        expectWire(toWire({ isNull: field('a') }), { a: { _is_null: true } })
        expectWire(toWire({ not: { isNull: field('a') } }), { a: { _is_null: false } })
        expectWire(toWire({ not: { not: { isNull: field('a') } } }), { _not: { a: { _is_null: false } } })
        expectWire(toWire({ isNull: user('role') }), { _user: { role: { _is_null: true } } })
        expectWire(ruleToWire({ isNull: { user: 'id' } }), { _user: { id: { _is_null: true } } })
        for (const tree of [{ isNull: value(null) }, { isNull: value('a') }, { not: { isNull: value(1) } }, { isNull: { eq: [field('a'), value(1)] } }] as Expr[]) {
            expect(() => toWire(tree), JSON.stringify(tree)).toThrow(new Error(NOT_VALID))
        }
    })

    it('refuses a comparison with a null literal and a list with null: the client folds both before it writes', () => {
        for (const operator of ['eq', 'ne', 'lt']) {
            const tree = { [operator]: [field('a'), value(null)] } as Expr
            expect(() => toWire(tree), operator).toThrow(new Error(NULL_COMPARISON))
            const turned = { [operator]: [value(null), user('role')] } as Expr
            expect(() => toWire(turned), operator).toThrow(new Error(NULL_COMPARISON))
        }
        expect(() => toWire({ in: [field('a'), [value(null)]] })).toThrow(new Error(NULL_LIST))
        expect(() => toWire({ not: { in: [field('a'), [value('x'), value(null)]] } })).toThrow(new Error(NULL_LIST))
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
            [{ lt: [field('a'), value(null)] }, NULL_COMPARISON],
            [{ gte: [value(null), field('a')] }, NULL_COMPARISON],
            [{ gt: [user('role'), value(null)] }, NULL_COMPARISON],
            [{ in: [value(1), [value(1)]] }, NOT_VALID],
            [{ in: [user('name'), [value('x')]] }, NOT_VALID],
            [{ not: { in: [user('name'), [value('x')]] } }, NOT_VALID],
            [{ in: [user('role'), [value(null)]] }, NULL_LIST],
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
        const tree: Expr = { and: [{ lt: [value(3), field('a')] }, { not: { in: [field('s'), [value('x')]] } }, { isNull: field('b') }] }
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

    it('writes a literal of a pair', () => {
        const rule = members([
            [{ other: 'kind' }, { value: 'a' }],
            [{ other: 'rank' }, { value: 2 }],
            [{ other: 'role' }, { user: 'role' }],
        ])
        expectWire(ruleToWire(rule), { _exists: { _collection: 'members', _on: { kind: 'a', rank: 2, role: { _user: 'role' } } } })
    })

    // The server refuses a null literal in a pair of `_on` (null spec, section 3.4); the writer refuses it as it refuses
    // null in an `_in` list.
    it('refuses a null literal in a pair', () => {
        const rule = members([
            [{ other: 'rank' }, { value: 2 }],
            [{ other: 'kind' }, { value: null }],
        ])
        expect(() => ruleToWire(rule)).toThrow(new Error(NULL_PAIR))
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

    it('writes a join step as _through, and refuses a step with no field of the other collection', () => {
        const step = (where: [RuleExpr, RuleExpr][]): RuleExpr => ({
            exists: { collection: 'members', where: [[{ other: 'mailbox' }, { field: 'mailbox' }]], through: { collection: 'ferrobase/group_members', where } },
        })
        expectWire(
            ruleToWire(
                step([
                    [{ other: 'group_id' }, { other: 'group_id' }],
                    [{ other: 'user' }, { user: 'id' }],
                ])
            ),
            {
                _exists: {
                    _collection: 'members',
                    _on: { mailbox: { _field: 'mailbox' } },
                    _through: { _collection: 'ferrobase/group_members', _on: { group_id: { _other: 'group_id' }, user: { _user: 'id' } } },
                },
            }
        )
        expect(() => ruleToWire(step([[{ other: 'user' }, { user: 'id' }]]))).toThrow(new Error('a join step of an exists needs a pair with a field of the other collection'))
        expect(() => ruleToWire(step([]))).toThrow(new Error('a join step of an exists takes 1 to 8 pairs'))
        const twice = step([
            [{ other: 'group_id' }, { other: 'group_id' }],
            [{ other: 'group_id' }, { value: 'x' }],
        ])
        expect(() => ruleToWire(twice)).toThrow(new Error('a join step of an exists names the field "group_id" of the join collection twice'))
        expect(() => ruleToWire(step([[{ other: 'group_id' }, { value: null }]]))).toThrow(new Error(NULL_PAIR))
        // `{ other }` as the second part is for a pair of a join step only, and a step has no step of its own.
        expect(() => ruleToWire(members([[{ other: 'user' }, { other: 'user' }]]))).toThrow(new Error(NOT_VALID))
        const nested = {
            exists: {
                collection: 'members',
                where: [[{ other: 'a' }, { field: 'a' }]],
                through: { collection: 'groups', where: [[{ other: 'b' }, { other: 'b' }]], through: { collection: 'x', where: [] } },
            },
        } as unknown as RuleExpr
        expect(() => ruleToWire(nested)).toThrow(new Error(NOT_VALID))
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

describe('holes in a list of the tree', () => {
    const done: Expr = { value: 'done' }
    const cond: Expr = { eq: [field('a'), value(1)] }
    // Each list has a hole at the start, in the middle or at the end; `new Array(2)` has only holes.
    const sparse = (items: unknown[], at: number): unknown[] => {
        const list = [...items]
        list.splice(at, 0, 'x')
        delete list[at]
        return list
    }

    it('refuses a hole in an in list', () => {
        for (const list of [sparse([done], 0), sparse([done, done], 1), sparse([done], 1), new Array(2)]) {
            for (const tree of [{ in: [field('state'), list] }, { not: { in: [field('state'), list] } }]) {
                expect(() => toWire(tree as Expr)).toThrow(new Error(NOT_VALID))
                expect(() => ruleToWire(tree as RuleExpr)).toThrow(new Error(NOT_VALID))
            }
        }
    })

    it('refuses a hole in an and or an or', () => {
        for (const list of [sparse([cond], 0), sparse([cond, cond], 1), sparse([cond], 1), new Array(1), new Array(2)]) {
            for (const tree of [{ and: list }, { or: list }]) {
                expect(() => toWire(tree as Expr)).toThrow(new Error(NOT_VALID))
                expect(() => ruleToWire(tree as RuleExpr)).toThrow(new Error(NOT_VALID))
            }
        }
    })

    it('refuses a hole in a comparison, in the pairs of an exists and in a pair', () => {
        expect(() => toWire({ eq: sparse([field('a')], 1) } as Expr)).toThrow(new Error(NOT_VALID))
        expect(() => toWire({ eq: new Array(2) } as Expr)).toThrow(new Error(NOT_VALID))
        expect(() => toWire({ in: sparse([[done]], 0) } as Expr)).toThrow(new Error(NOT_VALID))
        const pair = [{ other: 'user' }, { user: 'id' }]
        for (const where of [sparse([pair], 0), sparse([pair, [{ other: 'a' }, { value: 1 }]], 1), sparse([pair], 1)]) {
            expect(() => ruleToWire({ exists: { collection: 'members', where } } as RuleExpr)).toThrow(new Error(NOT_VALID))
        }
        for (const bad of [sparse([{ user: 'id' }], 0), sparse([{ other: 'user' }], 1), new Array(2)]) {
            expect(() => ruleToWire({ exists: { collection: 'members', where: [bad] } } as RuleExpr)).toThrow(new Error(NOT_VALID))
        }
    })
})

describe('the limits of exists', () => {
    const pairs = (count: number): [RuleExpr, RuleExpr][] => Array.from({ length: count }, (_, i) => [{ other: `f${i}` }, { value: i }])

    it('takes 1 to 8 pairs', () => {
        expect(() => ruleToWire({ exists: { collection: 'members', where: pairs(0) } })).toThrow(new Error('an exists takes 1 to 8 pairs'))
        expect(() => ruleToWire({ exists: { collection: 'members', where: pairs(9) } })).toThrow(new Error('an exists takes 1 to 8 pairs'))
        expect(Object.keys((ruleToWire({ exists: { collection: 'members', where: pairs(8) } }) as unknown as { _exists: { _on: object } })._exists._on)).toHaveLength(8)
        expect(ruleToWire({ exists: { collection: 'members', where: pairs(1) } })).toEqual({ _exists: { _collection: 'members', _on: { f0: 0 } } })
    })

    it('refuses an empty collection name', () => {
        expect(() => ruleToWire({ exists: { collection: '', where: pairs(1) } })).toThrow(new Error(NOT_VALID))
    })
})

describe('the length of a list', () => {
    // A list that says it is huge, and fails when more than a few of its items are read: a copy before the length check fails.
    const huge = (length: number): unknown[] => {
        let reads = 0
        return new Proxy([], {
            get(target, key) {
                if (key === 'length') return length
                if (typeof key === 'string' && /^[0-9]+$/.test(key)) {
                    reads += 1
                    if (reads > 300) throw new Error('the list was copied')
                }
                return Reflect.get(target, key)
            },
        })
    }
    const cond: Expr = { eq: [field('a'), value(1)] }

    it('is checked before the list is copied', () => {
        expect(() => toWire({ in: [field('a'), huge(1e9)] } as Expr)).toThrow(new Error('an _in list takes at most 100 literals'))
        expect(() => toWire({ not: { in: [field('a'), huge(1e9)] } } as Expr)).toThrow(new Error('an _nin list takes at most 100 literals'))
        expect(() => toWire({ and: huge(1e9) } as Expr)).toThrow(new Error('an _and takes at most 256 parts'))
        expect(() => ruleToWire({ or: huge(1e9) } as RuleExpr)).toThrow(new Error('an _or takes at most 256 parts'))
        expect(() => toWire({ eq: huge(1e9) } as Expr)).toThrow(new Error(NOT_VALID))
        expect(() => toWire({ in: huge(1e9) } as Expr)).toThrow(new Error(NOT_VALID))
        expect(() => ruleToWire({ exists: { collection: 'members', where: huge(1e9) } } as RuleExpr)).toThrow(new Error('an exists takes 1 to 8 pairs'))
        expect(() => ruleToWire({ exists: { collection: 'members', where: [huge(1e9)] } } as RuleExpr)).toThrow(new Error(NOT_VALID))
    })

    it('takes 100 literals in an _in and 256 parts in an _and; one more is refused', () => {
        const literals = (count: number) => Array.from({ length: count }, (_, i) => value(i))
        expect(toWire({ in: [field('a'), literals(100)] })).toEqual({ a: { _in: Array.from({ length: 100 }, (_, i) => i) } })
        expect(() => toWire({ in: [field('a'), literals(101)] })).toThrow(new Error('an _in list takes at most 100 literals'))
        expect((toWire({ and: Array.from({ length: 256 }, () => cond) }) as unknown as { _and: unknown[] })._and).toHaveLength(256)
        expect(() => toWire({ and: Array.from({ length: 257 }, () => cond) })).toThrow(new Error('an _and takes at most 256 parts'))
    })
})

describe('the type Condition', () => {
    it('is made only by toWire and ruleToWire: a tree or a plain object is not one', () => {
        const tree: Expr = { eq: [field('a'), value(1)] }
        // @ts-expect-error a tree is not the JSON form
        const mixed: Condition = tree
        expect(mixed).toBe(tree)
        // @ts-expect-error a hand-written object is not the JSON form either
        const written: Condition = { a: { _eq: 1 } }
        expect(written).toEqual({ a: { _eq: 1 } })
        // @ts-expect-error the where of a sub frame takes only the JSON form
        const wrong: ClientMessage = { t: 'sub', id: 's1', collection: 'demo/notes', where: tree }
        expect(wrong.t).toBe('sub')
        const frame: ClientMessage = { t: 'sub', id: 's1', collection: 'demo/notes', where: toWire(tree) }
        expect(frame).toMatchObject({ where: { a: { _eq: 1 } } })
    })
})

describe('random trees', () => {
    // A seeded generator (mulberry32), so that a failure can be run again.
    function random(seed: number): () => number {
        let state = seed >>> 0
        return () => {
            state = (state + 0x6d2b79f5) >>> 0
            let t = state
            t = Math.imul(t ^ (t >>> 15), t | 1)
            t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
            return ((t ^ (t >>> 14)) >>> 0) / 4294967296
        }
    }

    function tree(next: () => number, depth: number): unknown {
        const pick = <T>(items: readonly T[]): T => items[Math.floor(next() * items.length)] as T
        const chance = (p: number) => next() < p
        const junk = () =>
            pick<unknown>([undefined, Number.NaN, Number.POSITIVE_INFINITY, null, 'a', 1, [], {}, { field: 'a', value: 1 }, { field: 'A' }, { user: 'name' }, () => 1, Symbol('s'), 10n, new Date(0), [[1]], { other: 'a' }])
        const list = (make: () => unknown): unknown[] => {
            const items = Array.from({ length: Math.floor(next() * 4) }, make)
            if (chance(0.05)) {
                delete items[Math.floor(next() * (items.length + 1))]
            }
            if (chance(0.03)) {
                items.length += 1
            }
            return items
        }
        const literal = () => pick<unknown>([null, 'x', '_user', 0, -2, 1.5, 2 ** 53, true, false])
        const side = () => {
            if (chance(0.04)) {
                return junk()
            }
            return pick([() => ({ field: pick(['a', 'owner', 'b_2']) }), () => ({ user: pick(['id', 'role']) }), () => ({ value: literal() })])()
        }
        if (chance(0.04)) {
            return junk()
        }
        const kinds = depth <= 0 ? ['cmp', 'in', 'isNull'] : ['cmp', 'in', 'isNull', 'and', 'or', 'not', 'exists']
        switch (pick(kinds)) {
            case 'isNull':
                return { isNull: side() }
            case 'cmp':
                return { [pick(['eq', 'ne', 'lt', 'lte', 'gt', 'gte'])]: chance(0.03) ? list(side) : [side(), side()] }
            case 'in':
                return { in: [chance(0.9) ? { field: 'state' } : side(), list(() => (chance(0.97) ? { value: literal() } : junk()))] }
            case 'and':
                return { and: list(() => tree(next, depth - 1)) }
            case 'or':
                return { or: list(() => tree(next, depth - 1)) }
            case 'not':
                return { not: tree(next, depth - 1) }
            default:
                return {
                    exists: {
                        collection: chance(0.95) ? 'members' : pick(['', 1]),
                        where: list(() => (chance(0.95) ? [{ other: pick(['user', 'project', 'kind', 'rank']) }, side()] : junk())),
                    },
                }
        }
    }

    /** The one place where a null may stand: a value of `_on`. */
    function check(value: unknown, nullAllowed: boolean): void {
        if (value === null) {
            expect(nullAllowed).toBe(true)
            return
        }
        switch (typeof value) {
            case 'string':
            case 'boolean':
                return
            case 'number':
                expect(Number.isFinite(value)).toBe(true)
                return
            case 'object':
                break
            default:
                throw new Error(`a value of type ${typeof value} in the result`)
        }
        if (Array.isArray(value)) {
            for (let index = 0; index < value.length; index += 1) {
                expect(index in value).toBe(true)
                check(value[index], false)
            }
            return
        }
        expect(Object.getPrototypeOf(value)).toBe(Object.prototype)
        expect(Object.getOwnPropertySymbols(value)).toEqual([])
        for (const [key, item] of Object.entries(value)) {
            if ((key === '_in' || key === '_nin') && Array.isArray(item)) {
                for (const literal of item) {
                    check(literal, false)
                }
            } else if (key === '_on' && typeof item === 'object' && item !== null) {
                for (const operand of Object.values(item)) {
                    check(operand, true)
                }
            } else {
                check(item, false)
            }
        }
    }

    it('either throws or gives JSON with no hole, no undefined and no null outside _on', () => {
        const next = random(20261204)
        let written = 0
        for (let index = 0; index < 500; index += 1) {
            const input = tree(next, 3)
            for (const write of [toWire, ruleToWire] as ((tree: unknown) => Condition)[]) {
                let result: Condition
                try {
                    result = write(input)
                } catch (error) {
                    expect(error).toBeInstanceOf(Error)
                    continue
                }
                written += 1
                expect(JSON.parse(JSON.stringify(result))).toStrictEqual(result)
                check(result, false)
            }
        }
        // The generator must make valid trees too, or the test proves nothing.
        expect(written).toBeGreaterThan(150)
    })
})

// Spec 1c, section 22a: the two spellings of a session value, as the Rust writer gives them
// (`crates/ferrobase-data/tests/wire.rs`, `the_session_values_read_and_write`).
describe('session values', () => {
    const mfa: RuleExpr = { session: 'mfa' }
    const kind: RuleExpr = { session: 'kind' }

    it('writes a session value as the left side and as an operand', () => {
        expectWire(ruleToWire({ eq: [mfa, { value: true }] }), { _session: { mfa: { _eq: true } } })
        expectWire(ruleToWire({ eq: [{ field: 'a' }, kind] }), { a: { _eq: { _session: 'kind' } } })
        expectWire(ruleToWire({ ne: [{ user: 'role' }, kind] }), { _user: { role: { _neq: { _session: 'kind' } } } })
        expectWire(ruleToWire({ in: [kind, [{ value: 'api_token' }, { value: 'impersonation' }]] }), { _session: { kind: { _in: ['api_token', 'impersonation'] } } })
        expectWire(ruleToWire({ not: { isNull: mfa } }), { _session: { mfa: { _is_null: false } } })
    })

    it('puts a field, then a user value, then a session value on the left, and turns a literal', () => {
        expectWire(ruleToWire({ eq: [{ value: true }, mfa] }), { _session: { mfa: { _eq: true } } })
        expectWire(ruleToWire({ lt: [{ value: 'a' }, kind] }), { _session: { kind: { _gt: 'a' } } })
        expectWire(ruleToWire({ eq: [kind, { field: 'a' }] }), { a: { _eq: { _session: 'kind' } } })
        expectWire(ruleToWire({ eq: [kind, { user: 'role' }] }), { _user: { role: { _eq: { _session: 'kind' } } } })
        expectWire(ruleToWire({ eq: [kind, mfa] }), { _session: { kind: { _eq: { _session: 'mfa' } } } })
    })

    it('refuses a session value in a filter, an unknown session value and a session value in a pair of exists', () => {
        expect(() => toWire({ eq: [{ session: 'mfa' }, { value: true }] } as never)).toThrow(new Error(NOT_VALID))
        expect(() => toWire({ eq: [{ field: 'a' }, { session: 'kind' }] } as never)).toThrow(new Error(NOT_VALID))
        expect(() => ruleToWire({ eq: [{ session: 'verified' } as never, { value: true }] })).toThrow(new Error(NOT_VALID))
        const pair: RuleExpr = { exists: { collection: 'members', where: [[{ other: 'kind' }, kind]] } }
        expect(() => ruleToWire(pair)).toThrow(new Error(NOT_VALID))
        // The positive control: the same rule with a user value.
        expectWire(ruleToWire({ exists: { collection: 'members', where: [[{ other: 'kind' }, { user: 'role' }]] } }), {
            _exists: { _collection: 'members', _on: { kind: { _user: 'role' } } },
        })
    })
})
