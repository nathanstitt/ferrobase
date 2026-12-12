// The JSON form of a filter and a rule, in Hasura's spelling: `{"owner": {"_eq": {"_user": "id"}}}`
// (spec section 5). The client keeps its tree (`Expr`, `RuleExpr`) inside and writes this form when it
// sends a filter or compiles a schema. The rules and the error texts are those of the Rust writer
// (`crates/ferrobase-data/src/wire.rs`, `write_condition`): both writers give the same text for a tree.
//
// The schema is compiled in QuickJS, so this module is pure ES2023: no Node API, and only type imports.
// An error message never holds a literal of the tree.
//
// The result is JSON by construction, on every path:
// - Each list of the tree is read through `listOf`, which gives a dense copy: a hole is `undefined`, and
//   `undefined` is not a node or a literal, so it is refused. (`.map` keeps a hole, and JSON.stringify
//   writes a hole as `null`: a hole in an `_in` list would add "or null" to a rule.)
// - Each value put in the result is text checked by `typeof`, a boolean of `_is_null`, a literal that
//   `isLiteral` accepts (text, a boolean, a finite number or null), or a plain object or array that this
//   module builds from those. Keys are operators of this module or names that match FIELD_NAME, so no key
//   is `__proto__`.
// - A null literal is never written. The node `isNull` is `_is_null: true`, and `not` of it `_is_null: false`. A null
//   beside a comparison operator, in an `_in` list or in a pair of `_on` has no JSON form, and the server refuses each
//   (null spec, section 3.4). A filter folds a null before it is written (section 7.1); `defineSchema` refuses a null in
//   a rule (section 7.2).

import type { Expr, Scalar } from './protocol.ts'
import type { RuleExpr } from './schema.ts'

declare const conditionBrand: unique symbol

/**
 * A condition in its JSON form (spec section 5). The brand is a type only (no property at run time): only `toWire` and
 * `ruleToWire` make a `Condition`, so a tree (`Expr`) or a hand-written object cannot be sent as one by mistake.
 */
export type Condition = Json & { readonly [conditionBrand]: true }

/** A condition of the JSON form while this module builds it, before the brand. */
type Json = { readonly [key: string]: unknown }

const NOT_VALID = 'the tree is not valid'
const TWO_LITERALS = 'a comparison of two literals has no JSON form'
const NULL_COMPARISON = 'a comparison with null has no JSON form'
const NULL_LIST = 'a list with null has no JSON form'
const NULL_PAIR = 'a pair of exists with null has no JSON form'

const FIELD_NAME = /^[a-z][a-z0-9_]*$/
const USER_KEYS: readonly string[] = ['id', 'role']
const SESSION_KEYS: readonly string[] = ['mfa', 'kind']

/** For each comparison: its operator, and the operator when the two sides change places. */
const COMPARISONS: Readonly<Record<string, readonly [string, string]>> = {
    eq: ['_eq', '_eq'],
    ne: ['_neq', '_neq'],
    lt: ['_lt', '_gt'],
    lte: ['_lte', '_gte'],
    gt: ['_gt', '_lt'],
    gte: ['_gte', '_lte'],
}

/** An operand of a comparison, once its node is checked. */
type Side =
    | { kind: 'field'; name: string }
    | { kind: 'user'; key: string }
    | { kind: 'session'; key: string }
    | { kind: 'value'; literal: Scalar }

/** The rank of an operand for the left side of a comparison: a field, then a user value, then a session value, then a literal. */
const LEFT_RANK: Readonly<Record<Side['kind'], number>> = { field: 0, user: 1, session: 2, value: 3 }

/** The canonical form of a filter. Throws an Error for a tree that has no JSON form. */
export function toWire(expr: Expr): Condition {
    return writeCondition(expr, false) as Condition
}

/** The canonical form of a rule: `toWire`, and `exists` with its `{ other }` pairs as `_exists`. */
export function ruleToWire(rule: RuleExpr): Condition {
    return writeCondition(rule, true) as Condition
}

/** The most parts of one `_and` or `_or`, literals of one `_in`, and pairs of one `_exists` (`MAX_NODES`, `MAX_LITERALS`, `MAX_PAIRS` of the server). */
const MAX_NODES = 256
const MAX_LITERALS = 100
const MAX_PAIRS = 8

/**
 * A dense copy of a list of the tree; an error for anything that is not an array, or for a list longer than `max`.
 * The length is checked before the copy, so that a huge sparse array is never copied.
 */
function listOf(value: unknown, max: number, tooLong = NOT_VALID): unknown[] {
    if (!Array.isArray(value)) {
        throw new Error(NOT_VALID)
    }
    if (value.length > max) {
        throw new Error(tooLong)
    }
    return Array.from(value)
}

/** A list of exactly two items: the sides of a comparison, the body of `in`, a pair of `exists`. */
function twoOf(value: unknown): [unknown, unknown] {
    const list = listOf(value, 2)
    if (list.length !== 2) {
        throw new Error(NOT_VALID)
    }
    return [list[0], list[1]]
}

/** The one key of a node and its value; an error for anything that is not an object with one key. */
function nodeOf(node: unknown): [string, unknown] {
    if (typeof node !== 'object' || node === null || Array.isArray(node)) {
        throw new Error(NOT_VALID)
    }
    const keys = Object.keys(node)
    const key = keys[0]
    if (keys.length !== 1 || key === undefined) {
        throw new Error(NOT_VALID)
    }
    return [key, (node as Record<string, unknown>)[key]]
}

function writeCondition(node: unknown, rule: boolean): Json {
    const [key, body] = nodeOf(node)
    switch (key) {
        case 'and':
            return writeList(body, rule, '_and')
        case 'or':
            return writeList(body, rule, '_or')
        case 'not':
            return writeNot(body, rule)
        case 'in':
            return writeIn(body, '_in', rule)
        case 'isNull':
            return writeIsNull(body, true, rule)
        case 'exists':
            if (rule) {
                return writeExists(body)
            }
            throw new Error(NOT_VALID)
        default: {
            const operators = COMPARISONS[key]
            if (operators === undefined) {
                throw new Error(NOT_VALID)
            }
            return writeComparison(body, operators[0], operators[1], rule)
        }
    }
}

function writeList(body: unknown, rule: boolean, operator: '_and' | '_or'): Json {
    const parts = listOf(body, MAX_NODES, `an ${operator} takes at most ${MAX_NODES} parts`).map((part) => writeCondition(part, rule))
    if (operator === '_and' && parts.length === 0) {
        return {}
    }
    return { [operator]: parts }
}

function writeNot(body: unknown, rule: boolean): Json {
    const [key, inner] = nodeOf(body)
    if (key === 'in') {
        return writeIn(inner, '_nin', rule)
    }
    if (key === 'isNull') {
        return writeIsNull(inner, false, rule)
    }
    return { _not: writeCondition(body, rule) }
}

/** `_is_null` of a field, a user value or a session value; a literal or a condition as its operand has no JSON form. */
function writeIsNull(body: unknown, isNull: boolean, rule: boolean): Json {
    const side = sideOf(body, rule)
    if (side.kind === 'value') {
        throw new Error(NOT_VALID)
    }
    return entry(side, '_is_null', isNull)
}

function writeIn(body: unknown, operator: '_in' | '_nin', rule: boolean): Json {
    const [left, list] = twoOf(body)
    const side = sideOf(left, rule)
    // A user value in a list is for a rule (the core's manager roles); a filter refuses it before this.
    if (side.kind === 'value') {
        throw new Error(NOT_VALID)
    }
    const literals = listOf(list, MAX_LITERALS, `an ${operator} list takes at most ${MAX_LITERALS} literals`).map((item) => {
        const literal = sideOf(item, rule)
        if (literal.kind !== 'value') {
            throw new Error(NOT_VALID)
        }
        if (literal.literal === null) {
            throw new Error(NULL_LIST)
        }
        return literal.literal
    })
    return entry(side, operator, literals)
}

/**
 * A comparison: the field goes left, else the user value, else the session value; `turned` is the operator when the
 * sides swap.
 */
function writeComparison(body: unknown, operator: string, turned: string, rule: boolean): Json {
    const [first, second] = twoOf(body)
    const a = sideOf(first, rule)
    const b = sideOf(second, rule)
    if (a.kind === 'value' && b.kind === 'value') {
        throw new Error(TWO_LITERALS)
    }
    const keep = LEFT_RANK[a.kind] <= LEFT_RANK[b.kind]
    const [left, right, written] = keep ? [a, b, operator] : [b, a, turned]
    if (right.kind === 'value' && right.literal === null) {
        throw new Error(NULL_COMPARISON)
    }
    return entry(left, written, operand(right))
}

/** `{left: {operator: value}}` for a field, `{"_user": {key: {operator: value}}}` for a user value. */
function entry(left: Side, operator: string, value: unknown): Json {
    const operators = { [operator]: value }
    switch (left.kind) {
        case 'field':
            return { [left.name]: operators }
        case 'user':
            return { _user: { [left.key]: operators } }
        case 'session':
            return { _session: { [left.key]: operators } }
        default:
            throw new Error(NOT_VALID)
    }
}

/** The JSON of an operand on the right. */
function operand(side: Side): unknown {
    switch (side.kind) {
        case 'field':
            return { _field: side.name }
        case 'user':
            return { _user: side.key }
        case 'session':
            return { _session: side.key }
        case 'value':
            return side.literal
    }
}

/**
 * Checks an operand node: a field with a field name, `id` or `role` of the user, in a rule `mfa` or `kind` of the
 * session, or a literal that JSON can carry. A filter and a pair of `_exists` have no session value (the server
 * refuses it).
 */
function sideOf(node: unknown, rule: boolean): Side {
    const [key, body] = nodeOf(node)
    if (key === 'field' && typeof body === 'string' && FIELD_NAME.test(body)) {
        return { kind: 'field', name: body }
    }
    if (key === 'user' && typeof body === 'string' && USER_KEYS.includes(body)) {
        return { kind: 'user', key: body }
    }
    if (rule && key === 'session' && typeof body === 'string' && SESSION_KEYS.includes(body)) {
        return { kind: 'session', key: body }
    }
    if (key === 'value' && isLiteral(body)) {
        return { kind: 'value', literal: body }
    }
    throw new Error(NOT_VALID)
}

function isLiteral(value: unknown): value is Scalar {
    switch (typeof value) {
        case 'string':
        case 'boolean':
            return true
        case 'number':
            return Number.isFinite(value)
        default:
            return value === null
    }
}

/** `{"_exists": {"_collection": name, "_on": {other field: operand}}}`, the pairs in the order of the rule. */
function writeExists(body: unknown): Json {
    const { collection, where } = existsParts(body)
    const on: Record<string, unknown> = {}
    for (const item of where) {
        const pair = twoOf(item)
        const name = otherName(pair[0])
        if (Object.hasOwn(on, name)) {
            throw new Error(`an exists names the field "${name}" of the other collection twice`)
        }
        const side = sideOf(pair[1], false)
        if (side.kind === 'value' && side.literal === null) {
            throw new Error(NULL_PAIR)
        }
        on[name] = operand(side)
    }
    return { _exists: { _collection: collection, _on: on } }
}

/** The body of `exists`: an object with exactly `collection` (text, not empty) and `where` (1 to 8 pairs). */
function existsParts(body: unknown): { collection: string; where: unknown[] } {
    if (typeof body !== 'object' || body === null || Array.isArray(body) || Object.keys(body).length !== 2) {
        throw new Error(NOT_VALID)
    }
    const { collection, where: list } = body as Record<string, unknown>
    if (typeof collection !== 'string' || collection === '') {
        throw new Error(NOT_VALID)
    }
    const pairs = `an exists takes 1 to ${MAX_PAIRS} pairs`
    const where = listOf(list, MAX_PAIRS, pairs)
    if (where.length < 1) {
        throw new Error(pairs)
    }
    return { collection, where }
}

/** The first part of a pair: `{ other }` with a field name. */
function otherName(node: unknown): string {
    const [key, body] = nodeOf(node)
    if (key !== 'other' || typeof body !== 'string' || !FIELD_NAME.test(body)) {
        throw new Error(NOT_VALID)
    }
    return body
}
