// The schema builder. A package declares its collections in `schema.ts` with `defineSchema`.
// The result has two uses: `compiled` is the JSON that the server reads (it is validated in Rust),
// and the types of the handles give the client its row types, with no code generation.
//
// The server evaluates this file in QuickJS with no clock, no random source and no I/O.
// So this module is pure ES2023: it imports no Node module and reads no clock or random number.

import { type Expr, FerrobaseError, type Scalar } from './protocol.ts'
import { type ComparisonOperator, constantOf, foldComparison } from './fold.ts'
import { type Condition, ruleToWire, toWire } from './wire.ts'

// ---- The compiled schema (the JSON) ----

export type OnDelete = 'restrict' | 'cascade' | 'setNull'

/**
 * The client's tree of a rule: the shared `Expr` (`in` included), and `exists` with the operand `{ other }` of
 * its pairs. A field rule never has `exists`. The compiled schema holds its JSON form (`ruleToWire`, wire.ts).
 */
export type RuleTree =
    | { field: string }
    | { user: string }
    | { session: SessionKey }
    | { value: Scalar }
    | { other: string }
    | { eq: [RuleTree, RuleTree] }
    | { ne: [RuleTree, RuleTree] }
    | { lt: [RuleTree, RuleTree] }
    | { lte: [RuleTree, RuleTree] }
    | { gt: [RuleTree, RuleTree] }
    | { gte: [RuleTree, RuleTree] }
    | { in: [RuleTree, RuleTree[]] }
    | { and: RuleTree[] }
    | { or: RuleTree[] }
    | { not: RuleTree }
    | { isNull: RuleTree }
    | { exists: { collection: string; where: [RuleTree, RuleTree][] } }

/** A field of the compiled schema. `read` and `write`, its field rules, are in the JSON form (spec section 5). */
export type CompiledField =
    | { type: 'text' | 'int' | 'real' | 'bool' | 'date' | 'json'; required: boolean; default?: unknown; read?: Condition; write?: Condition }
    | { type: 'enum'; values: string[]; required: boolean; default?: unknown; read?: Condition; write?: Condition }
    | { type: 'relation'; target: string; onDelete: OnDelete; required: boolean; default?: unknown; read?: Condition; write?: Condition }

export interface CompiledIndex {
    fields: string[]
    unique: boolean
}

/** The row rules of a collection, in the JSON form; null for a rule that is not given (it denies). */
export interface CompiledRules {
    read: Condition | null
    create: Condition | null
    update: Condition | null
    delete: Condition | null
}

/** The most fields of a search index. */
export const MAX_SEARCH_FIELDS = 8

/** How a search index splits a text into terms (spec section 5.1). */
export type Analyzer = 'words' | 'english' | 'trigram'

const ANALYZERS: readonly Analyzer[] = ['words', 'english', 'trigram']

/** The search index of a collection in the compiled schema: always the three keys. */
export interface CompiledSearch {
    fields: string[]
    analyzer: Analyzer
    prefixIndex: boolean
}

export interface CompiledCollection {
    fields: Record<string, CompiledField>
    indexes: CompiledIndex[]
    rules: CompiledRules
    /** After `rules`; absent when the collection has no search index. */
    search?: CompiledSearch
}

export interface CompiledSchema {
    formatVersion: 5
    collections: Record<string, CompiledCollection>
}

// ---- Expressions of rules ----

/**
 * What a rule can do with a field, by its type: `ordered` fields (text, int, real, date, id) take every
 * operator; `equality` fields (bool, enum, relation) take `eq`, `ne` and `inList` only; a `json` field takes none.
 */
export type FieldKind = 'ordered' | 'equality' | 'json'

declare const refKind: unique symbol
declare const refValue: unique symbol

/**
 * A field of the row in a rule. `K` and `V` are for the type system only: `K` keeps a field from an operator
 * that its type does not allow, and `V` (the value type) types the list of `inList`.
 */
export type FieldRef<K extends FieldKind = FieldKind, V = unknown> = { readonly field: string; readonly [refKind]?: K; readonly [refValue]?: V }
/** A field of the other collection, in the condition of `exists`. */
export type OtherRef<K extends FieldKind = FieldKind> = { readonly other: string; readonly [refKind]?: K }
export type UserRef = { readonly user: string }

/** The keys of the session values of a rule (spec 1c, section 22a). */
export type SessionKey = 'mfa' | 'kind'
/** The kinds of a session, as `session.kind` gives them. `server` is server code that acts as a user. */
export type SessionKindName = 'user' | 'api_token' | 'impersonation' | 'server'
/** A value of the session in a rule. `V` (the value type) is for the type system only. */
export type SessionRef<V = unknown> = { readonly session: SessionKey; readonly [refValue]?: V }

declare const sessionMark: unique symbol
/**
 * An expression that reads no session value: a rule and a filter take it. A `SessionExpr` is not assignable to it
 * (review 30, item 3), so a widening cannot lose the session mark.
 */
export type RuleExpr = RuleTree & { readonly [sessionMark]?: never }
/**
 * An expression that reads a session value. A rule can hold it; a filter cannot (the server refuses it), so the
 * `where` of a filter takes a `FilterExpr`. The mark is a type only: the JSON is the same.
 */
export type SessionExpr = RuleTree & { readonly [sessionMark]: true }
/** What a rule takes: an expression with or without a session value. */
export type AnyRuleExpr = RuleExpr | SessionExpr
/** An expression that reads no session value: what the `where` of a filter returns. */
export type FilterExpr = RuleExpr
/** `SessionExpr` when one of the parts `T` reads a session value, else `RuleExpr`. */
type Marked<T> = [Extract<T, { readonly [sessionMark]: true }>] extends [never] ? RuleExpr : SessionExpr
/** What a session value can be compared with, apart from a literal of its own type. */
type SessionPeer = FieldRef<'ordered' | 'equality'> | UserRef | SessionRef

/** An operand of `eq` and `ne`: any field but a json field. */
export type Operand = Scalar | FieldRef<'ordered' | 'equality'> | UserRef | OtherRef<'ordered' | 'equality'>
/** An operand of `lt`, `lte`, `gt` and `gte`: no null literal, and only a field whose type has an order. */
export type OrderedOperand = string | number | boolean | FieldRef<'ordered'> | UserRef

// A field reference, the user marker and an expression are valid only when this module made them.
// A WeakSet is the brand: it needs no property on the object, so the JSON stays the same, and a hand-written
// `{ field: 'x' }` is refused. (A WeakSet is pure and exists in QuickJS.)
const madeOperands = new WeakSet<object>()
const madeExpressions = new WeakSet<object>()
// The call of `exists` that made each `{ other }` reference, so that a pair cannot use a reference of another `exists`.
const otherOwners = new WeakMap<object, object>()
// The collection definition that each `exists` node names; `defineSchema` resolves it to a name.
const existsTargets = new WeakMap<object, object>()
// The fields of each collection definition that `collection` made.
const definitionFields = new WeakMap<object, FieldMap>()

/** The rule whose function runs now, so that `inList` and `exists` can name it in an error. */
let running: { collection: string; rule: string } | undefined

function inRule(helper: string): string {
    return running === undefined ? `${helper}: ` : `collection "${running.collection}": the ${running.rule} rule: ${helper}: `
}

function madeOperand<T extends object>(value: T): T {
    madeOperands.add(Object.freeze(value))
    return value
}

function fieldRef(field: string): FieldRef {
    return madeOperand({ field })
}

/** The signed-in user: `user.id` is the operand `{ user: 'id' }` and `user.role` is `{ user: 'role' }`. */
export const user: { readonly id: UserRef; readonly role: UserRef } = Object.freeze({ id: madeOperand({ user: 'id' }), role: madeOperand({ user: 'role' }) })

/**
 * The session of the signed-in user (spec 1c, section 22a): `session.mfa` is true when the session proved a second
 * factor (false for an API token, impersonation and server code), and `session.kind` is `user`, `api_token`,
 * `impersonation` or `server`. A rule can read them; a filter cannot.
 */
export const session: { readonly mfa: SessionRef<boolean>; readonly kind: SessionRef<SessionKindName> } = Object.freeze({
    mfa: madeOperand({ session: 'mfa' as const }),
    kind: madeOperand({ session: 'kind' as const }),
})

function describeValue(value: unknown): string {
    return typeof value === 'object' && value !== null ? 'an object that this module did not make' : typeof value === 'number' ? String(value) : typeof value
}

function isLiteral(value: unknown): value is Scalar {
    return value === null || typeof value === 'string' || typeof value === 'boolean' || (typeof value === 'number' && Number.isFinite(value))
}

function operand(helper: string, value: Operand | OrderedOperand | SessionRef): RuleExpr {
    if (isLiteral(value)) {
        return { value }
    }
    if (typeof value === 'object' && madeOperands.has(value)) {
        return value
    }
    throw new Error(
        `${helper}: an operand must be a string, a finite number, a boolean, null, a field of the row, user.id, user.role, session.mfa or session.kind; got ${describeValue(value)}`
    )
}

const HELPERS = 'eq, ne, lt, lte, gt, gte, inList, isNull, exists, and, or or not'

function isMadeExpression(value: unknown): value is RuleTree {
    return typeof value === 'object' && value !== null && madeExpressions.has(value)
}

function expression(helper: string, value: RuleTree): RuleTree {
    if (!isMadeExpression(value)) {
        throw new Error(`${helper}: an argument must be an expression made by ${HELPERS}`)
    }
    return value
}

/** Registers `expr` as made by this module. Its type is the plain expression; an overload gives a `SessionExpr`. */
function made(expr: RuleTree): RuleExpr {
    madeExpressions.add(expr)
    return expr as RuleExpr
}

/**
 * The two operands of a comparison. Two literals are allowed here: a filter folds them (fold.ts), and a rule
 * refuses them in `finishRule`.
 */
function sides(helper: string, a: Operand | OrderedOperand | SessionRef, b: Operand | OrderedOperand | SessionRef): [RuleTree, RuleTree] {
    return [operand(helper, a), operand(helper, b)]
}

/**
 * Equal. A session value compares with a literal of its own type, a field, a user value or a session value; the result
 * is a `SessionExpr`, which a rule takes and a filter does not.
 *
 * The plain signature is first, so an argument typed `never` picks it, and again last, so `ReturnType<typeof eq>` is
 * `RuleExpr`.
 */
export function eq(a: Operand, b: Operand): RuleExpr
export function eq<V>(a: SessionRef<V>, b: NoInfer<V> | SessionPeer): SessionExpr
export function eq<V>(a: NoInfer<V> | SessionPeer, b: SessionRef<V>): SessionExpr
export function eq(a: Operand, b: Operand): RuleExpr
export function eq(a: Operand | SessionRef, b: Operand | SessionRef): RuleTree {
    return made({ eq: sides('eq', a, b) })
}
/** Not equal; a session value and the order of the signatures as in `eq`. */
export function ne(a: Operand, b: Operand): RuleExpr
export function ne<V>(a: SessionRef<V>, b: NoInfer<V> | SessionPeer): SessionExpr
export function ne<V>(a: NoInfer<V> | SessionPeer, b: SessionRef<V>): SessionExpr
export function ne(a: Operand, b: Operand): RuleExpr
export function ne(a: Operand | SessionRef, b: Operand | SessionRef): RuleTree {
    return made({ ne: sides('ne', a, b) })
}
export function lt(a: OrderedOperand, b: OrderedOperand): RuleExpr {
    return made({ lt: sides('lt', a, b) })
}
export function lte(a: OrderedOperand, b: OrderedOperand): RuleExpr {
    return made({ lte: sides('lte', a, b) })
}
export function gt(a: OrderedOperand, b: OrderedOperand): RuleExpr {
    return made({ gt: sides('gt', a, b) })
}
export function gte(a: OrderedOperand, b: OrderedOperand): RuleExpr {
    return made({ gte: sides('gte', a, b) })
}
/** All parts. A `SessionExpr` when a part reads a session value. */
export function and<T extends AnyRuleExpr[]>(...exprs: T): Marked<T[number]> {
    return made({ and: exprs.map((expr) => expression('and', expr)) }) as Marked<T[number]>
}
/** Any part. A `SessionExpr` when a part reads a session value. */
export function or<T extends AnyRuleExpr[]>(...exprs: T): Marked<T[number]> {
    return made({ or: exprs.map((expr) => expression('or', expr)) }) as Marked<T[number]>
}
/** The negation. A `SessionExpr` when the part reads a session value. */
export function not<T extends AnyRuleExpr>(expr: T): Marked<T> {
    return made({ not: expression('not', expr) }) as Marked<T>
}

/** The most literals that one `inList` can have. */
const IN_LIST_LIMIT = 100

/**
 * The field equals one of the literals. An empty list is always false. The list cannot hold null: to test for null,
 * use `isNull(x)`. A rule with a null in the list is refused when the schema is compiled.
 *
 * The first argument is a field of the row, or a user value (`user.id`, `user.role`) or a session value
 * (`session.kind`, `session.mfa`) in a rule: `inList(user.role, ['owner', 'admin'])`. A filter of an aggregate
 * refuses a user value and a session value.
 */
export function inList<V>(field: FieldRef<'ordered' | 'equality', V>, values: readonly NoInfer<V>[]): RuleExpr
export function inList(field: UserRef, values: readonly string[]): RuleExpr
export function inList<V>(field: SessionRef<V>, values: readonly NoInfer<V>[]): SessionExpr
export function inList(field: FieldRef<'ordered' | 'equality'> | UserRef | SessionRef, values: readonly unknown[]): RuleTree {
    if (typeof field !== 'object' || field === null || !madeOperands.has(field) || !('field' in field || 'user' in field || 'session' in field)) {
        throw new Error(
            `${inRule('inList')}the first argument must be a field of the row, a user value or a session value (not a literal or a field of the other collection of an exists)`
        )
    }
    if (!Array.isArray(values)) {
        throw new Error(`${inRule('inList')}the second argument must be an array of literals; got ${describeValue(values)}`)
    }
    if (values.length > IN_LIST_LIMIT) {
        throw new Error(`${inRule('inList')}the list has ${values.length} literals; at most ${IN_LIST_LIMIT} are allowed`)
    }
    // `Array.from`, not `.map`: `.map` skips a hole, which JSON would write as null.
    const list = Array.from(values, (value: unknown): RuleTree => {
        if (!isLiteral(value)) {
            throw new Error(`${inRule('inList')}a literal must be a string, a finite number, a boolean or null; got ${describeValue(value)}`)
        }
        return { value }
    })
    return made({ in: [field, list] })
}

/**
 * The operand is null. It is never unknown. This is the only test for null: a rule that compares with a null literal
 * is refused when the schema is compiled, and in a filter such a comparison matches no row. `not(isNull(x))` is
 * "x is not null".
 */
export function isNull(x: Operand): RuleExpr
export function isNull(x: SessionRef): SessionExpr
export function isNull(x: Operand | SessionRef): RuleTree {
    return made({ isNull: operand('isNull', x) })
}

function containsExists(expr: RuleTree): boolean {
    if ('exists' in expr) {
        return true
    }
    if ('and' in expr || 'or' in expr) {
        return ('and' in expr ? expr.and : expr.or).some(containsExists)
    }
    if ('isNull' in expr) {
        return containsExists(expr.isNull)
    }
    return 'not' in expr && containsExists(expr.not)
}

/** The pairs of the condition of one `exists`, each with the field of the other collection first. */
function existsPairs(condition: unknown, owner: object): [RuleTree, RuleTree][] {
    const fail = (problem: string) => new Error(`${inRule('exists')}${problem}`)
    if (!isMadeExpression(condition)) {
        throw fail(`the condition must be an expression made by eq or and; got ${describeValue(condition)}`)
    }
    if (containsExists(condition)) {
        throw fail('the condition has an exists inside it; exists inside exists is not allowed')
    }
    const items = 'and' in condition ? condition.and : [condition]
    if (items.length === 0) {
        throw fail('the condition is an empty and; it needs at least one eq')
    }
    return items.map((item): [RuleTree, RuleTree] => {
        if (!('eq' in item)) {
            throw fail(`the condition must be one eq or an and of eq; found "${Object.keys(item)[0]}"`)
        }
        const [a, b] = item.eq
        const aOther = 'other' in a
        const bOther = 'other' in b
        if (aOther && bOther) {
            throw fail('a pair compares two fields of the other collection; one side must be a field of the row, a user value or a literal')
        }
        if (!aOther && !bOther) {
            throw fail('a pair compares no field of the other collection; one side must be a field of the other collection')
        }
        const [other, value] = aOther ? [a, b] : [b, a]
        if (otherOwners.get(other) !== owner) {
            throw fail('a pair uses a field of the other collection of another exists')
        }
        return [other, value]
    })
}

/** Proxy over the fields of a row: each name gives a reference, an unknown name throws. */
function rowProxy(
    fieldNames: ReadonlySet<string>,
    missing: (property: string) => string,
    reference: (name: string) => object,
    refusal: (message: string) => Error = (message) => new Error(message)
): object {
    return new Proxy(
        {},
        {
            get(_target, property) {
                if (typeof property === 'symbol') {
                    return undefined
                }
                // A declared field wins; else `then` and `toJSON` are absent, so that a promise or JSON check of the proxy does not throw.
                if (!fieldNames.has(property) && (property === 'then' || property === 'toJSON')) {
                    return undefined
                }
                if (!fieldNames.has(property)) {
                    throw refusal(missing(property))
                }
                return reference(property)
            },
        }
    )
}

type OtherProxy<F extends FieldMap> = { readonly id: OtherRef<'ordered'> } & { readonly [K in keyof F]: OtherRef<KindOf<F[K]>> }

/**
 * At least one row of the other collection satisfies the condition: one `eq`, or an `and` of `eq`s, each of which
 * compares a field of the other collection (the callback's argument) with a field of the row, a user value or a literal.
 * `other` is a collection definition (the value that `collection` returns), of this schema or of `core`.
 */
export function exists<F extends FieldMap>(other: CollectionDefinition<F>, condition: (row: OtherProxy<F>) => RuleExpr): RuleExpr {
    const fields = typeof other === 'object' && other !== null ? definitionFields.get(other) : undefined
    if (fields === undefined) {
        throw new Error(`${inRule('exists')}the first argument must be a collection definition (the value that collection() returns); got ${describeValue(other)}`)
    }
    const owner = {}
    const names = new Set(['id', ...Object.keys(fields)])
    const proxy = rowProxy(
        names,
        (property) => `${inRule('exists')}the condition reads the field "${property}", which the other collection does not have (fields: ${[...names].join(', ')})`,
        (name) => {
            const reference = madeOperand({ other: name })
            otherOwners.set(reference, owner)
            return reference
        }
    )
    const node = made({ exists: { collection: '', where: existsPairs(condition(proxy as OtherProxy<F>), owner) } })
    existsTargets.set(node, other)
    return node
}

// ---- Field builders ----

declare const specType: unique symbol

/**
 * A field of a collection. The type parameters are for the type system only: the value, `required`, a
 * `default`, and what a rule can do with the field.
 */
export interface FieldSpec<V, R extends boolean, D extends boolean, K extends FieldKind = FieldKind> {
    readonly compiled: CompiledField
    readonly unique: boolean
    readonly [specType]: { value: V; required: R; hasDefault: D; kind: K }
}

type AnySpec = FieldSpec<unknown, boolean, boolean>
export type FieldMap = Record<string, AnySpec>

interface FieldOptions<V> {
    required?: boolean
    default?: V
    unique?: boolean
}

type IsRequired<O> = O extends { required: true } ? true : false
type HasDefault<O> = O extends { default: unknown } ? true : false

function spec<V, R extends boolean, D extends boolean, K extends FieldKind>(compiled: CompiledField, unique: boolean | undefined): FieldSpec<V, R, D, K> {
    return { compiled, unique: unique === true } as FieldSpec<V, R, D, K>
}

function withDefault(compiled: CompiledField, options: FieldOptions<unknown> | undefined): CompiledField {
    if (options !== undefined && 'default' in options && options.default !== undefined) {
        compiled.default = options.default
    }
    return compiled
}

type ScalarType = 'text' | 'int' | 'real' | 'bool' | 'date'

function scalar<V, O extends FieldOptions<V>, K extends FieldKind>(type: ScalarType, options: O | undefined): FieldSpec<V, IsRequired<O>, HasDefault<O>, K> {
    return spec(withDefault({ type, required: options?.required === true }, options), options?.unique)
}

declare const textType: unique symbol

/** `text()` returns this: a `FieldSpec<string, R, D, 'ordered'>` that the types know as a text field (for `search`). */
export type TextSpec<R extends boolean, D extends boolean> = FieldSpec<string, R, D, 'ordered'> & { readonly [textType]: true }

export function text<O extends FieldOptions<string> = {}>(options?: O): TextSpec<IsRequired<O>, HasDefault<O>> {
    // The brand is a phantom type, as the value type is: the object is the same as for every field.
    return scalar('text', options) as TextSpec<IsRequired<O>, HasDefault<O>>
}
export function int<O extends FieldOptions<number> = {}>(options?: O): FieldSpec<number, IsRequired<O>, HasDefault<O>, 'ordered'> {
    return scalar('int', options)
}
export function real<O extends FieldOptions<number> = {}>(options?: O): FieldSpec<number, IsRequired<O>, HasDefault<O>, 'ordered'> {
    return scalar('real', options)
}
export function bool<O extends FieldOptions<boolean> = {}>(options?: O): FieldSpec<boolean, IsRequired<O>, HasDefault<O>, 'equality'> {
    return scalar('bool', options)
}
/** Milliseconds since 1970 UTC. */
export function date<O extends FieldOptions<number> = {}>(options?: O): FieldSpec<number, IsRequired<O>, HasDefault<O>, 'ordered'> {
    return scalar('date', options)
}

export function enumOf<const V extends string, O extends FieldOptions<NoInfer<V>> = {}>(
    values: readonly V[],
    options?: O
): FieldSpec<V, IsRequired<O>, HasDefault<O>, 'equality'> {
    const compiled: CompiledField = { type: 'enum', values: [...values], required: options?.required === true }
    return spec(withDefault(compiled, options), options?.unique)
}

/** Any JSON value, typed as `T`. */
export function json<T = unknown>(options: FieldOptions<T> & { required: true; default: T }): FieldSpec<T, true, true, 'json'>
export function json<T = unknown>(options: FieldOptions<T> & { required: true }): FieldSpec<T, true, false, 'json'>
export function json<T = unknown>(options: FieldOptions<T> & { default: T }): FieldSpec<T, false, true, 'json'>
export function json<T = unknown>(options?: FieldOptions<T>): FieldSpec<T, false, false, 'json'>
export function json(options?: FieldOptions<unknown>): AnySpec {
    return spec(withDefault({ type: 'json', required: options?.required === true }, options), options?.unique)
}

declare const relationTarget: unique symbol

/**
 * The target of a relation field, for the type system only (no run-time value). `relation('authors')` is a
 * `RelationSpec<'authors'>`: the expand paths of a collection (`ExpandPath`) are read from it.
 */
export interface RelationSpec<T extends string> {
    readonly [relationTarget]: T
}

/** A link to a row of `target`: a collection of this schema by its name, else a core collection (`'users'`). */
export function relation<const T extends string, O extends FieldOptions<string> & { onDelete?: OnDelete } = {}>(
    target: T,
    options?: O
): FieldSpec<string, IsRequired<O>, HasDefault<O>, 'equality'> & RelationSpec<T> {
    const compiled: CompiledField = {
        type: 'relation',
        target,
        onDelete: options?.onDelete ?? 'restrict',
        required: options?.required === true,
    }
    // `spec` gives the same plain object as for every field: the target is a phantom type, as the value type is.
    return spec(withDefault(compiled, options), options?.unique) as FieldSpec<string, IsRequired<O>, HasDefault<O>, 'equality'> & RelationSpec<T>
}

// ---- Collections ----

declare const fieldsType: unique symbol

export interface IndexDefinition {
    fields: string[]
    unique?: boolean
}

/** What a rule can do with a field of this spec (`FieldKind`). */
export type KindOf<S> = S extends { readonly [specType]: { kind: infer K extends FieldKind } } ? K : FieldKind
/** The value type of a field spec, without `null`. */
export type ValueOf<S> = S extends { readonly [specType]: { value: infer V } } ? V : unknown

/** The typed row of the rules of a collection: `id` and each field as a `FieldRef`. */
export type RowProxy<F extends FieldMap> = { readonly id: FieldRef<'ordered', string> } & { readonly [K in keyof F]: FieldRef<KindOf<F[K]>, ValueOf<F[K]>> }
type Rule<F extends FieldMap> = (row: RowProxy<F>) => AnyRuleExpr

/** The rules of one field: who can read it (a user who fails does not get the field) and who can change it. No `exists`. */
export interface FieldRules<F extends FieldMap> {
    read?: Rule<F>
    write?: Rule<F>
}

/** The `fieldRules` of a collection: a key is a declared field (`id` has no field rules). */
export type FieldRulesMap<F extends FieldMap> = { readonly [K in keyof F]?: FieldRules<F> }

/**
 * The keys of a `fieldRules` argument that may have a read rule. A key is left out only when the type proves that
 * there is no read rule (the entry has no `read`, or its `read` is `undefined`): a row type that marks a field as
 * present while the server may omit it is the unsafe direction.
 */
type ReadRuleKeys<R> = {
    [K in keyof R]-?: 'read' extends keyof NonNullable<R[K]> ? ([NonNullable<NonNullable<R[K]>['read' & keyof NonNullable<R[K]>]>] extends [never] ? never : K) : never
}[keyof R]

/** The names of the `text` fields of `F`. */
export type TextFieldName<F extends FieldMap> = { [K in keyof F & string]: F[K] extends { readonly [textType]: true } ? K : never }[keyof F & string]

/** The search index of a collection (spec section 5.1): 1 to `MAX_SEARCH_FIELDS` text fields, in the column order of the index. */
export interface SearchOptions<X extends string> {
    fields: readonly [X, ...X[]]
    /** Default `words`. */
    analyzer?: Analyzer
    /** Default true; no effect with `trigram`. */
    prefixIndex?: boolean
}

export interface CollectionOptions<F extends FieldMap, R = {}, X extends TextFieldName<F> = never> {
    fields: F
    indexes?: IndexDefinition[]
    rules?: { read?: Rule<F>; create?: Rule<F>; update?: Rule<F>; delete?: Rule<F> }
    /** Rules on single fields, with the same typed row as `rules`. In the compiled schema each rule is on its field. */
    fieldRules?: FieldRulesMap<F> & R
    /** The search index of the collection: at most one, on text fields with no read rule. */
    search?: SearchOptions<X>
}

/** The name under which a schema knows a collection definition, or undefined when it does not know it. */
type ResolveCollection = (definition: object) => string | undefined

declare const readRulesType: unique symbol
declare const unknownRuleKeysType: unique symbol
declare const searchType: unique symbol

/**
 * A collection as written in `schema.ts`; `defineSchema` compiles it under its name. `H` is the fields that have
 * a read rule. `U` is the keys of `fieldRules` that are not fields: `defineSchema` accepts only a definition whose
 * `U` is never (a key cannot be refused where it is written without losing the row type of the rules). `X` is the
 * fields of its search index: `never` with no search. `collection()` gives the exact `X`; the default `string` is
 * the "any collection" of a constraint, so that a definition with search is a `CollectionDefinition<F>`.
 */
export interface CollectionDefinition<F extends FieldMap = FieldMap, H extends PropertyKey = PropertyKey, U extends PropertyKey = never, X extends string = string> {
    readonly compile: (name: string, resolve: ResolveCollection) => CompiledCollection
    readonly [fieldsType]: F
    readonly [readRulesType]: H
    readonly [unknownRuleKeysType]: U
    readonly [searchType]: X
}

export type SchemaDefinition = Record<string, CollectionDefinition<FieldMap, PropertyKey, never>>

/**
 * The search fields of a collection definition or handle; `never` with no search. A definition or handle typed with the
 * default of its search parameter (`string`: "any collection", also an annotation such as `CollectionDefinition<F>`)
 * names no search field either: `string` is not a list of fields, so it gives `never`.
 */
export type SearchFieldsOf<C> = C extends { readonly [searchType]: infer X extends string } ? (string extends X ? never : X) : never

declare const nameType: unique symbol
declare const schemaType: unique symbol

/**
 * A collection in the result of `defineSchema`: its name and compiled definition, and its row type for the type
 * system. The type parameters have no run-time value: `F` is the fields, `H` the fields that have a read rule, `N`
 * the collection's name and `S` the definitions of its schema (for the back-relations of `ExpandPath`). A handle
 * of an unknown collection (`CollectionHandle` with no arguments) has no expand paths.
 *
 * @example
 * const schema = defineSchema({ notes: collection({ fields: { title: text() } }) })
 * // typeof schema.notes is CollectionHandle<{ title: ... }, never, 'notes', { notes: ... }>
 */
export interface CollectionHandle<F extends FieldMap = FieldMap, H extends PropertyKey = PropertyKey, N extends string = string, S = unknown, X extends string = string> {
    readonly name: string
    readonly compiled: CompiledCollection
    readonly [fieldsType]: F
    readonly [readRulesType]: H
    readonly [nameType]: N
    readonly [schemaType]: S
    /** The fields of the search index (see `CollectionDefinition`): `never` with no search. */
    readonly [searchType]: X
}

const ORDERINGS: readonly string[] = ['lt', 'lte', 'gt', 'gte']

/** The most `exists` nodes that one rule can have. */
const EXISTS_LIMIT = 4

/** The collection whose rules are compiled, and what a rule of it can name. */
interface RuleScope {
    collection: string
    fieldNames: ReadonlySet<string>
    fields: Readonly<Record<string, CompiledField>>
    resolve: ResolveCollection
}

interface RuleWalk extends RuleScope {
    rule: string
    fieldRule: boolean
    exists: number
}

/**
 * Copies a rule tree into its compiled form, resolves the collection of each `exists`, and refuses what the
 * server refuses at start: an ordering operator on a bool, enum or relation field; a null literal in a comparison,
 * in the list of `inList` or in a pair of `exists`; a json field in any comparison; a field of the other collection
 * outside its `exists`; `exists` in a field rule. The types refuse the same where they know the field. The builder
 * functions accept a null literal, because a filter of an aggregate folds it (`compileFilter`).
 */
function finishRule(walk: RuleWalk, expr: RuleTree): RuleTree {
    const fail = (problem: string): never => {
        throw new Error(`collection "${walk.collection}": the ${walk.rule} rule ${problem}`)
    }
    // A made expression is not frozen, so a list of it can have a hole: `Array.from` sees it as undefined.
    if (typeof expr !== 'object' || expr === null) {
        return fail('has a part that is not an expression')
    }
    const each = (list: readonly RuleTree[]) => Array.from(list, (item) => finishRule(walk, item))
    const checkField = (item: RuleTree, operator: string) => {
        if (typeof item !== 'object' || item === null) {
            fail('has a part that is not an expression')
        }
        if ('field' in item) {
            const type = walk.fields[item.field]?.type
            if (type === 'json') {
                fail(`compares the json field "${item.field}" with "${operator}"; a json field cannot be compared`)
            }
            if (ORDERINGS.includes(operator) && (type === 'bool' || type === 'enum' || type === 'relation')) {
                fail(`compares the ${type} field "${item.field}" with "${operator}"; a bool, enum or relation field has eq and ne only`)
            }
        } else if ('value' in item && item.value === null) {
            fail(
                operator === 'in'
                    ? 'uses inList: the list holds null; use isNull(x), or not(isNull(x))'
                    : `compares null with "${operator}"; use isNull(x), or not(isNull(x))`
            )
        }
    }
    if ('field' in expr) {
        return { field: expr.field }
    }
    if ('user' in expr) {
        return { user: expr.user }
    }
    if ('session' in expr) {
        return { session: expr.session }
    }
    if ('value' in expr) {
        return { value: expr.value }
    }
    if ('other' in expr) {
        return fail(`uses the field "${expr.other}" of the other collection of an exists outside that exists`)
    }
    if ('and' in expr) {
        return { and: each(expr.and) }
    }
    if ('or' in expr) {
        return { or: each(expr.or) }
    }
    if ('not' in expr) {
        return { not: finishRule(walk, expr.not) }
    }
    if ('in' in expr) {
        const [field, list] = expr.in
        checkField(field, 'in')
        for (const item of Array.from(list)) {
            checkField(item, 'in')
        }
        return { in: [finishRule(walk, field), each(list)] }
    }
    if ('exists' in expr) {
        if (walk.fieldRule) {
            fail('uses exists; a field rule cannot use exists')
        }
        walk.exists += 1
        const definition = existsTargets.get(expr)
        const name = definition === undefined ? undefined : walk.resolve(definition)
        const otherFields = definition === undefined ? undefined : definitionFields.get(definition)
        if (name === undefined || otherFields === undefined) {
            return fail('uses exists on a collection that is not in this schema and is not a core collection')
        }
        const where = Array.from(expr.exists.where, (pair): [RuleTree, RuleTree] => {
            if (!Array.isArray(pair)) {
                return fail('has a part that is not an expression')
            }
            const [other, value] = Array.from(pair)
            if (typeof other !== 'object' || other === null || value === undefined) {
                return fail('has a part that is not an expression')
            }
            const otherName = 'other' in other ? other.other : ''
            if (otherFields[otherName]?.compiled.type === 'json') {
                fail(`compares the json field "${otherName}" of the other collection with "eq" in exists; a json field cannot be compared`)
            }
            if ('value' in value && value.value === null) {
                fail('uses exists: a pair cannot hold a null literal: compare with a field of the row or a user value')
            }
            if ('session' in value) {
                fail('uses exists: a pair cannot hold a session value')
            }
            checkField(value, 'eq')
            return [{ other: otherName }, finishRule(walk, value)]
        })
        return { exists: { collection: name, where } }
    }
    if ('isNull' in expr) {
        const operand = expr.isNull
        if (typeof operand !== 'object' || operand === null) {
            return fail('has a part that is not an expression')
        }
        // Before `checkField`: `isNull(null)` is refused as a literal operand, not as a comparison with null.
        if (!('field' in operand) && !('user' in operand) && !('session' in operand)) {
            fail('uses isNull of a value that is not a field, a user value or a session value')
        }
        checkField(operand, 'isNull')
        return { isNull: finishRule(walk, operand) }
    }
    const [operator, operands] = Object.entries(expr)[0] as [string, [RuleTree, RuleTree]]
    const sides = Array.from(operands)
    for (const item of sides) {
        checkField(item, operator)
    }
    // The JSON form has no comparison of two literals; in a rule it is a mistake (the rule would not read the row).
    if (sides.every((item) => 'value' in item)) {
        fail('compares two literals; compare a field or a value of the user')
    }
    return { [operator]: sides.map((item) => finishRule(walk, item)) } as RuleTree
}

function compileRule(scope: RuleScope, rule: string, fn: ((row: never) => unknown) | undefined, fieldRule: boolean): RuleTree | null {
    if (fn === undefined) {
        return null
    }
    if (typeof fn !== 'function') {
        throw new Error(`collection "${scope.collection}": the ${rule} rule must be a function`)
    }
    const row = rowProxy(
        scope.fieldNames,
        (property) =>
            `collection "${scope.collection}": the ${rule} rule reads the field "${property}", which the collection does not have (fields: ${[...scope.fieldNames].join(', ')})`,
        fieldRef
    )
    const previous = running
    running = { collection: scope.collection, rule }
    let result: unknown
    try {
        result = fn(row as never)
    } finally {
        running = previous
    }
    if (!isMadeExpression(result)) {
        throw new Error(`collection "${scope.collection}": the ${rule} rule must return an expression made by ${HELPERS}`)
    }
    const walk: RuleWalk = { ...scope, rule, fieldRule, exists: 0 }
    const compiled = finishRule(walk, result)
    if (walk.exists > EXISTS_LIMIT) {
        throw new Error(`collection "${scope.collection}": the ${rule} rule has ${walk.exists} exists; at most ${EXISTS_LIMIT} are allowed`)
    }
    return compiled
}

/**
 * The JSON form of a compiled rule tree (after `finishRule`, so each `exists` has its collection name). A rule that
 * is not given stays null. The error names the collection and the rule; the message of `ruleToWire` holds no literal.
 */
function wireRule(scope: RuleScope, rule: string, tree: RuleTree | null): Condition | null {
    if (tree === null) {
        return null
    }
    try {
        return ruleToWire(tree)
    } catch (error) {
        const detail = error instanceof Error ? error.message : String(error)
        throw new Error(`collection "${scope.collection}": the ${rule} rule has no JSON form: ${detail}`)
    }
}

/** The trees of the field rules of one field, kept beside the JSON form for the checks that read their fields. */
interface FieldRuleTrees {
    read: RuleTree | null
    write: RuleTree | null
}

/** The names of the row's fields that a compiled rule reads, in tree order. */
function ruleFields(expr: RuleTree): string[] {
    if ('field' in expr) {
        return [expr.field]
    }
    if ('user' in expr || 'session' in expr || 'value' in expr || 'other' in expr) {
        return []
    }
    if ('and' in expr) {
        return expr.and.flatMap(ruleFields)
    }
    if ('or' in expr) {
        return expr.or.flatMap(ruleFields)
    }
    if ('not' in expr) {
        return ruleFields(expr.not)
    }
    if ('in' in expr) {
        return ruleFields(expr.in[0])
    }
    if ('isNull' in expr) {
        return ruleFields(expr.isNull)
    }
    if ('exists' in expr) {
        return expr.exists.where.flatMap(([, value]) => ruleFields(value))
    }
    const [, operands] = Object.entries(expr)[0] as [string, RuleTree[]]
    return operands.flatMap(ruleFields)
}

/**
 * Refuses, as the server does, a field rule that names a field with a read rule (itself included): it would show
 * or hide its field, or allow or deny a write, by a hidden value.
 */
function refuseFieldRulesOnHiddenFields(collectionName: string, fields: Readonly<Record<string, CompiledField>>, trees: Readonly<Record<string, FieldRuleTrees>>): void {
    for (const [fieldName, field] of Object.entries(trees)) {
        for (const [kind, rule] of [['read', field.read], ['write', field.write]] as const) {
            const named = rule === null ? undefined : ruleFields(rule).find((name) => fields[name]?.read !== undefined)
            if (named !== undefined) {
                throw new Error(
                    `collection "${collectionName}": the ${fieldName}.${kind} rule names the field "${named}", which has a read rule; a field rule can name only id, fields without a read rule, and the user`
                )
            }
        }
    }
}

/**
 * Refuses, as the server does, a unique index (declared, or from `unique: true` on a field) that holds a field with a
 * read rule: a user who cannot read the field could write a guessed value and learn from `conflict` that a row holds it.
 */
function refuseUniqueOnHiddenFields(collectionName: string, fields: Readonly<Record<string, CompiledField>>, indexes: readonly CompiledIndex[]): void {
    for (const index of indexes) {
        const hidden = index.unique ? index.fields.find((name) => fields[name]?.read !== undefined) : undefined
        if (hidden !== undefined) {
            throw new Error(
                `collection "${collectionName}": the unique index on (${index.fields.join(', ')}) holds the field "${hidden}", which has a read rule; a unique index cannot hold one (a plain index can)`
            )
        }
    }
}

/** `never` when every key of `fieldRules` is a field; else a message, which `defineSchema` refuses. */
type UnknownRuleKeys<F extends FieldMap, R> = [Exclude<keyof R, keyof F>] extends [never] ? never : 'fieldRules has a key that is not a field'

const SEARCH_KEYS: readonly string[] = ['fields', 'analyzer', 'prefixIndex']

/**
 * The compiled search index of a collection, after its field rules are compiled (a field with a read rule is
 * refused). Each refusal names the collection and, where there is one, the field; the server refuses the same.
 */
function compileSearch(collectionName: string, fields: Readonly<Record<string, CompiledField>>, search: unknown): CompiledSearch {
    const fail = (problem: string): never => {
        throw new Error(`collection "${collectionName}": search: ${problem}`)
    }
    if (typeof search !== 'object' || search === null) {
        return fail('must be an object with fields, and optional analyzer and prefixIndex')
    }
    const options = search as Record<string, unknown>
    for (const key of Object.keys(options)) {
        if (!SEARCH_KEYS.includes(key)) {
            fail(`the key "${key}" is not an option of search (${SEARCH_KEYS.join(', ')})`)
        }
    }
    const names = options.fields
    if (!Array.isArray(names) || names.length === 0 || names.length > MAX_SEARCH_FIELDS) {
        return fail(`fields must be a list of 1 to ${MAX_SEARCH_FIELDS} names of text fields`)
    }
    const seen = new Set<string>()
    for (const name of Array.from(names as unknown[])) {
        if (typeof name !== 'string' || !Object.hasOwn(fields, name)) {
            fail(`"${String(name)}" is not a field of the collection (fields: ${Object.keys(fields).join(', ')})`)
        }
        const field = fields[name as string]
        if (field?.type !== 'text') {
            fail(`the field "${String(name)}" is ${field?.type}; a search index holds text fields only`)
        }
        if (field?.read !== undefined) {
            fail(`the field "${String(name)}", which has a read rule; a search index cannot hold one`)
        }
        if (seen.has(name as string)) {
            fail(`the field "${String(name)}" is given more than once`)
        }
        seen.add(name as string)
    }
    const analyzer = options.analyzer ?? 'words'
    if (typeof analyzer !== 'string' || !(ANALYZERS as readonly string[]).includes(analyzer)) {
        return fail(`the analyzer "${String(analyzer)}" is not one of ${ANALYZERS.join(', ')}`)
    }
    const prefixIndex = options.prefixIndex ?? true
    if (typeof prefixIndex !== 'boolean') {
        return fail('prefixIndex must be a boolean')
    }
    // The trigram analyzer has no prefix index: each term is a substring already.
    return { fields: [...seen], analyzer: analyzer as Analyzer, prefixIndex: analyzer !== 'trigram' && prefixIndex }
}

// The return type is NoInfer: else the contextual type in defineSchema would infer `R` when there is no `fieldRules`.
export function collection<F extends FieldMap, R = {}, const X extends TextFieldName<F> = never>(
    options: CollectionOptions<F, R, X>
): NoInfer<CollectionDefinition<F, ReadRuleKeys<R>, UnknownRuleKeys<F, R>, X>> {
    // The rule functions are called here, from defineSchema, and not when the collection is declared: so a rule can
    // name with exists a collection constant that is declared later in the file, or this collection itself.
    const compile = (name: string, resolve: ResolveCollection): CompiledCollection => {
        const fields: Record<string, CompiledField> = {}
        const indexes: CompiledIndex[] = (options.indexes ?? []).map((index) => ({ fields: [...index.fields], unique: index.unique === true }))
        for (const [fieldName, field] of Object.entries(options.fields)) {
            refuseUncarriable(`collection "${name}": the field name`, fieldName)
            fields[fieldName] = { ...field.compiled }
            if (field.unique) {
                indexes.push({ fields: [fieldName], unique: true })
            }
        }
        const scope: RuleScope = { collection: name, fieldNames: new Set(['id', ...Object.keys(options.fields)]), fields, resolve }
        const rules = options.rules
        const compiled: CompiledCollection = {
            fields,
            indexes,
            rules: {
                read: wireRule(scope, 'read', compileRule(scope, 'read', rules?.read, false)),
                create: wireRule(scope, 'create', compileRule(scope, 'create', rules?.create, false)),
                update: wireRule(scope, 'update', compileRule(scope, 'update', rules?.update, false)),
                delete: wireRule(scope, 'delete', compileRule(scope, 'delete', rules?.delete, false)),
            },
        }
        const fieldRuleTrees: Record<string, FieldRuleTrees> = {}
        const fieldRules: Readonly<Record<string, FieldRules<F> | undefined>> = options.fieldRules ?? {}
        for (const [fieldName, entry] of Object.entries(fieldRules)) {
            const target = Object.hasOwn(options.fields, fieldName) ? fields[fieldName] : undefined
            if (target === undefined) {
                throw new Error(
                    `collection "${name}": fieldRules has the key "${fieldName}", which is not a field of the collection (fields: ${Object.keys(options.fields).join(', ')})`
                )
            }
            const read = compileRule(scope, `${fieldName}.read`, entry?.read, true)
            const write = compileRule(scope, `${fieldName}.write`, entry?.write, true)
            fieldRuleTrees[fieldName] = { read, write }
            const readForm = wireRule(scope, `${fieldName}.read`, read)
            const writeForm = wireRule(scope, `${fieldName}.write`, write)
            if (readForm !== null) {
                target.read = readForm
            }
            if (writeForm !== null) {
                target.write = writeForm
            }
        }
        refuseFieldRulesOnHiddenFields(name, fields, fieldRuleTrees)
        refuseUniqueOnHiddenFields(name, fields, indexes)
        // The type `search?: SearchOptions` allows `undefined`, so `search: undefined` is the same as no search.
        if (options.search !== undefined) {
            compiled.search = compileSearch(name, fields, options.search)
        }
        return compiled
    }
    const definition = { compile }
    definitionFields.set(definition, options.fields)
    return definition as unknown as CollectionDefinition<F, ReadRuleKeys<R>, UnknownRuleKeys<F, R>, X>
}

// ---- Row types ----

type Simplify<T> = { [K in keyof T]: T[K] } & {}

type FieldValue<S> = S extends FieldSpec<infer V, infer R, infer D> ? (R extends true ? V : D extends true ? V : V | null) : never

type RequiredOnInsert<F extends FieldMap> = {
    [K in keyof F]: F[K] extends FieldSpec<unknown, true, false> ? K : never
}[keyof F]

/** The fields of a collection that have a read rule. */
export type ReadRulesOf<C> = C extends { readonly [readRulesType]: PropertyKey } ? C[typeof readRulesType] : never

/** The field map of a collection definition or handle. */
export type FieldsOf<C> = C extends { readonly [fieldsType]: infer F extends FieldMap } ? F : never

/**
 * The row of a collection: `id`, and each field. A field with `required: true` or with a `default` is not null.
 * A field with a read rule is optional: a user who fails the rule does not get it.
 */
export type InferRow<C extends { readonly [fieldsType]: FieldMap }> = Simplify<
    { id: string } & { [K in Exclude<keyof FieldsOf<C>, ReadRulesOf<C>>]: FieldValue<FieldsOf<C>[K]> } & {
        [K in Extract<keyof FieldsOf<C>, ReadRulesOf<C>>]?: FieldValue<FieldsOf<C>[K]>
    }
>

/** The row of an insert: a field with a default, and a field that is not required, can be left out. `id` is required. */
export type InferInsert<C extends { readonly [fieldsType]: FieldMap }> = Simplify<
    { id: string } & { [K in RequiredOnInsert<FieldsOf<C>>]: FieldValue<FieldsOf<C>[K]> } & {
        [K in Exclude<keyof FieldsOf<C>, RequiredOnInsert<FieldsOf<C>>>]?: FieldValue<FieldsOf<C>[K]>
    }
>

// ---- Expand paths ----
//
// The types are not recursive: a recursive alias with a depth counter fails with TS2589 (fact X6). `Graph` is
// built once for each schema; then each depth is its own alias over the one before it.

/** The target of a relation spec; never for a field that is not a relation. */
type TargetOf<Spec> = Spec extends { readonly [relationTarget]: infer T extends string } ? T : never

/**
 * The forward segment of field `K` with target `T`, as `[segment, next collection]`. The next collection of the
 * core `users` (a target that the schema does not have) is never: core has no relations. A field that has a read
 * rule (in `H`) is no segment: the expansion would tell which row the hidden value names.
 */
type ForwardSegment<S, K extends string, T, H> = K extends H ? never : [T] extends [never] ? never : T extends keyof S ? [K, T] : T extends 'users' ? [K, never] : never

type ForwardSegments<S, D> = { [K in keyof FieldsOf<D> & string]: ForwardSegment<S, K, TargetOf<FieldsOf<D>[K]>, ReadRulesOf<D>> }[keyof FieldsOf<D> & string]

/**
 * A relation field `K` of collection `M` with target `T`, as `[target, back segment, child]`. A field that is
 * not a relation (target never) is no link: the guard `[T] extends [never]` drops it here, because
 * `BackSegments` tests `L[0] extends N`, and `never extends N` is true (fact X6: without the guard every field
 * of every collection is a back segment, and 50 collections take 79 s). A field that has a read rule (in `H`)
 * is no link either.
 */
type BackLink<M extends string, K extends string, T, H> = K extends H ? never : [T] extends [never] ? never : [T, `${M}_via_${K}`, M]

/** Every back link of schema `S`, once for each schema (not once for each collection). */
type BackLinks<S> = {
    [M in keyof S & string]: { [K in keyof FieldsOf<S[M]> & string]: BackLink<M, K, TargetOf<FieldsOf<S[M]>[K]>, ReadRulesOf<S[M]>> }[keyof FieldsOf<S[M]> & string]
}[keyof S & string]

/** The back segments of collection `N`, as `[segment, child]`: the back links `L` whose target is `N`. */
type BackSegments<L, N> = L extends [unknown, string, string] ? (L[0] extends N ? [L[1], L[2]] : never) : never

/** For each collection of schema `S`: each segment and the collection that it leads to. */
type Graph<S> = { [N in keyof S & string]: { [P in ForwardSegments<S, S[N]> | BackSegments<BackLinks<S>, N> as P[0]]: P[1] } }

type Depth1<G> = { [N in keyof G]: keyof G[N] & string }
type Depth2<G> = { [N in keyof G]: { [K in keyof G[N] & string]: K | `${K}.${Depth1<G>[G[N][K] & keyof G]}` }[keyof G[N] & string] }
type Depth3<G> = { [N in keyof G]: { [K in keyof G[N] & string]: K | `${K}.${Depth2<G>[G[N][K] & keyof G]}` }[keyof G[N] & string] }

type PathsOf<D, N> = N extends keyof D ? D[N] : never

/**
 * Every expand path of a collection handle, to depth 3 (the server's `MAX_EXPAND_DEPTH`): segments joined with
 * `.`. A segment is a forward relation field of the collection (`author`), or a back-relation
 * `<collection>_via_<field>` for a relation field of a collection of the same schema that targets it
 * (`comments_via_note`). A link field with a read rule is no segment. A core collection has no segments, and a
 * relation to `users` ends the path. The types cannot see two rules of the server: a back field needs an index,
 * and a segment that more than one relation could name (a name with `_via_` in it) is refused.
 *
 * @example
 * const schema = defineSchema({
 *     notes: collection({ fields: { author: relation('authors') } }),
 *     authors: collection({ fields: { name: text() } }),
 * })
 * type P = ExpandPath<typeof schema.authors> // 'notes_via_author' | 'notes_via_author.author' | 'notes_via_author.author.notes_via_author'
 */
export type ExpandPath<C extends CollectionHandle> = PathsOf<Depth3<Graph<C[typeof schemaType]>>, C[typeof nameType]>

// ---- Filters of aggregates ----

/**
 * The typed row of a collection in a filter: `id` and each field of the collection, as `FieldRef`s. It is the
 * argument of the functions of `compileFilter` and of the `where` of `ferrobaseAggregate`.
 */
export type RowRefs<C extends CollectionHandle> = RowProxy<FieldsOf<C>>

/**
 * The most nodes that the server takes in a client filter (`MAX_NODES` in ferrobase-data). A field, a value and a
 * comparison are each one node, and each literal of an `inList` is one.
 */
const FILTER_NODE_LIMIT = 256

function unsupportedInFilter(what: string): FerrobaseError {
    return new FerrobaseError(
        'unsupported_expression',
        `A filter of an aggregate cannot use ${what}: a client filter reads only the fields of the row, with literals (use eq, ne, lt, lte, gt, gte, inList, isNull, and, or, not)`
    )
}

function invalidFilter(problem: string): FerrobaseError {
    return new FerrobaseError('invalid_expression', problem)
}

function filterNodes(expr: Expr): number {
    if ('field' in expr || 'user' in expr || 'value' in expr) {
        return 1
    }
    if ('and' in expr || 'or' in expr) {
        return 1 + (('and' in expr ? expr.and : expr.or).reduce((sum, item) => sum + filterNodes(item), 0))
    }
    if ('not' in expr) {
        return 1 + filterNodes(expr.not)
    }
    if ('isNull' in expr) {
        return 1 + filterNodes(expr.isNull)
    }
    if ('in' in expr) {
        return 1 + filterNodes(expr.in[0]) + expr.in[1].length
    }
    const [, operands] = Object.entries(expr)[0] as [string, [Expr, Expr]]
    return 1 + filterNodes(operands[0]) + filterNodes(operands[1])
}

/** One operand of a comparison of a filter: a field of the collection (not json; no ordering of a bool, enum or relation) or a literal. */
function filterOperand(handle: CollectionHandle, operator: string, item: RuleTree): Expr {
    if (typeof item !== 'object' || item === null) {
        throw invalidFilter(`collection "${handle.name}": the filter has a part that is not an expression`)
    }
    if ('field' in item) {
        const type = item.field === 'id' ? 'text' : handle.compiled.fields[item.field]?.type
        if (type === undefined) {
            throw invalidFilter(`collection "${handle.name}": the filter reads the field "${item.field}", which the collection does not have`)
        }
        if (type === 'json') {
            throw invalidFilter(`collection "${handle.name}": the filter compares the json field "${item.field}" with "${operator}"; a json field cannot be compared`)
        }
        if (ORDERINGS.includes(operator) && (type === 'bool' || type === 'enum' || type === 'relation')) {
            throw invalidFilter(
                `collection "${handle.name}": the filter compares the ${type} field "${item.field}" with "${operator}"; a bool, enum or relation field has eq and ne only`
            )
        }
        return { field: item.field }
    }
    if ('value' in item) {
        return { value: item.value }
    }
    if ('user' in item) {
        throw unsupportedInFilter(`user.${item.user}`)
    }
    if ('session' in item) {
        throw unsupportedInFilter(`session.${item.session}`)
    }
    throw unsupportedInFilter('a field of another collection')
}

// `Array.from`, not `.map`: a made expression is not frozen, so a list of it can have a hole, which `.map` keeps.
// `Array.from` gives `undefined` for it, which is refused as a part that is not an expression.
function filterCondition(handle: CollectionHandle, expr: RuleTree, negated = false): Expr {
    if (typeof expr !== 'object' || expr === null) {
        throw invalidFilter(`collection "${handle.name}": the filter has a part that is not an expression`)
    }
    if ('exists' in expr) {
        throw unsupportedInFilter('exists')
    }
    if ('and' in expr) {
        return { and: Array.from(expr.and, (item) => filterCondition(handle, item, negated)) }
    }
    if ('or' in expr) {
        return { or: Array.from(expr.or, (item) => filterCondition(handle, item, negated)) }
    }
    if ('not' in expr) {
        return { not: filterCondition(handle, expr.not, !negated) }
    }
    if ('isNull' in expr) {
        const operand = filterOperand(handle, 'isNull', expr.isNull)
        if ('value' in operand) {
            throw invalidFilter(`collection "${handle.name}": the filter has a part that is not an expression`)
        }
        return { isNull: operand }
    }
    if ('in' in expr) {
        const [field, list] = Array.from(expr.in)
        if (field === undefined || Array.isArray(field) || !Array.isArray(list)) {
            throw invalidFilter(`collection "${handle.name}": the filter has a part that is not an expression`)
        }
        // The nulls of the list are dropped, as in the live query (fold.ts, `foldList`). An item that is not a literal
        // stays, so that `toWire` refuses it.
        const items = Array.from(list, (item: RuleTree) => filterOperand(handle, 'in', item)).filter((item) => !('value' in item) || item.value !== null)
        return { in: [filterOperand(handle, 'in', field), items] }
    }
    if ('field' in expr || 'user' in expr || 'session' in expr || 'value' in expr || 'other' in expr) {
        throw invalidFilter(`collection "${handle.name}": a filter must be a comparison, inList, and, or or not`)
    }
    const [operator, operands] = Object.entries(expr)[0] as [string, [RuleTree, RuleTree]]
    const [a, b] = Array.from(operands, (item) => filterOperand(handle, operator, item))
    if (a === undefined || b === undefined) {
        throw invalidFilter(`collection "${handle.name}": the filter has a part that is not an expression`)
    }
    // A comparison with a null literal is unknown for each row, and a comparison of two literals needs no row. The JSON
    // form has neither: each becomes the constant that gives the same rows (fold.ts, `constantOf`). The live query's
    // adapter folds both the same way (collection.ts, `translateNode`).
    if (('value' in a && a.value === null) || ('value' in b && b.value === null)) {
        return constantOf(null, negated)
    }
    if ('value' in a && 'value' in b) {
        return constantOf(foldComparison(operator as ComparisonOperator, a.value, b.value), negated)
    }
    return { [operator]: [a, b] } as Expr
}

/**
 * Compiles the `where` of an aggregate into the tree that the server reads. `where` is written with the filter
 * builder of this module (`eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `inList`, `isNull`, `and`, `or`, `not`) over the
 * typed row of the collection. A client filter reads only the fields of the row: `user` and `exists` throw a
 * `FerrobaseError` with the code `unsupported_expression`. Else it refuses what the server refuses, with the code
 * `invalid_expression`: an unknown field, a json field, an ordering of a bool, enum or relation field, a tree of
 * more than 256 nodes, an expression that this module did not make. A comparison of two literals and a comparison
 * with a null literal fold as in the live query (null spec, section 7.1): two literals by the server's rules; a null
 * literal to false under an even number of `not` and to true under an odd number. True is an `and` of none, false an
 * `or` of none. A null of an `inList` is dropped. A field with a read rule is allowed:
 * the server reads a hidden value as null.
 */
export function compileFilter<C extends CollectionHandle>(handle: C, where: (row: RowRefs<C>) => FilterExpr): Expr {
    if (typeof where !== 'function') {
        throw invalidFilter(`collection "${handle.name}": where must be a function that returns an expression made by ${HELPERS}`)
    }
    const names = new Set(['id', ...Object.keys(handle.compiled.fields)])
    const row = rowProxy(
        names,
        (property) => `collection "${handle.name}": the filter reads the field "${property}", which the collection does not have (fields: ${[...names].join(', ')})`,
        fieldRef,
        invalidFilter
    )
    const result: unknown = where(row as RowRefs<C>)
    if (!isMadeExpression(result)) {
        throw invalidFilter(`collection "${handle.name}": the filter must return an expression made by ${HELPERS}`)
    }
    const tree = filterCondition(handle, result)
    const nodes = filterNodes(tree)
    if (nodes > FILTER_NODE_LIMIT) {
        throw invalidFilter(`collection "${handle.name}": the filter has ${nodes} nodes; at most ${FILTER_NODE_LIMIT} are allowed`)
    }
    // The frame carries the JSON form: a tree that has none (a field name that is not `[a-z][a-z0-9_]*`) is refused here,
    // so that the connection never meets it. The message of `toWire` holds no literal.
    try {
        toWire(tree)
    } catch (error) {
        throw unsupportedInFilter(`a tree with no JSON form (${error instanceof Error ? error.message : String(error)})`)
    }
    return tree
}

// ---- defineSchema ----

type Handles<S extends SchemaDefinition> = {
    readonly [K in keyof S & string]: S[K] extends CollectionDefinition<infer F>
        ? CollectionHandle<F, S[K][typeof readRulesType], K, S, SearchFieldsOf<S[K]>>
        : never
}

export type Schema<S extends SchemaDefinition> = Handles<S> & {
    readonly compiled: CompiledSchema
    readonly collections: Handles<S>
}

/** A plain object cannot carry the key `__proto__`: the assignment would be lost, so the builder refuses it. */
function refuseUncarriable(what: string, name: string): void {
    if (name === '__proto__') {
        throw new Error(`${what} "${name}" is not allowed: a JSON object built here cannot carry it`)
    }
}

const RESERVED = ['compiled', 'collections']

// The brand of a result of defineSchema, as for operands: the server's schema bundle checks the
// default export of `schema.ts` with isSchema, so a hand-made `{ compiled }` is refused.
const madeSchemas = new WeakSet<object>()

/** True when `value` is a result of `defineSchema` (not a copy or a look-alike). */
export function isSchema(value: unknown): boolean {
    return typeof value === 'object' && value !== null && madeSchemas.has(value)
}

export function defineSchema<const S extends SchemaDefinition>(definitions: S): Schema<S> {
    const compiled: CompiledSchema = { formatVersion: 5, collections: {} }
    const handles: Record<string, CollectionHandle> = {}
    // An exists names a collection of this schema by its name, and a core collection that is not in it as `core/<name>`.
    const names = new Map<object, string>()
    for (const [name, definition] of Object.entries(definitions)) {
        const other = names.get(definition)
        if (other !== undefined) {
            throw new Error(`collection "${other}" and collection "${name}" are the same collection definition; each name needs its own collection()`)
        }
        names.set(definition, name)
    }
    const coreNames = new Map<object, string>(Object.entries(core).map(([name, definition]) => [definition, `core/${name}`]))
    const resolve: ResolveCollection = (definition) => names.get(definition) ?? coreNames.get(definition)
    for (const [name, definition] of Object.entries(definitions)) {
        refuseUncarriable('collection name', name)
        if (RESERVED.includes(name)) {
            throw new Error(`collection name "${name}" is reserved: it is a property of the result of defineSchema`)
        }
        const collectionCompiled = definition.compile(name, resolve)
        compiled.collections[name] = collectionCompiled
        handles[name] = { name, compiled: collectionCompiled } as CollectionHandle
    }
    const schema = Object.assign({ compiled, collections: handles }, handles)
    madeSchemas.add(schema)
    return schema as unknown as Schema<S>
}

/**
 * The marker of the manager roles in the compiled core schema. The server replaces the list `[MANAGER_ROLES_MARKER]`
 * by the roles of its setting `auth.managerRoles`. It cannot be a role: a role matches `[a-z][a-z0-9_]*`.
 */
export const MANAGER_ROLES_MARKER = '$managerRoles'

/** The read rule of a private field of `users`: the user of the row, or a manager. */
function userOrManager(row: { readonly id: FieldRef<'ordered', string> }): RuleExpr {
    return or(eq(row.id, user.id), inList(user.role, [MANAGER_ROLES_MARKER]))
}

/**
 * The core collections, which every app has. `core.users` is the collection definition of `users`, for `exists`
 * in an app's rule; in an app's compiled schema it is named `core/users`. Each signed-in user reads each row's
 * `id` and `name`. The other fields are private: the user of the row and a manager read them. No client can
 * create, update or delete a user: a missing rule denies. The server writes `users` (sign-up, invites, the admin
 * routes).
 *
 * `role` is the user's role, as a rule sees it in `user.role`. It is text of `[a-z][a-z0-9_]*`, at most 32
 * characters; each app names its own roles, so it is not an enum. The server reads it at `hello`.
 *
 * A manager is a user whose role is in the server setting `auth.managerRoles`. The builder cannot know that
 * setting, so each private field's rule holds `inList(user.role, [MANAGER_ROLES_MARKER])`, and the server puts
 * the roles in place of the marker at start.
 */
export const core: {
    readonly users: CollectionDefinition<
        {
            name: TextSpec<true, true>
            role: TextSpec<true, true>
            email: TextSpec<false, false>
            username: TextSpec<false, false>
            email_verified: FieldSpec<boolean, true, true, 'equality'>
            disabled: FieldSpec<boolean, true, true, 'equality'>
            superuser: FieldSpec<boolean, true, true, 'equality'>
        },
        'role' | 'email' | 'username' | 'email_verified' | 'disabled' | 'superuser',
        never,
        never
    >
} = Object.freeze({
    users: collection({
        fields: {
            name: text({ required: true, default: '' }),
            role: text({ required: true, default: 'member' }),
            email: text(),
            username: text(),
            email_verified: bool({ required: true, default: false }),
            disabled: bool({ required: true, default: false }),
            superuser: bool({ required: true, default: false }),
        },
        rules: {
            // Each signed-in user: an `and` of no parts is true.
            read: () => and(),
        },
        fieldRules: {
            role: { read: userOrManager },
            email: { read: userOrManager },
            username: { read: userOrManager },
            email_verified: { read: userOrManager },
            disabled: { read: userOrManager },
            superuser: { read: userOrManager },
        },
    }),
})

/**
 * The core schema: `defineSchema(core)`. The server's core package is this schema, and an app subscribes to a core
 * collection with its handle: `ferrobaseCollection({ connection, collection: coreSchema.users })` (no `package`:
 * a core collection is addressed by its name).
 */
export const coreSchema: Schema<typeof core> = defineSchema(core)
