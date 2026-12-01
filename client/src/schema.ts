// The schema builder. A package declares its collections in `schema.ts` with `defineSchema`.
// The result has two uses: `compiled` is the JSON that the server reads (it is validated in Rust),
// and the types of the handles give the client its row types, with no code generation.
//
// The server evaluates this file in QuickJS with no clock, no random source and no I/O.
// So this module is pure ES2023: it imports no Node module and reads no clock or random number.

import type { Expr, Scalar } from './protocol.ts'

// ---- The compiled schema (the JSON) ----

export type OnDelete = 'restrict' | 'cascade' | 'setNull'

export type CompiledField =
    | { type: 'text' | 'int' | 'real' | 'bool' | 'date' | 'json'; required: boolean; default?: unknown }
    | { type: 'enum'; values: string[]; required: boolean; default?: unknown }
    | { type: 'relation'; target: string; onDelete: OnDelete; required: boolean; default?: unknown }

export interface CompiledIndex {
    fields: string[]
    unique: boolean
}

export interface CompiledRules {
    read: Expr | null
    create: Expr | null
    update: Expr | null
    delete: Expr | null
}

export interface CompiledCollection {
    fields: Record<string, CompiledField>
    indexes: CompiledIndex[]
    rules: CompiledRules
}

export interface CompiledSchema {
    formatVersion: 1
    collections: Record<string, CompiledCollection>
}

// ---- Expressions of rules ----

export type FieldRef = { readonly field: string }
export type UserRef = { readonly user: string }
export type Operand = Scalar | FieldRef | UserRef

// A field reference, the user marker and an expression are valid only when this module made them.
// A WeakSet is the brand: it needs no property on the object, so the JSON stays the same, and a hand-written
// `{ field: 'x' }` is refused. (A WeakSet is pure and exists in QuickJS.)
const madeOperands = new WeakSet<object>()
const madeExpressions = new WeakSet<object>()

function madeOperand<T extends object>(value: T): T {
    madeOperands.add(Object.freeze(value))
    return value
}

function fieldRef(field: string): FieldRef {
    return madeOperand({ field })
}

/** The signed-in user. `user.id` is the operand `{ user: 'id' }`. */
export const user: { readonly id: UserRef } = Object.freeze({ id: madeOperand({ user: 'id' }) })

function describeValue(value: unknown): string {
    return typeof value === 'object' && value !== null ? 'an object that this module did not make' : typeof value === 'number' ? String(value) : typeof value
}

function operand(helper: string, value: Operand): Expr {
    if (value === null || typeof value === 'string' || typeof value === 'boolean' || (typeof value === 'number' && Number.isFinite(value))) {
        return { value }
    }
    if (typeof value === 'object' && madeOperands.has(value)) {
        return value
    }
    throw new Error(
        `${helper}: an operand must be a string, a finite number, a boolean, null, a field of the row or user.id; got ${describeValue(value)}`
    )
}

function expression(helper: string, value: Expr): Expr {
    if (typeof value !== 'object' || value === null || !madeExpressions.has(value)) {
        throw new Error(`${helper}: an argument must be an expression made by eq, ne, lt, lte, gt, gte, and, or or not`)
    }
    return value
}

function made(expr: Expr): Expr {
    madeExpressions.add(expr)
    return expr
}

export function eq(a: Operand, b: Operand): Expr {
    return made({ eq: [operand('eq', a), operand('eq', b)] })
}
export function ne(a: Operand, b: Operand): Expr {
    return made({ ne: [operand('ne', a), operand('ne', b)] })
}
export function lt(a: Operand, b: Operand): Expr {
    return made({ lt: [operand('lt', a), operand('lt', b)] })
}
export function lte(a: Operand, b: Operand): Expr {
    return made({ lte: [operand('lte', a), operand('lte', b)] })
}
export function gt(a: Operand, b: Operand): Expr {
    return made({ gt: [operand('gt', a), operand('gt', b)] })
}
export function gte(a: Operand, b: Operand): Expr {
    return made({ gte: [operand('gte', a), operand('gte', b)] })
}
export function and(...exprs: Expr[]): Expr {
    return made({ and: exprs.map((expr) => expression('and', expr)) })
}
export function or(...exprs: Expr[]): Expr {
    return made({ or: exprs.map((expr) => expression('or', expr)) })
}
export function not(expr: Expr): Expr {
    return made({ not: expression('not', expr) })
}

// ---- Field builders ----

declare const specType: unique symbol

/** A field of a collection. The type parameters are for the type system only: the value, `required`, and a `default`. */
export interface FieldSpec<V, R extends boolean, D extends boolean> {
    readonly compiled: CompiledField
    readonly unique: boolean
    readonly [specType]: { value: V; required: R; hasDefault: D }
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

function spec<V, R extends boolean, D extends boolean>(compiled: CompiledField, unique: boolean | undefined): FieldSpec<V, R, D> {
    return { compiled, unique: unique === true } as FieldSpec<V, R, D>
}

function withDefault(compiled: CompiledField, options: FieldOptions<unknown> | undefined): CompiledField {
    if (options !== undefined && 'default' in options && options.default !== undefined) {
        compiled.default = options.default
    }
    return compiled
}

type ScalarType = 'text' | 'int' | 'real' | 'bool' | 'date'

function scalar<V, O extends FieldOptions<V>>(type: ScalarType, options: O | undefined): FieldSpec<V, IsRequired<O>, HasDefault<O>> {
    return spec(withDefault({ type, required: options?.required === true }, options), options?.unique)
}

export function text<O extends FieldOptions<string> = {}>(options?: O): FieldSpec<string, IsRequired<O>, HasDefault<O>> {
    return scalar('text', options)
}
export function int<O extends FieldOptions<number> = {}>(options?: O): FieldSpec<number, IsRequired<O>, HasDefault<O>> {
    return scalar('int', options)
}
export function real<O extends FieldOptions<number> = {}>(options?: O): FieldSpec<number, IsRequired<O>, HasDefault<O>> {
    return scalar('real', options)
}
export function bool<O extends FieldOptions<boolean> = {}>(options?: O): FieldSpec<boolean, IsRequired<O>, HasDefault<O>> {
    return scalar('bool', options)
}
/** Milliseconds since 1970 UTC. */
export function date<O extends FieldOptions<number> = {}>(options?: O): FieldSpec<number, IsRequired<O>, HasDefault<O>> {
    return scalar('date', options)
}

export function enumOf<const V extends string, O extends FieldOptions<NoInfer<V>> = {}>(
    values: readonly V[],
    options?: O
): FieldSpec<V, IsRequired<O>, HasDefault<O>> {
    const compiled: CompiledField = { type: 'enum', values: [...values], required: options?.required === true }
    return spec(withDefault(compiled, options), options?.unique)
}

/** Any JSON value, typed as `T`. */
export function json<T = unknown>(options: FieldOptions<T> & { required: true; default: T }): FieldSpec<T, true, true>
export function json<T = unknown>(options: FieldOptions<T> & { required: true }): FieldSpec<T, true, false>
export function json<T = unknown>(options: FieldOptions<T> & { default: T }): FieldSpec<T, false, true>
export function json<T = unknown>(options?: FieldOptions<T>): FieldSpec<T, false, false>
export function json(options?: FieldOptions<unknown>): AnySpec {
    return spec(withDefault({ type: 'json', required: options?.required === true }, options), options?.unique)
}

export function relation<O extends FieldOptions<string> & { onDelete?: OnDelete } = {}>(
    target: string,
    options?: O
): FieldSpec<string, IsRequired<O>, HasDefault<O>> {
    const compiled: CompiledField = {
        type: 'relation',
        target,
        onDelete: options?.onDelete ?? 'restrict',
        required: options?.required === true,
    }
    return spec(withDefault(compiled, options), options?.unique)
}

// ---- Collections ----

declare const fieldsType: unique symbol

export interface IndexDefinition {
    fields: string[]
    unique?: boolean
}

type RowProxy<F extends FieldMap> = { readonly [K in keyof F | 'id']: FieldRef }
type Rule<F extends FieldMap> = (row: RowProxy<F>) => Expr

export interface CollectionOptions<F extends FieldMap> {
    fields: F
    indexes?: IndexDefinition[]
    rules?: { read?: Rule<F>; create?: Rule<F>; update?: Rule<F>; delete?: Rule<F> }
}

/** A collection as written in `schema.ts`; `defineSchema` compiles it under its name. */
export interface CollectionDefinition<F extends FieldMap = FieldMap> {
    readonly compile: (name: string) => CompiledCollection
    readonly [fieldsType]: F
}

export type SchemaDefinition = Record<string, CollectionDefinition>

/** A collection in the result of `defineSchema`: its name and compiled definition, and its row type for the type system. */
export interface CollectionHandle<F extends FieldMap = FieldMap> {
    readonly name: string
    readonly compiled: CompiledCollection
    readonly [fieldsType]: F
}

const RULE_NAMES = ['read', 'create', 'update', 'delete'] as const

function compileRule(collectionName: string, rule: string, fn: Rule<FieldMap> | undefined, fieldNames: ReadonlySet<string>): Expr | null {
    if (fn === undefined) {
        return null
    }
    const row = new Proxy(
        {},
        {
            get(_target, property) {
                if (typeof property === 'symbol') {
                    return undefined
                }
                if (property === 'then' || property === 'toJSON') {
                    return undefined
                }
                if (!fieldNames.has(property)) {
                    throw new Error(
                        `collection "${collectionName}": the ${rule} rule reads the field "${property}", which the collection does not have (fields: ${[...fieldNames].join(', ')})`
                    )
                }
                return fieldRef(property)
            },
        }
    )
    const result: unknown = fn(row as RowProxy<FieldMap>)
    if (typeof result !== 'object' || result === null || !madeExpressions.has(result)) {
        throw new Error(`collection "${collectionName}": the rule ${collectionName}.${rule} must return an expression made by eq, ne, lt, lte, gt, gte, and, or or not`)
    }
    return result as Expr
}

export function collection<F extends FieldMap>(options: CollectionOptions<F>): CollectionDefinition<F> {
    const compile = (name: string): CompiledCollection => {
        const fields: Record<string, CompiledField> = {}
        const indexes: CompiledIndex[] = (options.indexes ?? []).map((index) => ({ fields: [...index.fields], unique: index.unique === true }))
        for (const [fieldName, field] of Object.entries(options.fields)) {
            refuseUncarriable(`collection "${name}": the field name`, fieldName)
            fields[fieldName] = field.compiled
            if (field.unique) {
                indexes.push({ fields: [fieldName], unique: true })
            }
        }
        const fieldNames = new Set(['id', ...Object.keys(options.fields)])
        const rules = options.rules as Partial<Record<(typeof RULE_NAMES)[number], Rule<FieldMap>>> | undefined
        return {
            fields,
            indexes,
            rules: {
                read: compileRule(name, 'read', rules?.read, fieldNames),
                create: compileRule(name, 'create', rules?.create, fieldNames),
                update: compileRule(name, 'update', rules?.update, fieldNames),
                delete: compileRule(name, 'delete', rules?.delete, fieldNames),
            },
        }
    }
    return { compile } as CollectionDefinition<F>
}

// ---- Row types ----

type Simplify<T> = { [K in keyof T]: T[K] } & {}

type FieldValue<S> = S extends FieldSpec<infer V, infer R, infer D> ? (R extends true ? V : D extends true ? V : V | null) : never

type RequiredOnInsert<F extends FieldMap> = {
    [K in keyof F]: F[K] extends FieldSpec<unknown, true, false> ? K : never
}[keyof F]

type FieldsOf<C> = C extends { readonly [fieldsType]: infer F extends FieldMap } ? F : never

/** The row of a collection: `id`, and each field. A field with `required: true` or with a `default` is not null. */
export type InferRow<C extends { readonly [fieldsType]: FieldMap }> = Simplify<
    { id: string } & { [K in keyof FieldsOf<C>]: FieldValue<FieldsOf<C>[K]> }
>

/** The row of an insert: a field with a default, and a field that is not required, can be left out. `id` is required. */
export type InferInsert<C extends { readonly [fieldsType]: FieldMap }> = Simplify<
    { id: string } & { [K in RequiredOnInsert<FieldsOf<C>>]: FieldValue<FieldsOf<C>[K]> } & {
        [K in Exclude<keyof FieldsOf<C>, RequiredOnInsert<FieldsOf<C>>>]?: FieldValue<FieldsOf<C>[K]>
    }
>

// ---- defineSchema ----

type Handles<S extends SchemaDefinition> = {
    readonly [K in keyof S & string]: S[K] extends CollectionDefinition<infer F> ? CollectionHandle<F> : never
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
    const compiled: CompiledSchema = { formatVersion: 1, collections: {} }
    const handles: Record<string, CollectionHandle> = {}
    for (const [name, definition] of Object.entries(definitions)) {
        refuseUncarriable('collection name', name)
        if (RESERVED.includes(name)) {
            throw new Error(`collection name "${name}" is reserved: it is a property of the result of defineSchema`)
        }
        const collectionCompiled = definition.compile(name)
        compiled.collections[name] = collectionCompiled
        handles[name] = { name, compiled: collectionCompiled } as CollectionHandle
    }
    const schema = Object.assign({ compiled, collections: handles }, handles)
    madeSchemas.add(schema)
    return schema as unknown as Schema<S>
}

export type { Expr } from './protocol.ts'
