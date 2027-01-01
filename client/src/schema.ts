// The schema builder. A package declares its collections in `schema.ts` with `defineSchema`.
// The result has two uses: `compiled` is the JSON that the server reads (it is validated in Rust),
// and the types of the handles give the client its row types, with no code generation.
//
// The server evaluates this file in QuickJS with no clock, no random source and no I/O.
// So this module is pure ES2023: it imports no Node module and reads no clock or random number.

import { type Expr, FerrobaseError } from './protocol.ts'
import { type ComparisonOperator, constantOf, foldComparison } from './fold.ts'
import {
    and,
    type AnyRuleExpr,
    describeValue,
    eq,
    type FieldKind,
    type FieldRef,
    type Filter,
    type FilterExpr,
    HELPERS,
    inList,
    inRule,
    isMadeExpression,
    made,
    madeOperand,
    ne,
    or,
    type OtherRef,
    type RuleExpr,
    type RuleTree,
    runRule,
    type SessionKindName,
    type SessionRef,
    type UserRef,
} from './filter-core.ts'
import { type Condition, ruleToWire, toWire } from './wire.ts'

// The builder functions of a rule are those of the filter module (`@ferrobase/client/filter` exports them from the same
// file, filter-core.ts): one implementation, and one brand set.
export { and, eq, gt, gte, inList, isNull, lt, lte, ne, not, or } from './filter-core.ts'
export type {
    AnyRuleExpr,
    FieldKind,
    FieldRef,
    Filter,
    FilterExpr,
    Operand,
    OrderedOperand,
    OtherRef,
    RuleExpr,
    SessionExpr,
    SessionKey,
    SessionKindName,
    SessionRef,
    UserRef,
} from './filter-core.ts'

// ---- The compiled schema (the JSON) ----

export type OnDelete = 'restrict' | 'cascade' | 'setNull'

/** A field of the compiled schema. `read` and `write`, its field rules, are in the JSON form (spec section 5). */
export type CompiledField =
    // `maxBytes`: the most UTF-8 bytes of the text, or of the JSON text; absent when the field has no limit.
    | { type: 'json'; required: boolean; maxBytes?: number; default?: unknown; read?: Condition; write?: Condition }
    // `derived: true`: only the server writes the field, and no row that a user gets holds it (spec 10.1).
    | { type: 'text'; required: boolean; maxBytes?: number; default?: unknown; derived?: true; read?: Condition; write?: Condition }
    | { type: 'int' | 'real' | 'bool' | 'date'; required: boolean; default?: unknown; read?: Condition; write?: Condition }
    | { type: 'enum'; values: string[]; required: boolean; default?: unknown; read?: Condition; write?: Condition }
    | {
          type: 'relation'
          target: string
          onDelete: OnDelete
          required: boolean
          offboard?: 'reassign'
          // `drain: true`: only with `onDelete: 'setNull'`. A delete of the target row with many such rows nulls them in
          // separate commits before it deletes the row.
          drain?: true
          default?: unknown
          read?: Condition
          write?: Condition
      }
    // A file field has no default: `default?: undefined` lets code that reads `field.default` of any field type compile.
    | {
          type: 'file'
          required: boolean
          public: boolean
          maxBytes: number | null
          types: string[]
          thumbs: string[]
          default?: undefined
          read?: Condition
          write?: Condition
      }
    // The id of the Yjs document of the row (spec 10.1). It has no default and no field rule.
    | {
          type: 'yjs'
          required: true
          protectedKeys: string[]
          text?: CompiledYjsText
          default?: undefined
          read?: undefined
          write?: undefined
      }

/** Where the server writes the text of a Yjs document: a derived text field, and the root that the text comes from. */
export interface CompiledYjsText {
    field: string
    from: YjsExtractor
}

/** A root of a Yjs document by its kind and name: a `Y.Text`, a `Y.XmlFragment`, or a `Y.Map` of text cells. */
export type YjsExtractor = `${'text' | 'xmlFragment' | 'map'}:${string}`

/** The most protected keys of a `yjs` field. */
export const MAX_PROTECTED_KEYS = 32

/** The most bytes of a protected key and of the root name of an extractor. */
export const MAX_YJS_NAME_BYTES = 64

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
    formatVersion: 7
    collections: Record<string, CompiledCollection>
}

// ---- Expressions of rules ----
//
// The builder functions and their brands are in filter.ts. `user` and `exists` are for rules only, so they are here.

// The call of `exists` that made each `{ other }` reference, so that a pair cannot use a reference of another `exists`.
const otherOwners = new WeakMap<object, object>()
// The collection definition that each `exists` node names; `defineSchema` resolves it to a name.
const existsTargets = new WeakMap<object, object>()
// The join collection definition of each `exists` node with a join step; `defineSchema` resolves it to a name.
const throughTargets = new WeakMap<object, object>()
// The fields of each collection definition that `collection` made.
const definitionFields = new WeakMap<object, FieldMap>()
// The address `<peer>/<collection>` of each definition that `peerCollection` made; `defineSchema` resolves it to that name.
const peerAddresses = new WeakMap<object, string>()

function fieldRef(field: string): FieldRef {
    return madeOperand({ field })
}

/** The signed-in user: `user.id` is the operand `{ user: 'id' }` and `user.role` is `{ user: 'role' }`. */
export const user: { readonly id: UserRef; readonly role: UserRef } = Object.freeze({ id: madeOperand({ user: 'id' }), role: madeOperand({ user: 'role' }) })

/**
 * The session of the signed-in user (spec 1c, section 22a): `session.mfa` is true when the session proved a second
 * factor (false for an API token, impersonation, a package session and server code), and `session.kind` is `user`,
 * `api_token`, `impersonation`, `package` or `server`. `session.package` is the package that started a package session
 * and `session.reason` is its reason; both are null for another kind. A rule can read them; a filter cannot.
 */
export const session: {
    readonly mfa: SessionRef<boolean>
    readonly kind: SessionRef<SessionKindName>
    readonly package: SessionRef<string | null>
    readonly reason: SessionRef<string | null>
} = Object.freeze({
    mfa: madeOperand({ session: 'mfa' as const }),
    kind: madeOperand({ session: 'kind' as const }),
    package: madeOperand({ session: 'package' as const }),
    reason: madeOperand({ session: 'reason' as const }),
})

function containsExists(expr: RuleExpr): boolean {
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

/** The `eq` items of the condition of one `exists` or of its join step. `what` names it in a message. */
function conditionItems(condition: unknown, what: string): { eq: [RuleTree, RuleTree] }[] {
    const fail = (problem: string) => new Error(`${inRule('exists')}${problem}`)
    if (!isMadeExpression(condition)) {
        throw fail(`${what} must be an expression made by eq or and; got ${describeValue(condition)}`)
    }
    if (containsExists(condition)) {
        throw fail(
            what === 'the condition'
                ? 'the condition has an exists inside it; exists inside exists is not allowed'
                : 'the join step has an exists inside it; exists inside a join step is not allowed'
        )
    }
    const items = 'and' in condition ? condition.and : [condition]
    if (items.length === 0) {
        throw fail(`${what} is an empty and; it needs at least one eq`)
    }
    return items.map((item) => {
        if (!('eq' in item)) {
            throw fail(`${what} must be one eq or an and of eq; found "${Object.keys(item)[0]}"`)
        }
        return item
    })
}

/**
 * The pairs of the condition of a join step, each with the field of the join collection first. A field of the join
 * collection has the owner `join`, and a field of the other collection the owner `other`; at least one pair has one.
 */
function throughPairs(condition: unknown, join: object, other: object): [RuleTree, RuleTree][] {
    const fail = (problem: string) => new Error(`${inRule('exists')}${problem}`)
    const ownerOf = (side: RuleTree) => {
        if (!('other' in side)) {
            return 'value'
        }
        const owner = otherOwners.get(side)
        if (owner === join) {
            return 'join'
        }
        if (owner === other) {
            return 'other'
        }
        throw fail('a pair uses a field of the other collection of another exists')
    }
    let named = false
    const pairs = conditionItems(condition, 'the condition of the join step').map((item): [RuleTree, RuleTree] => {
        const [a, b] = item.eq
        const [aOwner, bOwner] = [ownerOf(a), ownerOf(b)]
        if (aOwner === 'join' && bOwner === 'join') {
            throw fail('a pair of the join step compares two fields of the join collection; one side must be a field of the other collection, a field of the row, a user value or a literal')
        }
        if (aOwner !== 'join' && bOwner !== 'join') {
            throw fail('a pair of the join step compares no field of the join collection; one side must be a field of the join collection')
        }
        const [field, value] = aOwner === 'join' ? [a, b] : [b, a]
        named ||= aOwner === 'other' || bOwner === 'other'
        return [field, value]
    })
    if (!named) {
        throw fail('the join step has no pair that names a field of the other collection; a join step needs one, so that it is not a cross product')
    }
    return pairs
}

/** The pairs of the condition of one `exists`, each with the field of the other collection first. */
function existsPairs(condition: unknown, owner: object): [RuleTree, RuleTree][] {
    const fail = (problem: string) => new Error(`${inRule('exists')}${problem}`)
    return conditionItems(condition, 'the condition').map((item): [RuleTree, RuleTree] => {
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
 * `other` is a collection definition (the value that `collection` returns), of this schema or of `ferrobaseTables`.
 *
 * `through` adds one join step (ruling 49 of plan mail-2): the row of the other collection must also have a row of the
 * join collection for which the second condition holds. That condition is one `eq` or an `and` of `eq`s; each compares a
 * field of the join collection (its first argument) with a field of the other collection (its second argument), a field
 * of the row, a user value or a literal, and at least one compares a field of the other collection. The pairs are
 * null-safe, as the pairs of `exists`. The join collection is not the rule's own collection, and the step has no
 * `exists` inside it. An `exists` with `through` counts 2 against the limit of 8 in one rule.
 */
export function exists<F extends FieldMap, J extends FieldMap>(
    other: CollectionDefinition<F>,
    condition: (row: OtherProxy<F>) => RuleExpr,
    options?: { through: [CollectionDefinition<J>, (join: OtherProxy<J>, other: OtherProxy<F>) => RuleExpr] }
): Filter {
    const fields = typeof other === 'object' && other !== null ? definitionFields.get(other) : undefined
    if (fields === undefined) {
        throw new Error(`${inRule('exists')}the first argument must be a collection definition (the value that collection() returns); got ${describeValue(other)}`)
    }
    const owner = {}
    const proxy = otherProxy(fields, owner, 'the condition', 'the other collection')
    const where = existsPairs(condition(proxy as OtherProxy<F>), owner)
    if (options === undefined) {
        const node = made({ exists: { collection: '', where } })
        existsTargets.set(node, other)
        return node
    }
    // A caller without the types can give anything: the step is checked before it is used.
    const through: unknown = typeof options === 'object' && options !== null ? options.through : undefined
    const [join, step]: unknown[] = Array.isArray(through) ? through : []
    const joinFields = typeof join === 'object' && join !== null ? definitionFields.get(join) : undefined
    if (typeof join !== 'object' || join === null || joinFields === undefined || typeof step !== 'function') {
        throw new Error(
            `${inRule('exists')}the join step must be { through: [collection definition, (join, other) => condition] } with a collection definition (the value that collection() returns); got ${describeValue(join)}`
        )
    }
    const [joinOwner, stepOwner] = [{}, {}]
    const joinProxy = otherProxy(joinFields, joinOwner, 'the condition of the join step', 'the join collection')
    const stepProxy = otherProxy(fields, stepOwner, 'the condition of the join step', 'the other collection')
    const stepCondition = step as (join: OtherProxy<J>, other: OtherProxy<F>) => unknown
    const throughWhere = throughPairs(stepCondition(joinProxy as OtherProxy<J>, stepProxy as OtherProxy<F>), joinOwner, stepOwner)
    const node = made({ exists: { collection: '', where, through: { collection: '', where: throughWhere } } })
    existsTargets.set(node, other)
    throughTargets.set(node, join)
    return node
}

/**
 * The read rule of the built-in collection `audit` (`{"_auditTarget": {}}`): a superuser reads each row, and another user
 * reads the rows of a record that the user reads now, under the read rule of its collection; for a deleted record with a
 * registered parent, the parent row under the read rule of the parent's collection. The server compiles it from the
 * registrations of the audit log, and refuses it in any other rule.
 */
export function auditTarget(): Filter {
    return made({ auditTarget: {} })
}

/** A proxy over the fields of `fields` whose references have the owner `owner`; an unknown name throws. */
function otherProxy(fields: FieldMap, owner: object, condition: string, collection: string): object {
    const names = new Set(['id', ...Object.keys(fields)])
    return rowProxy(
        names,
        (property) => `${inRule('exists')}${condition} reads the field "${property}", which ${collection} does not have (fields: ${[...names].join(', ')})`,
        (name) => {
            const reference = madeOperand({ other: name })
            otherOwners.set(reference, owner)
            return reference
        }
    )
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

declare const derivedType: unique symbol

/** The options of `text()`. `derived: true`: only the server writes the field, and no user reads it (spec 10.1). */
export interface TextOptions extends FieldOptions<string> {
    /** The most bytes of the text as UTF-8 (not characters); with no value, no limit. */
    maxBytes?: number
    derived?: boolean
}

/**
 * `text({ derived: true })` returns this: a text field that the server writes (from a `yjs` field). It is not in
 * `InferRow` or `InferInsert`; a search index can hold it.
 */
export type DerivedSpec = TextSpec<false, false> & { readonly [derivedType]: true }

export function text<O extends TextOptions & { derived: true }>(options: O): DerivedSpec
export function text<O extends TextOptions = {}>(options?: O): TextSpec<IsRequired<O>, HasDefault<O>>
export function text(options?: TextOptions): AnySpec {
    const compiled: Extract<CompiledField, { type: 'text' }> = { type: 'text', required: options?.required === true }
    withDefault(compiled, options)
    if (options?.maxBytes !== undefined) {
        compiled.maxBytes = options.maxBytes
    }
    if (options?.derived === true) {
        compiled.derived = true
    }
    // The brands are phantom types, as the value type is: the object is the same as for every field.
    return spec(compiled, options?.unique)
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

export interface JsonOptions<T> extends FieldOptions<T> {
    /** The most bytes of the JSON text of the value as UTF-8; with no value, no limit. */
    maxBytes?: number
}

/** Any JSON value, typed as `T`. */
export function json<T = unknown>(options: JsonOptions<T> & { required: true; default: T }): FieldSpec<T, true, true, 'json'>
export function json<T = unknown>(options: JsonOptions<T> & { required: true }): FieldSpec<T, true, false, 'json'>
export function json<T = unknown>(options: JsonOptions<T> & { default: T }): FieldSpec<T, false, true, 'json'>
export function json<T = unknown>(options?: JsonOptions<T>): FieldSpec<T, false, false, 'json'>
export function json(options?: JsonOptions<unknown>): AnySpec {
    const compiled: CompiledField = { type: 'json', required: options?.required === true }
    if (options?.maxBytes !== undefined) {
        compiled.maxBytes = options.maxBytes
    }
    return spec(withDefault(compiled, options), options?.unique)
}

declare const relationTarget: unique symbol

/**
 * The target of a relation field, for the type system only (no run-time value). `relation('authors')` is a
 * `RelationSpec<'authors'>`: the expand paths of a collection (`ExpandPath`) are read from it.
 */
export interface RelationSpec<T extends string> {
    readonly [relationTarget]: T
}

/** The targets that name the core collection `users`: the short name, and the explicit core address. */
type CoreUsers = 'users' | 'ferrobase/users'

/** The options of a relation field. `offboard: 'reassign'` is only for a relation to `users`. */
type RelationOptions<T extends string> = FieldOptions<string> & {
    onDelete?: OnDelete
    /** A user delete with a transfer writes the new user into the field of each row that names the deleted user. */
    offboard?: T extends CoreUsers ? 'reassign' : never
    /**
     * Only with `onDelete: 'setNull'` (any other action is refused when the schema is built). For a relation that very
     * many rows can have to one target row. With `drain: true`, a delete of the target row that more rows point to than
     * one chunk (`writes.drainChunkRows`) is not one transaction: the server answers the delete at once, then sets the
     * field of those rows to null in separate commits, and deletes the target row last. Until then the target row
     * stays, and other clients see the rows change before it goes. A delete with fewer rows is one transaction, as
     * with no `drain`.
     */
    drain?: boolean
}

/** A link to a row of `target`: a collection of this schema by its name, else a core collection (`'users'`). */
export function relation<const T extends string, O extends RelationOptions<T> = {}>(
    target: T,
    options?: O
): FieldSpec<string, IsRequired<O>, HasDefault<O>, 'equality'> & RelationSpec<T> {
    const compiled: CompiledField = {
        type: 'relation',
        target,
        onDelete: options?.onDelete ?? 'restrict',
        required: options?.required === true,
    }
    if (options?.offboard !== undefined) {
        compiled.offboard = options.offboard
    }
    if (options?.drain === true) {
        compiled.drain = true
    }
    // `spec` gives the same plain object as for every field: the target is a phantom type, as the value type is.
    return spec(withDefault(compiled, options), options?.unique) as FieldSpec<string, IsRequired<O>, HasDefault<O>, 'equality'> & RelationSpec<T>
}

export interface FileOptions {
    required?: boolean
    unique?: boolean
    /** A file of this field has a URL with no signature. */
    public?: boolean
    /** The most bytes of a file; with no value, the upload limit of the server. */
    maxBytes?: number
    /** `type/subtype` or `type/*`; with no value, each type. */
    types?: readonly string[]
    /** Thumbnail sizes `<w>x<h>` (part 1e-5). */
    thumbs?: readonly string[]
}

/** The id of an uploaded file. A file has no default: the field is empty until a file is attached. */
export function file<O extends FileOptions = {}>(options?: O): FieldSpec<string, IsRequired<O>, false, 'equality'> {
    const compiled: CompiledField = {
        type: 'file',
        required: options?.required === true,
        public: options?.public === true,
        maxBytes: options?.maxBytes ?? null,
        types: [...(options?.types ?? [])],
        thumbs: [...(options?.thumbs ?? [])],
    }
    return spec(compiled, options?.unique)
}

/** The options of `yjs()` (spec 10.1). */
export interface YjsFieldOptions {
    /** Root names that only server code may change: at most 32, each of 1 to 64 bytes. */
    protectedKeys?: readonly string[]
    /** The server writes the text of the root `from` into `field`, a `text({ derived: true })` field of the collection. */
    text?: { field: string; from: YjsExtractor }
}

/**
 * The id of the Yjs document of the row: a ULID, fixed for the life of the row. A row always has one; an insert may
 * leave it out, and the server makes one. A rule compares it with eq and ne only. It cannot have a field rule, be in an
 * index, or be in a search index.
 */
export function yjs(options?: YjsFieldOptions): FieldSpec<string, false, true, 'equality'> {
    const compiled: Extract<CompiledField, { type: 'yjs' }> = { type: 'yjs', required: true, protectedKeys: [...(options?.protectedKeys ?? [])] }
    if (options?.text !== undefined) {
        compiled.text = { field: options.text.field, from: options.text.from }
    }
    return spec(compiled, false)
}

/** The bytes of a text in UTF-8, as the server counts them. The schema evaluator has no `TextEncoder`. */
function utf8Bytes(text: string): number {
    let bytes = 0
    for (const character of text) {
        const code = character.codePointAt(0) ?? 0
        bytes += code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4
    }
    return bytes
}

const EXTRACTOR_KINDS: readonly string[] = ['text', 'xmlFragment', 'map']

/**
 * Refuses, as the server does, a wrong `yjs` or `derived` field (spec 10.1): the options of a yjs field, a yjs field in
 * an index, and a derived field that is required, has a default, is in a unique index, or is not the text of at most
 * one yjs field. The field rules are refused where they compile, and the search in `compileSearch`.
 */
function refuseYjsProblems(collectionName: string, fields: Readonly<Record<string, CompiledField>>, indexes: readonly CompiledIndex[]): void {
    const fail = (fieldName: string, problem: string): never => {
        throw new Error(`collection "${collectionName}": the field "${fieldName}": ${problem}`)
    }
    const sources = new Map<string, string>()
    for (const [fieldName, field] of Object.entries(fields)) {
        if (field.type === 'text' && field.derived === true) {
            if (field.required) {
                fail(fieldName, 'a derived field cannot be required: the server writes it after the insert')
            }
            if (field.default !== undefined) {
                fail(fieldName, 'a derived field cannot have a default')
            }
        }
        if (field.type !== 'yjs') {
            continue
        }
        if (field.protectedKeys.length > MAX_PROTECTED_KEYS) {
            fail(fieldName, `a yjs field has at most ${MAX_PROTECTED_KEYS} protected keys`)
        }
        const badKey = field.protectedKeys.find((key) => typeof key !== 'string' || key.length === 0 || utf8Bytes(key) > MAX_YJS_NAME_BYTES)
        if (badKey !== undefined) {
            fail(fieldName, `the protected key "${String(badKey)}" must have 1 to ${MAX_YJS_NAME_BYTES} bytes`)
        }
        const twice = field.protectedKeys.find((key, index) => field.protectedKeys.indexOf(key) !== index)
        if (twice !== undefined) {
            fail(fieldName, `the protected key "${twice}" is given twice`)
        }
        if (field.text === undefined) {
            continue
        }
        const from = String(field.text.from)
        const colon = from.indexOf(':')
        const kind = colon < 0 ? '' : from.slice(0, colon)
        const root = from.slice(colon + 1)
        if (!EXTRACTOR_KINDS.includes(kind)) {
            fail(fieldName, `the extractor "${from}" is not text:<root>, xmlFragment:<root> or map:<root>`)
        }
        if (root.length === 0 || utf8Bytes(root) > MAX_YJS_NAME_BYTES) {
            fail(fieldName, `the root "${root}" of the extractor must have 1 to ${MAX_YJS_NAME_BYTES} bytes`)
        }
        const target = field.text.field
        const derived = Object.hasOwn(fields, target) ? fields[target] : undefined
        if (derived?.type !== 'text' || derived.derived !== true) {
            fail(fieldName, `text.field "${target}" must be a text field of this collection with derived: true`)
        }
        const other = sources.get(target)
        if (other !== undefined) {
            fail(fieldName, `the yjs field "${other}" also writes its text to "${target}"; a derived field has one source`)
        }
        sources.set(target, fieldName)
    }
    for (const index of indexes) {
        for (const fieldName of index.fields) {
            const field = fields[fieldName]
            if (field?.type === 'yjs') {
                fail(fieldName, 'an index cannot hold a yjs field')
            }
            if (index.unique && field?.type === 'text' && field.derived === true) {
                fail(fieldName, 'a unique index cannot hold a derived field (a plain index can)')
            }
        }
    }
}

// ---- Collections ----

declare const fieldsType: unique symbol

export interface IndexDefinition {
    /**
     * The fields, in index order. A plain index of two or more fields can end with `id` or with `_seq` (the sequence
     * number of the commit), so that the rows with equal values of the other fields read in that order. Fields can come
     * after `_seq`: they are not keys, but a read takes their values from the index, with no read of the row. `id` can
     * come right after `_seq` (the full order), with such fields after it.
     */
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

/**
 * The most `exists` nodes that one rule can have; an `exists` with `through` counts 2 (`MAX_EXISTS` of the server,
 * ruling 49 of plan mail-2). The limit bounds the tables that one rule reads for each row.
 */
const EXISTS_LIMIT = 8

/** True when the field cannot hold null: `id`, or a required field. */
const cannotBeNull = (fields: FieldMap, name: string) => name === 'id' || fields[name]?.compiled.required === true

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
            if (ORDERINGS.includes(operator) && (type === 'bool' || type === 'enum' || type === 'relation' || type === 'file' || type === 'yjs')) {
                fail(`compares the ${type} field "${item.field}" with "${operator}"; a bool, enum, relation, file or yjs field has eq and ne only`)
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
    if ('auditTarget' in expr) {
        if (walk.fieldRule) {
            fail('uses auditTarget; a field rule cannot use auditTarget')
        }
        return { auditTarget: {} }
    }
    if ('exists' in expr) {
        if (walk.fieldRule) {
            fail('uses exists; a field rule cannot use exists')
        }
        const through = expr.exists.through
        if (through !== undefined && (typeof through !== 'object' || through === null)) {
            return fail('has a part that is not an expression')
        }
        walk.exists += through === undefined ? 1 : 2
        const definition = existsTargets.get(expr)
        const name = definition === undefined ? undefined : walk.resolve(definition)
        const otherFields = definition === undefined ? undefined : definitionFields.get(definition)
        if (name === undefined || otherFields === undefined) {
            return fail('uses exists on a collection that is not in this schema and is not a core collection')
        }
        // The fields of the first part of each pair, the collection that a message names, and, for a join step, the fields
        // of the other collection that the second part can name.
        const pairs = (list: readonly [RuleTree, RuleTree][], fields: FieldMap, collection: string, others?: FieldMap) =>
            Array.from(list, (pair): [RuleTree, RuleTree] => {
                if (!Array.isArray(pair)) {
                    return fail('has a part that is not an expression')
                }
                const [first, value] = Array.from(pair)
                if (typeof first !== 'object' || first === null || typeof value !== 'object' || value === null) {
                    return fail('has a part that is not an expression')
                }
                const fieldName = 'other' in first ? first.other : ''
                if (fields[fieldName]?.compiled.type === 'json') {
                    fail(`compares the json field "${fieldName}" of the ${collection} with "eq" in exists; a json field cannot be compared`)
                }
                if (others !== undefined && 'other' in value) {
                    if (others[value.other]?.compiled.type === 'json') {
                        fail(`compares the json field "${value.other}" of the other collection with "eq" in exists; a json field cannot be compared`)
                    }
                    // The pairs are null-safe: with two optional fields, a row with null on each side would match.
                    if (!cannotBeNull(fields, fieldName) && !cannotBeNull(others, value.other)) {
                        fail(
                            `uses exists with a join step that compares "${fieldName}" of the join collection with "${value.other}" of the other collection, and neither is required; one side must be required, so that null never matches null`
                        )
                    }
                    return [{ other: fieldName }, { other: value.other }]
                }
                if ('value' in value && value.value === null) {
                    fail('uses exists: a pair cannot hold a null literal: compare with a field of the row or a user value')
                }
                if ('session' in value) {
                    fail('uses exists: a pair cannot hold a session value')
                }
                checkField(value, 'eq')
                return [{ other: fieldName }, finishRule(walk, value)]
            })
        const where = pairs(expr.exists.where, otherFields, 'other collection')
        if (through === undefined) {
            return { exists: { collection: name, where } }
        }
        const joinDefinition = throughTargets.get(expr)
        const joinName = joinDefinition === undefined ? undefined : walk.resolve(joinDefinition)
        const joinFields = joinDefinition === undefined ? undefined : definitionFields.get(joinDefinition)
        if (joinName === undefined || joinFields === undefined) {
            return fail('uses exists with a join step on a collection that is not in this schema and is not a core collection')
        }
        if (joinName === walk.collection) {
            return fail("uses exists with a join step on its own collection; the join collection cannot be the rule's own collection")
        }
        return { exists: { collection: name, where, through: { collection: joinName, where: pairs(through.where, joinFields, 'join collection', otherFields) } } }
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
    const result: unknown = runRule(scope.collection, rule, () => fn(row as never))
    if (!isMadeExpression(result)) {
        throw new Error(`collection "${scope.collection}": the ${rule} rule must return an expression made by ${HELPERS}`)
    }
    const walk: RuleWalk = { ...scope, rule, fieldRule, exists: 0 }
    const compiled = finishRule(walk, result)
    if (walk.exists > EXISTS_LIMIT) {
        throw new Error(
            `collection "${scope.collection}": the ${rule} rule has ${walk.exists} exists (an exists with through counts 2); at most ${EXISTS_LIMIT} are allowed`
        )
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
        return [...expr.exists.where, ...(expr.exists.through?.where ?? [])].flatMap(([, value]) => ruleFields(value))
    }
    if ('auditTarget' in expr) {
        return []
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

const OFFBOARD_ONLY = 'offboard "reassign" is only for a relation to the core collection users'
const CORE_USERS_ADDRESS = 'ferrobase/users'

function offboardRefusal(collectionName: string, fieldName: string, problem: string): Error {
    return new Error(`offboard_field_invalid: collection "${collectionName}", field "${fieldName}": ${problem}`)
}

/**
 * Refuses, as the server does, an `offboard` value other than `reassign`, and the option on a field that is not a
 * relation to the core `users` (`users` or `ferrobase/users`): a transfer writes a user id into the field. The types
 * refuse it too, but a JS schema skips them.
 */
function refuseBadOffboard(collectionName: string, fieldName: string, field: CompiledField): void {
    const option: unknown = (field as { offboard?: unknown }).offboard
    if (option === undefined) {
        return
    }
    if (option !== 'reassign') {
        const shown = typeof option === 'string' ? JSON.stringify(option) : describeValue(option)
        throw offboardRefusal(collectionName, fieldName, `unknown offboard ${shown}; use reassign`)
    }
    if (field.type !== 'relation') {
        throw offboardRefusal(collectionName, fieldName, `${OFFBOARD_ONLY}; this field is not a relation`)
    }
    if (field.target !== 'users' && field.target !== CORE_USERS_ADDRESS) {
        throw offboardRefusal(collectionName, fieldName, `${OFFBOARD_ONLY}; this field is a relation to "${field.target}"`)
    }
}

/**
 * Refuses the option on a relation to `users` when the schema has its own collection `users`: the target then names
 * that collection, not the core one (as on the server). The address `ferrobase/users` still names the core one.
 */
function refuseOffboardOnLocalUsers(compiled: CompiledSchema): void {
    if (!Object.hasOwn(compiled.collections, 'users')) {
        return
    }
    for (const [collectionName, collectionCompiled] of Object.entries(compiled.collections)) {
        for (const [fieldName, field] of Object.entries(collectionCompiled.fields)) {
            if (field.type === 'relation' && field.offboard !== undefined && field.target === 'users') {
                throw offboardRefusal(collectionName, fieldName, `${OFFBOARD_ONLY}; this schema has its own collection users, which the relation names`)
            }
        }
    }
}

/** The most bytes that a row of the server's store holds (16 MiB): the largest `maxBytes` of a text or json field. */
const MAX_VALUE_FIELD_BYTES = 16 * 1_048_576

/** Refuses, as the server does, a `maxBytes` of a text or json field that is not an integer from 1 to 16 MiB. */
/**
 * Refuses, as the server does and with its text, `drain: true` on a field that is not a relation with
 * `onDelete: 'setNull'`. The types refuse it too, but a JS schema skips them.
 */
function refuseBadDrain(collectionName: string, fieldName: string, field: CompiledField): void {
    if ((field as { drain?: unknown }).drain !== true) {
        return
    }
    if (field.type !== 'relation' || field.onDelete !== 'setNull') {
        throw new Error(`collection "${collectionName}", field "${fieldName}": drain is only for a relation with onDelete setNull`)
    }
}

function refuseBadMaxBytes(collectionName: string, fieldName: string, field: CompiledField): void {
    if ((field.type !== 'text' && field.type !== 'json') || field.maxBytes === undefined) {
        return
    }
    if (!Number.isInteger(field.maxBytes) || field.maxBytes < 1 || field.maxBytes > MAX_VALUE_FIELD_BYTES) {
        throw new Error(`collection "${collectionName}", field "${fieldName}": maxBytes must be an integer from 1 to ${MAX_VALUE_FIELD_BYTES}`)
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
            refuseBadOffboard(name, fieldName, fields[fieldName])
            refuseBadDrain(name, fieldName, fields[fieldName])
            refuseBadMaxBytes(name, fieldName, fields[fieldName])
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
            const ruled = readForm !== null || writeForm !== null
            // The rules of the row give the access to a document (spec 14); no user reads or writes a derived field.
            if (ruled && target.type === 'yjs') {
                throw new Error(`yjs_field_rule: collection "${name}", field "${fieldName}": a yjs field cannot have a field rule`)
            }
            if (ruled && target.type === 'text' && target.derived === true) {
                throw new Error(`collection "${name}": the field "${fieldName}": a derived field cannot have a field rule`)
            }
            if (target.type === 'yjs') {
                continue
            }
            if (readForm !== null) {
                target.read = readForm
            }
            if (writeForm !== null) {
                target.write = writeForm
            }
        }
        refuseFieldRulesOnHiddenFields(name, fields, fieldRuleTrees)
        refuseUniqueOnHiddenFields(name, fields, indexes)
        refuseYjsProblems(name, fields, indexes)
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

/**
 * A collection of a required peer package, for `exists` (spec 8.2): `address` is `<peer>/<collection>`, and `fields`
 * names each field that a condition reads. The server checks that the peer is a required peer and has the fields.
 * A relation to it is `relation('<peer>/<collection>')`. A pair of `exists` is an equality, so each field has the
 * kind `equality`.
 */
export function peerCollection<const K extends string>(
    address: `${string}/${string}`,
    fields: readonly K[]
): CollectionDefinition<Record<K, FieldSpec<unknown, boolean, boolean, 'equality'>>> {
    if (typeof address !== 'string' || !/^[a-z][a-z0-9]*\/[a-z][a-z0-9_]*$/.test(address)) {
        throw new Error(`peerCollection: the address ${describeValue(address)} must be "<package>/<collection>", with a package name and a collection name`)
    }
    const peerFields: FieldMap = {}
    for (const field of fields) {
        if (typeof field !== 'string' || !/^[a-z][a-z0-9_]*$/.test(field) || field === 'id') {
            throw new Error(`peerCollection("${address}"): the field ${describeValue(field)} must be a field name, and "id" is implicit`)
        }
        // The type of a peer's field is not known here (the server checks that the field exists, and that a pair does not
        // compare a json field): a text spec is the placeholder that lets `exists` read the name.
        peerFields[field] = spec({ type: 'text', required: false }, false)
    }
    const definition = {
        compile: () => {
            throw new Error(`peerCollection("${address}") is a collection of a peer package, not a collection of this schema: use it only in exists`)
        },
    }
    definitionFields.set(definition, peerFields)
    peerAddresses.set(definition, address)
    return definition as unknown as CollectionDefinition<Record<K, FieldSpec<unknown, boolean, boolean, 'equality'>>>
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

/** The derived fields of a field map: no user reads or writes them. */
type DerivedKeys<F extends FieldMap> = { [K in keyof F]: F[K] extends DerivedSpec ? K : never }[keyof F]

/** The fields of a collection that a user can get: all but the derived fields. */
type SentKeys<C> = Exclude<keyof FieldsOf<C>, DerivedKeys<FieldsOf<C>>>

/**
 * The field map of a collection with no derived field: the fields that a filter, an order or an aggregate of a user
 * can name (the server refuses a derived field there).
 */
export type SentFieldsOf<C> = Pick<FieldsOf<C>, SentKeys<C>>

/**
 * The row of a collection: `id`, and each field but a derived field. A field with `required: true` or with a
 * `default` is not null. A field with a read rule is optional: a user who fails the rule does not get it.
 */
export type InferRow<C extends { readonly [fieldsType]: FieldMap }> = Simplify<
    { id: string } & { [K in Exclude<SentKeys<C>, ReadRulesOf<C>>]: FieldValue<FieldsOf<C>[K]> } & {
        [K in Extract<SentKeys<C>, ReadRulesOf<C>>]?: FieldValue<FieldsOf<C>[K]>
    }
>

/**
 * The row of an insert: a field with a default, and a field that is not required, can be left out. `id` is required.
 * A derived field is not in it: only the server writes one.
 */
export type InferInsert<C extends { readonly [fieldsType]: FieldMap }> = Simplify<
    { id: string } & { [K in Extract<RequiredOnInsert<FieldsOf<C>>, SentKeys<C>>]: FieldValue<FieldsOf<C>[K]> } & {
        [K in Exclude<SentKeys<C>, RequiredOnInsert<FieldsOf<C>>>]?: FieldValue<FieldsOf<C>[K]>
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
 * The typed row of a collection in a filter: `id` and each field of the collection but a derived field, as
 * `FieldRef`s. It is the argument of the functions of `compileFilter` and of the `where` of `ferrobaseAggregate`.
 */
export type RowRefs<C extends CollectionHandle> = RowProxy<SentFieldsOf<C>>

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
        if (ORDERINGS.includes(operator) && (type === 'bool' || type === 'enum' || type === 'relation' || type === 'file' || type === 'yjs')) {
            throw invalidFilter(
                `collection "${handle.name}": the filter compares the ${type} field "${item.field}" with "${operator}"; a bool, enum, relation, file or yjs field has eq and ne only`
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
    if ('auditTarget' in expr) {
        throw unsupportedInFilter('auditTarget')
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
    const compiled: CompiledSchema = { formatVersion: 7, collections: {} }
    const handles: Record<string, CollectionHandle> = {}
    // An exists names a collection of this schema by its name, and a built-in collection that is not in it as
    // `ferrobase/<name>`.
    const names = new Map<object, string>()
    for (const [name, definition] of Object.entries(definitions)) {
        const peer = peerAddresses.get(definition)
        if (peer !== undefined) {
            throw new Error(`collection "${name}" is peerCollection("${peer}"), a collection of a peer package: it is not a collection of this schema; use it only in exists`)
        }
        const other = names.get(definition)
        if (other !== undefined) {
            throw new Error(`collection "${other}" and collection "${name}" are the same collection definition; each name needs its own collection()`)
        }
        names.set(definition, name)
    }
    const coreNames = new Map<object, string>(Object.entries(ferrobaseTables).map(([name, definition]) => [definition, `ferrobase/${name}`]))
    const resolve: ResolveCollection = (definition) => names.get(definition) ?? coreNames.get(definition) ?? peerAddresses.get(definition)
    for (const [name, definition] of Object.entries(definitions)) {
        refuseUncarriable('collection name', name)
        if (RESERVED.includes(name)) {
            throw new Error(`collection name "${name}" is reserved: it is a property of the result of defineSchema`)
        }
        const collectionCompiled = definition.compile(name, resolve)
        compiled.collections[name] = collectionCompiled
        handles[name] = { name, compiled: collectionCompiled } as CollectionHandle
    }
    refuseOffboardOnLocalUsers(compiled)
    const schema = Object.assign({ compiled, collections: handles }, handles)
    madeSchemas.add(schema)
    return schema as unknown as Schema<S>
}

/**
 * The marker of the manager roles in the compiled core schema. The server replaces the list `[MANAGER_ROLES_MARKER]`
 * by the roles of its setting `auth.managerRoles`. It cannot be a role: a role matches `[a-z][a-z0-9_]*`.
 */
export const MANAGER_ROLES_MARKER = '$managerRoles'

/**
 * The read rule of a private field of `users`: the user of the row, or a manager. An extra field of `users`
 * (`extendUsers`) can use it as its read rule.
 */
export function userOrManager(row: { readonly id: FieldRef<'ordered', string> }): RuleExpr {
    return or(eq(row.id, user.id), inList(user.role, [MANAGER_ROLES_MARKER]))
}

/** The read rule of the group collections: a signed-in user whose role is not `guest`. */
function notAGuest(): RuleExpr {
    return ne(user.role, 'guest')
}

/** The write rule of the group collections: a manager, as the server setting `auth.managerRoles` names them. */
function managersOnly(): RuleExpr {
    return inList(user.role, [MANAGER_ROLES_MARKER])
}

/**
 * The core collections, which every app has: the tables of the built-in schema `ferrobase`. `ferrobaseTables.users`
 * is the collection definition of `users`, for `exists` in an app's rule; in an app's compiled schema it is named
 * `ferrobase/users`. They are not named `core`: that is a package name that an app can use. Each signed-in user
 * reads each row's `id`, `name` and `deleted`. The other fields are private: the user of the row and a manager read
 * them. No client can create, update or delete a user: a missing rule denies. The server writes `users` (sign-up,
 * invites, the admin routes).
 *
 * `deleted` is true for a deleted user. A delete keeps the row, so other rows that name the user keep a name to show
 * ("Alice (deleted)"); a member picker leaves such a row out. A deleted user is also disabled and has no credential,
 * and the state is final.
 *
 * `demo_package` is the demo marker: the name of the one package whose route can start a session of the user with no
 * proof, or null. Only auth writes it (`ferrobase auth set-demo`, the admin route, a seed with `demo: true`). A
 * superuser, a manager and a user of `auth.firstRole` never have it. It is private, as `role` is.
 *
 * `role` is the user's role, as a rule sees it in `user.role`. It is text of `[a-z][a-z0-9_]*`, at most 32
 * characters; each app names its own roles, so it is not an enum. The server reads it at `hello`.
 *
 * A manager is a user whose role is in the server setting `auth.managerRoles`. The builder cannot know that
 * setting, so each private field's rule holds `inList(user.role, [MANAGER_ROLES_MARKER])`, and the server puts
 * the roles in place of the marker at start.
 *
 * `app_passwords` holds the metadata of the app passwords of a user (one row for each device): the name, the
 * protocols (`scopes`: `dav`, `mail`, with one space between), the time of the create and of the last use. The
 * owner reads and deletes the rows; a delete revokes the app password at once. No client creates or updates a
 * row: the server's create call makes the row and gives the password text one time, and the server writes
 * `last_used`. The secret is never in this collection.
 *
 * `audit` is the record audit log: one row for each change of a record of a collection that a package registers, with
 * the time of the commit (`at`), the operation, the collection address, the record id, the value of the registered
 * parent field, the actor (`actor_kind`, and the user id for `user`) and the old and the new value of each registered
 * field that changed (`changes`: `{ "<field>": [old, new] }`). A row with the op `event` is an event of a package: it
 * has `kind`, `detail` and `package`, and no `changes`; its `collection` and `record` can be null. Only the server
 * writes it. Its read rule is `auditTarget()`: a user reads the record rows (not the events) of each record that the user reads, and a
 * superuser reads each row. A `sub` or an aggregate on it needs `collection` `eq` a collection address in its `where` (`audit_collection_required`).
 */
export const ferrobaseTables: {
    readonly users: CollectionDefinition<
        {
            name: TextSpec<true, true>
            role: TextSpec<true, true>
            email: TextSpec<false, false>
            username: TextSpec<false, false>
            email_verified: FieldSpec<boolean, true, true, 'equality'>
            disabled: FieldSpec<boolean, true, true, 'equality'>
            superuser: FieldSpec<boolean, true, true, 'equality'>
            deleted: FieldSpec<boolean, true, true, 'equality'>
            demo_package: TextSpec<false, false>
        },
        'role' | 'email' | 'username' | 'email_verified' | 'disabled' | 'superuser' | 'demo_package',
        never,
        never
    >
    readonly user_groups: CollectionDefinition<{ name: TextSpec<true, false>; description: TextSpec<false, false> }, never, never, never>
    readonly group_members: CollectionDefinition<
        {
            group_id: FieldSpec<string, true, false, 'equality'> & RelationSpec<'user_groups'>
            user: FieldSpec<string, true, false, 'equality'> & RelationSpec<'users'>
        },
        never,
        never,
        never
    >
    readonly app_passwords: CollectionDefinition<
        {
            user: FieldSpec<string, true, false, 'equality'> & RelationSpec<'users'>
            name: TextSpec<true, false>
            scopes: TextSpec<true, false>
            created: FieldSpec<number, true, false, 'ordered'>
            last_used: FieldSpec<number, false, false, 'ordered'>
        },
        never,
        never,
        never
    >
    readonly audit: CollectionDefinition<
        {
            at: FieldSpec<number, true, false, 'ordered'>
            op: FieldSpec<'create' | 'update' | 'delete' | 'event', true, false, 'equality'>
            collection: TextSpec<false, false>
            record: TextSpec<false, false>
            parent: TextSpec<false, false>
            actor_kind: FieldSpec<'user' | 'system' | 'cli' | 'job', true, false, 'equality'>
            actor: TextSpec<false, false>
            changes: FieldSpec<Record<string, [unknown, unknown]>, false, false, 'json'>
            kind: TextSpec<false, false>
            detail: FieldSpec<unknown, false, false, 'json'>
            package: TextSpec<false, false>
        },
        never,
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
            deleted: bool({ required: true, default: false }),
            demo_package: text(),
        },
        // A read of one role in pages: the index ends with `id`, so the cursor over `id` stays in it.
        indexes: [{ fields: ['role', 'id'] }],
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
            demo_package: { read: userOrManager },
        },
    }),
    user_groups: collection({
        fields: {
            name: text({ required: true, unique: true }),
            description: text(),
        },
        rules: {
            read: notAGuest,
            create: managersOnly,
            update: managersOnly,
            delete: managersOnly,
        },
    }),
    group_members: collection({
        fields: {
            group_id: relation('user_groups', { required: true, onDelete: 'cascade' }),
            user: relation('users', { required: true, onDelete: 'cascade' }),
        },
        indexes: [{ fields: ['group_id', 'user'], unique: true }, { fields: ['user'] }],
        rules: {
            read: notAGuest,
            create: managersOnly,
            update: managersOnly,
            delete: managersOnly,
        },
    }),
    app_passwords: collection({
        fields: {
            user: relation('users', { required: true, onDelete: 'cascade' }),
            name: text({ required: true }),
            scopes: text({ required: true }),
            created: date({ required: true }),
            last_used: date(),
        },
        // The owner reads and deletes. No client creates or updates a row: the server does (the create call, `last_used`).
        rules: { read: (row) => eq(row.user, user.id), delete: (row) => eq(row.user, user.id) },
        // Each read rule, the cap count and the list of one user filter on `user`.
        indexes: [{ fields: ['user'] }],
    }),
    audit: collection({
        fields: {
            at: date({ required: true }),
            op: enumOf(['create', 'update', 'delete', 'event'], { required: true }),
            // Null for an event of no collection, and for the record of an event.
            collection: text(),
            record: text(),
            parent: text(),
            actor_kind: enumOf(['user', 'system', 'cli', 'job'], { required: true }),
            actor: text(),
            // A record row has `changes`; an event has `kind`, `detail` and `package` in its place.
            changes: json<Record<string, [unknown, unknown]>>(),
            kind: text(),
            detail: json(),
            package: text(),
        },
        // A user reads the rows of each record that the user reads (a superuser: each row). No client writes a row: the
        // server does.
        rules: { read: () => auditTarget() },
        // The history of one record, the history under one parent, the newest rows first (also the trim by age), the
        // newest rows of one collection, the newest rows of one actor, and the newest events of one kind (a filter of a
        // kind that few rows have must not read each row). The pages read in (`at`, `_seq`, `id`) order: the ids of one
        // ms have no order, and the rows of one commit share `_seq`. The indexes of the time and of the actor also hold
        // `collection`: a read of some collections through them takes the collection of each row from the index, with
        // no read of the row (an actor with many rows and few in those collections; a long list of collections). The
        // index of a collection has `id` after `_seq` (the full order and each column of the key of a page). The
        // indexes of the time and of a collection also hold `op`: a filter of ops reads no row that it refuses.
        indexes: [
            { fields: ['collection', 'record', 'at'] },
            { fields: ['collection', 'parent', 'at'] },
            { fields: ['at', '_seq', 'collection', 'op'] },
            { fields: ['collection', 'at', '_seq', 'id', 'op'] },
            { fields: ['actor', 'at', '_seq', 'collection'] },
            { fields: ['kind', 'at', '_seq'] },
        ],
    }),
})

/**
 * The built-in schema `ferrobase`: `defineSchema(ferrobaseTables)`. The server's built-in package is this schema, and
 * an app subscribes to a core collection with its handle: `ferrobaseCollection({ connection, collection:
 * ferrobaseSchema.users })` (no `package`: a core collection is addressed by its name).
 */
export const ferrobaseSchema: Schema<typeof ferrobaseTables> = defineSchema(ferrobaseTables)

// ---- users.ts: the extra fields of users ----

/** The options of `extendUsers`: the extra fields of `users`, and the field rules of each (a read rule is required). */
export interface UsersExtensionOptions<F extends FieldMap, R = {}> {
    fields: F
    fieldRules: FieldRulesMap<F> & R
}

type BuiltinUsers = (typeof ferrobaseTables)['users']

/**
 * The result of `extendUsers`, the default export of `<app>/users.ts`. `compiled` holds the one collection `users` with
 * the extra fields only; the server appends them to the built-in `users`. `users` is the handle of `users` with the
 * built-in fields and the extra fields, for a subscription of the app.
 */
export interface UsersExtension<F extends FieldMap = FieldMap, H extends PropertyKey = PropertyKey> {
    readonly compiled: CompiledSchema
    readonly users: CollectionHandle<FieldsOf<BuiltinUsers> & F, ReadRulesOf<BuiltinUsers> | H, 'users', typeof ferrobaseTables, never>
}

// The brand of a result of extendUsers: the bundle of `users.ts` checks its default export with isUsersExtension.
const madeExtensions = new WeakSet<object>()

/** True when `value` is a result of `extendUsers` (not a copy or a look-alike). */
export function isUsersExtension(value: unknown): boolean {
    return typeof value === 'object' && value !== null && madeExtensions.has(value)
}

/**
 * The extra fields of the built-in collection `users`, as `<app>/users.ts` declares them:
 * `export default extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: () => and() } } })`.
 */
export function extendUsers<F extends FieldMap, R = {}>(options: UsersExtensionOptions<F, R>): UsersExtension<F, ReadRuleKeys<R>> {
    const fail = (problem: string): never => {
        throw new Error(`users.ts: extendUsers: ${problem}`)
    }
    if (typeof options !== 'object' || options === null || typeof options.fields !== 'object' || options.fields === null) {
        return fail('the argument must be { fields, fieldRules }')
    }
    const search = (options as { search?: { fields?: unknown } }).search
    if (search !== undefined) {
        const first: unknown = Array.isArray(search?.fields) ? search.fields[0] : undefined
        if (first === undefined) {
            fail('users has no search index; remove the option search')
        }
        fail(`the field "${String(first)}" cannot be in a search index: users has no search index`)
    }
    for (const key of Object.keys(options)) {
        if (key !== 'fields' && key !== 'fieldRules') {
            fail(`the option "${key}" is not allowed: an extension of users has fields and fieldRules only`)
        }
    }
    const fields: FieldMap = options.fields
    const names = Object.keys(fields)
    if (names.length === 0) {
        fail('no field is declared; remove users.ts or declare a field')
    }
    const builtin = ferrobaseSchema.users.compiled.fields
    for (const name of names) {
        const field = fields[name]
        if (name === 'id' || Object.hasOwn(builtin, name)) {
            fail(`the field "${name}" is a built-in field of users; give the extra field another name`)
        }
        if (field?.compiled.type === 'relation') {
            fail(`the field "${name}" is a relation; an extra field of users cannot be one`)
        }
        if (field?.unique === true) {
            fail(`the field "${name}" is unique; an extra field of users cannot be unique`)
        }
        if (field?.compiled.required === true && field.compiled.default === undefined) {
            fail(`the field "${name}" is required with no default; Ferrobase makes users with no value for an extra field`)
        }
    }
    const fieldRules: Readonly<Record<string, FieldRules<F> | undefined>> = options.fieldRules ?? {}
    for (const key of Object.keys(fieldRules)) {
        if (!Object.hasOwn(fields, key)) {
            fail(`fieldRules has the key "${key}", which is not an extra field (fields: ${names.join(', ')})`)
        }
    }
    for (const name of names) {
        if (fieldRules[name]?.read === undefined) {
            fail(`the field "${name}" has no read rule; each extra field of users needs one: fieldRules: { ${name}: { read } }`)
        }
    }
    // The extra fields compile as the fields of any collection. A field rule cannot use exists, so the resolver of the
    // built-in schema is enough.
    const builtinNames = new Map<object, string>(Object.entries(ferrobaseTables).map(([name, definition]) => [definition, name]))
    const extra = collection({ fields: options.fields, fieldRules: options.fieldRules }).compile('users', (definition) => builtinNames.get(definition))
    const compiled: CompiledSchema = { formatVersion: 7, collections: { users: extra } }
    const users = { name: 'users', compiled: { ...ferrobaseSchema.users.compiled, fields: { ...builtin, ...extra.fields } } }
    const extension = Object.freeze({ compiled, users })
    madeExtensions.add(extension)
    return extension as unknown as UsersExtension<F, ReadRuleKeys<R>>
}
