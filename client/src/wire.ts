// The JSON form of a filter and a rule, in Hasura's spelling: `{"owner": {"_eq": {"_user": "id"}}}`
// (spec section 5). The client keeps its tree (`Expr`, `RuleExpr`) inside and writes this form when it
// sends a filter or compiles a schema. The rules and the error texts are those of the Rust writer
// (`crates/ferrobase-data/src/wire.rs`, `write_condition`): both writers give the same text for a tree.
//
// The schema is compiled in QuickJS, so this module is pure ES2023: no Node API, and only type imports.
// An error message never holds a literal of the tree.

import type { Expr, Scalar } from './protocol.ts'
import type { RuleExpr } from './schema.ts'

/** A condition in its JSON form (spec section 5). */
export type Condition = { readonly [key: string]: unknown }

const NOT_VALID = 'the tree is not valid'
const TWO_LITERALS = 'a comparison of two literals has no JSON form'
const NULL_ORDERING = 'an ordering with null has no JSON form'

const FIELD_NAME = /^[a-z][a-z0-9_]*$/
const USER_KEYS: readonly string[] = ['id', 'role']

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
type Side = { kind: 'field'; name: string } | { kind: 'user'; key: string } | { kind: 'value'; literal: Scalar }

/** The canonical form of a filter. Throws an Error for a tree that has no JSON form. */
export function toWire(expr: Expr): Condition {
    return writeCondition(expr, false)
}

/** The canonical form of a rule: `toWire`, and `exists` with its `{ other }` pairs as `_exists`. */
export function ruleToWire(rule: RuleExpr): Condition {
    return writeCondition(rule, true)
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

function writeCondition(node: unknown, rule: boolean): Condition {
    const [key, body] = nodeOf(node)
    switch (key) {
        case 'and':
            return writeList(body, rule, '_and')
        case 'or':
            return writeList(body, rule, '_or')
        case 'not':
            return writeNot(body, rule)
        case 'in':
            return writeIn(body, '_in')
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
            return writeComparison(body, operators[0], operators[1])
        }
    }
}

function writeList(body: unknown, rule: boolean, operator: '_and' | '_or'): Condition {
    if (!Array.isArray(body)) {
        throw new Error(NOT_VALID)
    }
    const parts = body.map((part) => writeCondition(part, rule))
    if (operator === '_and' && parts.length === 0) {
        return {}
    }
    return { [operator]: parts }
}

function writeNot(body: unknown, rule: boolean): Condition {
    const [key, inner] = nodeOf(body)
    if (key === 'in') {
        return writeIn(inner, '_nin')
    }
    return { _not: writeCondition(body, rule) }
}

function writeIn(body: unknown, operator: '_in' | '_nin'): Condition {
    if (!Array.isArray(body) || body.length !== 2) {
        throw new Error(NOT_VALID)
    }
    const [left, list] = body
    const side = sideOf(left)
    if (side.kind !== 'field' || !Array.isArray(list)) {
        throw new Error(NOT_VALID)
    }
    const literals = list.map((item) => {
        const literal = sideOf(item)
        if (literal.kind !== 'value') {
            throw new Error(NOT_VALID)
        }
        return literal.literal
    })
    return entry(side, operator, literals)
}

/** A comparison: the field goes left, else the user value; `turned` is the operator when the sides swap. */
function writeComparison(body: unknown, operator: string, turned: string): Condition {
    if (!Array.isArray(body) || body.length !== 2) {
        throw new Error(NOT_VALID)
    }
    const a = sideOf(body[0])
    const b = sideOf(body[1])
    if (a.kind === 'value' && b.kind === 'value') {
        throw new Error(TWO_LITERALS)
    }
    const keep = a.kind === 'field' || (a.kind === 'user' && b.kind !== 'field')
    const [left, right, written] = keep ? [a, b, operator] : [b, a, turned]
    if (right.kind === 'value' && right.literal === null) {
        if (written === '_eq' || written === '_neq') {
            return entry(left, '_is_null', written === '_eq')
        }
        throw new Error(NULL_ORDERING)
    }
    return entry(left, written, operand(right))
}

/** `{left: {operator: value}}` for a field, `{"_user": {key: {operator: value}}}` for a user value. */
function entry(left: Side, operator: string, value: unknown): Condition {
    const operators = { [operator]: value }
    switch (left.kind) {
        case 'field':
            return { [left.name]: operators }
        case 'user':
            return { _user: { [left.key]: operators } }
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
        case 'value':
            return side.literal
    }
}

/** Checks an operand node: a field with a field name, `id` or `role` of the user, or a literal that JSON can carry. */
function sideOf(node: unknown): Side {
    const [key, body] = nodeOf(node)
    if (key === 'field' && typeof body === 'string' && FIELD_NAME.test(body)) {
        return { kind: 'field', name: body }
    }
    if (key === 'user' && typeof body === 'string' && USER_KEYS.includes(body)) {
        return { kind: 'user', key: body }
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
function writeExists(body: unknown): Condition {
    const { collection, where } = existsParts(body)
    const on: Record<string, unknown> = {}
    for (const pair of where) {
        if (!Array.isArray(pair) || pair.length !== 2) {
            throw new Error(NOT_VALID)
        }
        const name = otherName(pair[0])
        if (Object.hasOwn(on, name)) {
            throw new Error(`an exists names the field "${name}" of the other collection twice`)
        }
        on[name] = operand(sideOf(pair[1]))
    }
    return { _exists: { _collection: collection, _on: on } }
}

/** The body of `exists`: an object with exactly `collection` (text) and `where` (a list). */
function existsParts(body: unknown): { collection: string; where: unknown[] } {
    if (typeof body !== 'object' || body === null || Array.isArray(body) || Object.keys(body).length !== 2) {
        throw new Error(NOT_VALID)
    }
    const { collection, where } = body as Record<string, unknown>
    if (typeof collection !== 'string' || !Array.isArray(where)) {
        throw new Error(NOT_VALID)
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
