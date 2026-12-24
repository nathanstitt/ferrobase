// The implementation of the filter module: the builder functions of a filter and of a rule (`eq`, `ne`, `lt`, `lte`,
// `gt`, `gte`, `and`, `or`, `not`, `isNull`, `inList`), their brand sets, the field references of server code
// (`fieldRefs`), and the writer of the public filter JSON (spec section 5 of the 2b revised spec):
// `{"owner": {"_eq": {"_user": "id"}}}`.
//
// This file is internal: the package exports only filter.ts, which exports again the public names of this file. The
// schema module and wire.ts import the internal helpers (marked `@internal`) from here. So a schema file (through
// `@ferrobase/client/schema`), client code and server code (through `@ferrobase/client/filter`) use one instance of
// this module, with one brand set. The schema is compiled in QuickJS and the server bundle runs there, so this module is
// pure ES2023 and imports nothing: no Node API, no clock, no random source, and no other module of the client (the
// server bundle must not hold the schema module, spec section 6.10).
//
// The brand is not a security check. It finds a mistake early: an object that a builder function did not make. Server
// code is trusted (spec section 15.1), and the server checks each filter against the schema, as it checks the `where` of
// a `sub`.
//
// The JSON writer gives the text of the Rust writer (`crates/ferrobase-data/src/wire.rs`, `write_condition`) for each
// tree, also its errors. An error message of the writer never holds a literal of the tree. The result is JSON by
// construction, on every path:
// - Each list of the tree is read through `listOf`, which gives a dense copy: a hole is `undefined`, and
//   `undefined` is not a node or a literal, so it is refused. (`.map` keeps a hole, and JSON.stringify
//   writes a hole as `null`: a hole in an `_in` list would add "or null" to a rule.)
// - Each value put in the result is text checked by `typeof`, a boolean of `_is_null`, a literal that
//   `isLiteral` accepts (text, a boolean, a finite number or null), or a plain object or array that this
//   module builds from those. Keys are operators of this module or names that match FIELD_NAME, so no key
//   is `__proto__`.
// - A null literal is never written. The node `isNull` is `_is_null: true`, and `not` of it `_is_null: false`. A null
//   beside a comparison operator, in an `_in` list or in a pair of `_on` has no JSON form, and the server refuses each
//   (null spec, section 3.4). A filter of an aggregate folds a null before it is written (section 7.1); `defineSchema`
//   refuses a null in a rule (section 7.2); `toFilterJson` refuses it with the hint of section 3.4.

/** A literal of a tree. The same type as `Scalar` of protocol.ts; this module imports nothing. */
type Literal = string | number | boolean | null

/**
 * The client's tree of a rule: the shared `Expr` (`in` included), and `exists` with the operand `{ other }` of
 * its pairs. A field rule never has `exists`. `auditTarget` is the read rule of the built-in collection `audit` only. The
 * compiled schema holds its JSON form (`ruleToWire`, wire.ts).
 */
export type RuleTree =
    | { field: string }
    | { user: string }
    | { session: SessionKey }
    | { value: Literal }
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
    | { exists: { collection: string; where: [RuleTree, RuleTree][]; through?: ThroughTree } }
    | { auditTarget: Record<string, never> }

/**
 * The join step of an `exists` (ruling 49 of plan mail-2): the pairs of the join collection `collection`. The first part
 * of a pair is `{ other }`, a field of the join collection. The second part is an operand of a pair of `exists`, or
 * `{ other }`, a field of the collection of the `exists`.
 */
export type ThroughTree = { collection: string; where: [RuleTree, RuleTree][] }

/**
 * What a rule or a filter can do with a field, by its type: `ordered` fields (text, int, real, date, id) take every
 * operator; `equality` fields (bool, enum, relation) take `eq`, `ne` and `inList` only; a `json` field takes none.
 */
export type FieldKind = 'ordered' | 'equality' | 'json'

declare const refKind: unique symbol
declare const refValue: unique symbol
declare const refAddress: unique symbol
declare const filterMark: unique symbol

/**
 * A field of the row in a rule or a filter. `K`, `V` and `A` are for the type system only: `K` keeps a field from an
 * operator that its type does not allow, `V` (the value type) types the other side of a comparison and the list of
 * `inList`, and `A` is the address of the collection of a field reference of server code (`string` in a rule).
 */
export type FieldRef<K extends FieldKind = FieldKind, V = unknown, A extends string = string> = {
    readonly field: string
    readonly [refKind]?: K
    readonly [refValue]?: V
    readonly [refAddress]?: A
}
/** A field of the other collection, in the condition of `exists`. */
export type OtherRef<K extends FieldKind = FieldKind> = { readonly other: string; readonly [refKind]?: K }
export type UserRef = { readonly user: string }

/** The keys of the session values of a rule (spec 1c, section 22a). */
export type SessionKey = 'mfa' | 'kind' | 'package' | 'reason'
/**
 * The kinds of a session, as `session.kind` gives them. `package` is a session that a package started. `server` is
 * server code that acts as a user.
 */
export type SessionKindName = 'user' | 'api_token' | 'impersonation' | 'package' | 'server'
/** A value of the session in a rule. `V` (the value type) is for the type system only. */
export type SessionRef<V = unknown> = { readonly session: SessionKey; readonly [refValue]?: V }

/** An operand of `eq` and `ne`: any field but a json field. */
export type Operand = Literal | FieldRef<'ordered' | 'equality'> | UserRef | OtherRef<'ordered' | 'equality'>
/** An operand of `lt`, `lte`, `gt` and `gte`: no null literal, and only a field whose type has an order. */
export type OrderedOperand = string | number | boolean | FieldRef<'ordered'> | UserRef

/**
 * The result of a builder function. `A` is the collection of its field references; a rule has `string`. The mark is
 * declared only (no property at run time) and required: a field reference, a hand-written node of the tree or any
 * other object that has no mark is not a `Filter`.
 */
export type Filter<A extends string = string> = RuleTree & { readonly [filterMark]: A }

declare const sessionMark: unique symbol
/**
 * An expression that reads no session value: a rule and a filter take it. A `SessionExpr` is not assignable to it
 * (review 30 of 1c, item 3), so a widening cannot lose the session mark.
 */
export type RuleExpr = RuleTree & { readonly [sessionMark]?: never }
/**
 * The result of a builder function that reads a session value (`session.mfa`, `session.kind`, `session.package`,
 * `session.reason`; spec 1c, section 22a). A rule can hold it; a filter cannot (the server refuses it), so it has no
 * filter mark, and it is not a `FilterExpr`. The mark is a type only: the JSON is the same.
 */
export type SessionExpr = RuleTree & { readonly [sessionMark]: true }
/** What a rule takes: an expression with or without a session value. */
export type AnyRuleExpr = RuleExpr | SessionExpr
/** An expression that reads no session value: what the `where` of a filter of the client returns. */
export type FilterExpr = RuleExpr
/** `SessionExpr` when one of the parts `T` reads a session value, else `RuleExpr`. */
type Marked<T> = [Extract<T, { readonly [sessionMark]: true }>] extends [never] ? RuleExpr : SessionExpr
/** What a session value can be compared with, apart from a literal of its own type. */
type SessionPeer = FieldRef<'ordered' | 'equality'> | UserRef | SessionRef

declare const conditionBrand: unique symbol

/**
 * A condition in its JSON form (spec section 5). The brand is a type only (no property at run time): only the writer of
 * this module makes a `Condition`, so a tree or a hand-written object cannot be sent as one by mistake.
 */
export type Condition = Json & { readonly [conditionBrand]: true }

/** A condition of the JSON form while this module builds it, before the brand. */
type Json = { readonly [key: string]: unknown }

// ---- The brands ----

// A field reference, the user marker and an expression are valid only when this module made them.
// A WeakSet is the brand: it needs no property on the object, so the JSON stays the same, and a hand-written
// `{ field: 'x' }` is refused. (A WeakSet is pure and exists in QuickJS.) The sets are module-level: the schema module
// and server code get one instance of this module, so a reference of one is valid in the other.
const madeOperands = new WeakSet<object>()
const madeExpressions = new WeakSet<object>()
// The collection address of each field reference that `fieldRefs` made.
const operandAddresses = new WeakMap<object, string>()

/** The rule whose function runs now, so that `inList` and `exists` can name it in an error. */
let running: { collection: string; rule: string } | undefined

/**
 * The prefix of an error of a builder function: the rule that runs now, if any, and the function.
 * @internal For the schema module.
 */
export function inRule(helper: string): string {
    return running === undefined ? `${helper}: ` : `collection "${running.collection}": the ${running.rule} rule: ${helper}: `
}

/**
 * Runs the function of one rule, so that the errors of the builder functions in it name the rule.
 * @internal For the schema module.
 */
export function runRule<T>(collection: string, rule: string, run: () => T): T {
    const previous = running
    running = { collection, rule }
    try {
        return run()
    } finally {
        running = previous
    }
}

/**
 * Freezes `value` and brands it as an operand of this module.
 * @internal For the schema module (`user`, `exists`, the row).
 */
export function madeOperand<T extends object>(value: T): T {
    madeOperands.add(Object.freeze(value))
    return value
}

/** The key of the JSON writer of a filter: `db.find` of `ferrobase:server` reads it. */
const FILTER_WRITER = Symbol.for('ferrobase.filter')

/**
 * Brands `expr` as an expression of this module. The cast gives it the filter mark, which exists only as a type.
 * @internal For the builder functions and the schema module (`exists`).
 */
export function made<A extends string = string>(expr: RuleTree): Filter<A> {
    madeExpressions.add(expr)
    // The module `ferrobase:server` cannot import this module, so a filter carries its JSON writer (Task 13): a
    // non-enumerable, frozen method under a registered symbol, which `db.find` calls.
    Object.defineProperty(expr, FILTER_WRITER, {
        value: Object.freeze(() => ({ json: toFilterJson(expr as Filter), address: filterAddress(expr as Filter) })),
        enumerable: false,
        writable: false,
        configurable: false,
    })
    return expr as Filter<A>
}

/**
 * True when this module made `value` as an expression.
 * @internal For the schema module.
 */
export function isMadeExpression(value: unknown): value is RuleTree {
    return typeof value === 'object' && value !== null && madeExpressions.has(value)
}

/** True when `value` is the result of a builder function of this module. */
export function isFilter(value: unknown): value is Filter {
    return isMadeExpression(value)
}

/**
 * A value for an error message. It never holds the text of a value.
 * @internal For the schema module.
 */
export function describeValue(value: unknown): string {
    return typeof value === 'object' && value !== null ? 'an object that this module did not make' : typeof value === 'number' ? String(value) : typeof value
}

function isLiteral(value: unknown): value is Literal {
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

/**
 * The names of the builder functions, for error messages.
 * @internal For the schema module.
 */
export const HELPERS = 'eq, ne, lt, lte, gt, gte, inList, isNull, exists, and, or or not'

function operand(helper: string, value: Operand | OrderedOperand | SessionRef): RuleTree {
    if (isLiteral(value)) {
        return { value }
    }
    if (typeof value === 'object' && madeOperands.has(value)) {
        return value
    }
    throw new Error(
        `${helper}: an operand must be a string, a finite number, a boolean, null, a field of the row, user.id, user.role, session.mfa, session.kind, session.package or session.reason; got ${describeValue(value)}`
    )
}

function expression(helper: string, value: RuleTree): RuleTree {
    if (!isMadeExpression(value)) {
        throw new Error(`${helper}: an argument must be an expression made by ${HELPERS}`)
    }
    return value
}

/**
 * The two operands of a comparison. Two literals and a null literal are allowed here: a filter of an aggregate folds
 * them (fold.ts), a rule refuses them in `finishRule` of the schema module, and `toFilterJson` refuses a null literal.
 */
function sides(helper: string, a: Operand | OrderedOperand | SessionRef, b: Operand | OrderedOperand | SessionRef): [RuleTree, RuleTree] {
    return [operand(helper, a), operand(helper, b)]
}

// ---- The builder functions ----
//
// Each comparison has two forms. The typed form takes a field reference of the value type `V` on the left, and on the
// right a `V` that is not null or a field reference of the same `V` and collection: its result is a `Filter<A>`. The
// form of a rule takes any operand (a literal, a field, `user.id`, a field of the other collection of `exists`) and
// gives a `Filter` (of `string`), which a `where` of server code does not take.

// A session value (`session.mfa`, `session.kind`, `session.package`, `session.reason`, spec 1c section 22a) is for a
// rule only: `eq`, `ne`, `inList` and `isNull` take it and give a `SessionExpr`, which a rule takes and a filter does
// not. A null literal is a type error, as it is for a field: `isNull` tests for null. The form of a rule stays last,
// so `ReturnType<typeof eq>` is `Filter`.

export function eq<V, A extends string>(a: FieldRef<'ordered' | 'equality', V, A>, b: NoInfer<NonNullable<V>> | FieldRef<'ordered' | 'equality', NoInfer<V>, NoInfer<A>>): Filter<A>
export function eq<V>(a: SessionRef<V>, b: NoInfer<NonNullable<V>> | SessionPeer): SessionExpr
export function eq<V>(a: NoInfer<NonNullable<V>> | SessionPeer, b: SessionRef<V>): SessionExpr
export function eq(a: Operand, b: Operand): Filter
export function eq(a: Operand | SessionRef, b: Operand | SessionRef): RuleTree {
    return made({ eq: sides('eq', a, b) })
}
export function ne<V, A extends string>(a: FieldRef<'ordered' | 'equality', V, A>, b: NoInfer<NonNullable<V>> | FieldRef<'ordered' | 'equality', NoInfer<V>, NoInfer<A>>): Filter<A>
export function ne<V>(a: SessionRef<V>, b: NoInfer<NonNullable<V>> | SessionPeer): SessionExpr
export function ne<V>(a: NoInfer<NonNullable<V>> | SessionPeer, b: SessionRef<V>): SessionExpr
export function ne(a: Operand, b: Operand): Filter
export function ne(a: Operand | SessionRef, b: Operand | SessionRef): RuleTree {
    return made({ ne: sides('ne', a, b) })
}
export function lt<V, A extends string>(a: FieldRef<'ordered', V, A>, b: NoInfer<NonNullable<V>> | FieldRef<'ordered', NoInfer<V>, NoInfer<A>>): Filter<A>
export function lt(a: OrderedOperand, b: OrderedOperand): Filter
export function lt(a: OrderedOperand, b: OrderedOperand): Filter {
    return made({ lt: sides('lt', a, b) })
}
export function lte<V, A extends string>(a: FieldRef<'ordered', V, A>, b: NoInfer<NonNullable<V>> | FieldRef<'ordered', NoInfer<V>, NoInfer<A>>): Filter<A>
export function lte(a: OrderedOperand, b: OrderedOperand): Filter
export function lte(a: OrderedOperand, b: OrderedOperand): Filter {
    return made({ lte: sides('lte', a, b) })
}
export function gt<V, A extends string>(a: FieldRef<'ordered', V, A>, b: NoInfer<NonNullable<V>> | FieldRef<'ordered', NoInfer<V>, NoInfer<A>>): Filter<A>
export function gt(a: OrderedOperand, b: OrderedOperand): Filter
export function gt(a: OrderedOperand, b: OrderedOperand): Filter {
    return made({ gt: sides('gt', a, b) })
}
export function gte<V, A extends string>(a: FieldRef<'ordered', V, A>, b: NoInfer<NonNullable<V>> | FieldRef<'ordered', NoInfer<V>, NoInfer<A>>): Filter<A>
export function gte(a: OrderedOperand, b: OrderedOperand): Filter
export function gte(a: OrderedOperand, b: OrderedOperand): Filter {
    return made({ gte: sides('gte', a, b) })
}
/** All of the expressions are true. An `and` of none is true. A `SessionExpr` when a part reads a session value. */
export function and<A extends string>(...exprs: Filter<A>[]): Filter<A>
export function and<T extends AnyRuleExpr[]>(...exprs: T): Marked<T[number]>
export function and(...exprs: RuleTree[]): RuleTree {
    return made({ and: exprs.map((expr) => expression('and', expr)) })
}
/** One of the expressions is true. An `or` of none is false. A `SessionExpr` when a part reads a session value. */
export function or<A extends string>(...exprs: Filter<A>[]): Filter<A>
export function or<T extends AnyRuleExpr[]>(...exprs: T): Marked<T[number]>
export function or(...exprs: RuleTree[]): RuleTree {
    return made({ or: exprs.map((expr) => expression('or', expr)) })
}
/** The negation. A `SessionExpr` when the part reads a session value. */
export function not<A extends string>(expr: Filter<A>): Filter<A>
export function not<T extends AnyRuleExpr>(expr: T): Marked<T>
export function not(expr: RuleTree): RuleTree {
    return made({ not: expression('not', expr) })
}

/** The most literals that one `inList` can have. */
const IN_LIST_LIMIT = 100

/**
 * The field equals one of the literals. An empty list is always false. The list cannot hold null: to test for null,
 * use `isNull(x)`. A rule with a null in the list is refused when the schema is compiled, and `toFilterJson` refuses it.
 *
 * The first argument is a field of the row, or in a rule a user value (`user.id`, `user.role`) or a session value
 * (`session.kind`, `session.mfa`): `inList(user.role, ['owner', 'admin'])`. A filter refuses a user value and a session
 * value.
 */
export function inList<V, A extends string>(field: FieldRef<'ordered' | 'equality', V, A>, values: readonly NoInfer<V>[]): Filter<A>
export function inList(field: UserRef, values: readonly string[]): Filter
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
export function isNull<A extends string>(x: FieldRef<'ordered' | 'equality', unknown, A>): Filter<A>
export function isNull(x: SessionRef): SessionExpr
export function isNull(x: Operand): Filter
export function isNull(x: Operand | SessionRef): RuleTree {
    return made({ isNull: operand('isNull', x) })
}

// ---- Field references of server code ----

/**
 * One frozen field reference for each name, as the row of a rule has them, with the collection address `address`.
 *
 * Only the generated module calls it: `ferrobase types` writes the calls in `packages/<p>/server/ferrobase-fields.ts`, from the
 * compiled schemas, and casts the result to `Fields<A>` of `ferrobase:server`. That type has the true kind and value
 * type of each field, from the schema files. App code does not call it.
 *
 * The kind here is `'ordered'` because this function does not know the schema: it gets only names. `'ordered'` is the
 * kind that each builder function takes, so the result compiles in each place (the generated module, a test) until the
 * cast gives the true kind. A wrong operator on a field is still refused: by the types of `Fields<A>`, and at run time
 * by the server, which checks each filter against the schema. A json field gets no reference: it takes no operator.
 */
export function fieldRefs<A extends string, const N extends readonly string[]>(address: A, names: N): { readonly [K in N[number]]: FieldRef<'ordered', unknown, A> } {
    if (typeof address !== 'string' || address === '') {
        throw new Error(`fieldRefs: the address must be the text of a collection address; got ${describeValue(address)}`)
    }
    if (!Array.isArray(names)) {
        throw new Error(`fieldRefs: the names must be an array of field names; got ${describeValue(names)}`)
    }
    const refs: Record<string, FieldRef> = {}
    for (const name of Array.from(names, (name: unknown) => name)) {
        if (typeof name !== 'string' || !FIELD_NAME.test(name)) {
            throw new Error(`fieldRefs: collection "${address}": a field name must match [a-z][a-z0-9_]*; got ${describeValue(name)}`)
        }
        if (Object.hasOwn(refs, name)) {
            throw new Error(`fieldRefs: collection "${address}": the field "${name}" is named twice`)
        }
        const ref = madeOperand({ field: name })
        operandAddresses.set(ref, address)
        refs[name] = ref
    }
    return Object.freeze(refs) as { readonly [K in N[number]]: FieldRef<'ordered', unknown, A> }
}

const NULL_HINT = 'use isNull(x), or not(isNull(x))'

/**
 * Checks that each node of `node` is a node of a filter of server code that this module made: a comparison of a field
 * with a literal or with a field, `inList`, `isNull`, `and`, `or` and `not`. Refuses a null literal, a user value, a
 * field of the other collection of `exists`, `exists`, and an object that this module did not make.
 */
function checkServerFilter(node: unknown): void {
    if (!isMadeExpression(node)) {
        throw new Error(`toFilterJson: the filter holds ${describeValue(node)}; build it with ${HELPERS.replace('exists, ', '')}`)
    }
    if ('and' in node || 'or' in node) {
        for (const item of Array.from('and' in node ? node.and : node.or)) {
            checkServerFilter(item)
        }
        return
    }
    if ('not' in node) {
        checkServerFilter(node.not)
        return
    }
    if ('exists' in node) {
        throw new Error('toFilterJson: the filter uses exists, which is for rules only')
    }
    if ('auditTarget' in node) {
        throw new Error('toFilterJson: the filter uses auditTarget, which is for the read rule of audit only')
    }
    if ('isNull' in node) {
        // The form of a rule takes a literal (`isNull('x')`, `isNull(null)`); `operand` makes a plain `{ value }` of it.
        const operand: unknown = node.isNull
        if (typeof operand === 'object' && operand !== null && 'value' in operand) {
            throw new Error(
                operand.value === null
                    ? `toFilterJson: isNull takes a field of the collection, not null; ${NULL_HINT}`
                    : 'toFilterJson: isNull takes a field of the collection, not a literal'
            )
        }
        checkServerOperand('isNull', operand)
        return
    }
    if ('in' in node) {
        const [field, list] = Array.from(node.in)
        checkServerOperand('inList', field)
        for (const item of Array.from(Array.isArray(list) ? list : [])) {
            if (typeof item === 'object' && item !== null && 'value' in item && item.value === null) {
                throw new Error(`toFilterJson: the list of inList holds null; ${NULL_HINT}`)
            }
        }
        return
    }
    const [operator, operands] = Object.entries(node)[0] ?? ['', []]
    for (const item of Array.isArray(operands) ? Array.from(operands) : []) {
        if (typeof item === 'object' && item !== null && 'value' in item) {
            if (item.value === null) {
                throw new Error(`toFilterJson: ${operator} compares with null; ${NULL_HINT}`)
            }
        } else {
            checkServerOperand(operator, item)
        }
    }
}

/** A field operand of a filter of server code: a field reference that this module made, not a user value. */
function checkServerOperand(helper: string, item: unknown): void {
    if (typeof item !== 'object' || item === null || !madeOperands.has(item)) {
        throw new Error(`toFilterJson: ${helper} has an operand that is ${describeValue(item)}`)
    }
    if ('user' in item) {
        throw new Error(`toFilterJson: ${helper} uses a value of the user, which is for rules only; give the value (user.id is a string in server code)`)
    }
    if ('session' in item) {
        throw new Error(`toFilterJson: ${helper} uses a value of the session, which is for rules only`)
    }
    if ('other' in item) {
        throw new Error(`toFilterJson: ${helper} uses a field of the other collection of an exists, which is for rules only`)
    }
}

/**
 * The public filter JSON of a filter of server code. Throws when the tree holds a null literal, a user value, or an
 * object that this module did not make.
 */
export function toFilterJson(filter: Filter): unknown {
    checkServerFilter(filter)
    try {
        return writeCondition(filter, false)
    } catch (error) {
        throw new Error(`toFilterJson: ${error instanceof Error ? error.message : String(error)}`)
    }
}

/** The address of the field references of `filter`; `undefined` when it has none; throws when it has two. */
export function filterAddress(filter: Filter): string | undefined {
    if (!isMadeExpression(filter)) {
        throw new Error(`filterAddress: the filter is ${describeValue(filter)}`)
    }
    const found = new Set<string>()
    const walk = (node: unknown): void => {
        if (typeof node !== 'object' || node === null) {
            return
        }
        const address = operandAddresses.get(node)
        if (address !== undefined) {
            found.add(address)
            return
        }
        for (const value of Object.values(node)) {
            if (Array.isArray(value)) {
                Array.from(value).forEach(walk)
            } else {
                walk(value)
            }
        }
    }
    walk(filter)
    const [first, second] = found
    if (second !== undefined) {
        throw new Error(`filterAddress: the filter has field references of two collections, "${first}" and "${second}"; a filter reads one collection`)
    }
    return first
}

// ---- The writer of the JSON form ----

const NOT_VALID = 'the tree is not valid'
const TWO_LITERALS = 'a comparison of two literals has no JSON form'
const NULL_COMPARISON = 'a comparison with null has no JSON form'
const NULL_LIST = 'a list with null has no JSON form'
const NULL_PAIR = 'a pair of exists with null has no JSON form'

const FIELD_NAME = /^[a-z][a-z0-9_]*$/
const USER_KEYS: readonly string[] = ['id', 'role']
const SESSION_KEYS: readonly string[] = ['mfa', 'kind', 'package', 'reason']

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
    | { kind: 'value'; literal: Literal }

/** The rank of an operand for the left side of a comparison: a field, then a user value, then a session value, then a literal. */
const LEFT_RANK: Readonly<Record<Side['kind'], number>> = { field: 0, user: 1, session: 2, value: 3 }

/** The most parts of one `_and` or `_or`, literals of one `_in`, and pairs of one `_exists` (`MAX_NODES`, `MAX_LITERALS`, `MAX_PAIRS` of the server). */
const MAX_NODES = 256
const MAX_LITERALS = 100
const MAX_PAIRS = 8

/**
 * The JSON form of a tree, with no check of its brands: for the modules of the client (wire.ts), which write their own
 * trees. `rule` permits `exists`. Throws an Error for a tree that has no JSON form. Server code uses `toFilterJson`.
 * @internal For wire.ts.
 */
export function writeCondition(tree: unknown, rule: boolean): Condition {
    return writeNode(tree, rule) as Condition
}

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

function writeNode(node: unknown, rule: boolean): Json {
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
        case 'auditTarget':
            if (rule) {
                return { _auditTarget: {} }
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
    const parts = listOf(body, MAX_NODES, `an ${operator} takes at most ${MAX_NODES} parts`).map((part) => writeNode(part, rule))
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
    return { _not: writeNode(body, rule) }
}

/** `_is_null` of a field, a user value or (in a rule) a session value; a literal or a condition as its operand has no JSON form. */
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
    // A user or a session value in a list is for a rule (the core's manager roles); a filter refuses a user value before
    // this (`toFilterJson`, `compileFilter`), and `sideOf` refuses a session value in a filter.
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
    return entry(left, written, sideJson(right))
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
function sideJson(side: Side): unknown {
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
 * session, or a literal that JSON can carry. A filter and a pair of `_exists` have no session value (the server refuses
 * it).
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

/**
 * `{"_exists": {"_collection": name, "_on": {other field: operand}}}`, the pairs in the order of the rule, and with a
 * join step `"_through": {"_collection": name, "_on": {join field: {"_other": other field} | operand}}`.
 */
function writeExists(body: unknown): Json {
    const { collection, where, through } = existsParts(body)
    const on = writePairs(where, 'an exists', 'other collection', false)
    if (through === undefined) {
        return { _exists: { _collection: collection, _on: on } }
    }
    const step = existsParts(through, false)
    const stepOn = writePairs(step.where, 'a join step of an exists', 'join collection', true)
    if (!Object.values(stepOn).some((value) => typeof value === 'object' && value !== null && '_other' in value)) {
        throw new Error(NO_OTHER_PAIR)
    }
    return { _exists: { _collection: collection, _on: on, _through: { _collection: step.collection, _on: stepOn } } }
}

const NO_OTHER_PAIR = 'a join step of an exists needs a pair with a field of the other collection'

/**
 * The `_on` object of `where`: each pair is `{ other }` first. `other` permits `{ other }` as the second part (a pair of a
 * join step), written `{"_other": name}`.
 */
function writePairs(where: unknown[], owner: string, collection: string, other: boolean): Record<string, unknown> {
    const on: Record<string, unknown> = {}
    for (const item of where) {
        const pair = twoOf(item)
        const name = otherName(pair[0])
        if (Object.hasOwn(on, name)) {
            throw new Error(`${owner} names the field "${name}" of the ${collection} twice`)
        }
        const [key] = nodeOf(pair[1])
        if (other && key === 'other') {
            on[name] = { _other: otherName(pair[1]) }
            continue
        }
        const side = sideOf(pair[1], false)
        if (side.kind === 'value' && side.literal === null) {
            throw new Error(NULL_PAIR)
        }
        on[name] = sideJson(side)
    }
    return on
}

/**
 * The body of `exists`: an object with `collection` (text, not empty) and `where` (1 to 8 pairs), and, when `step` is
 * true, an optional `through` (the body of the join step, which has no `through`).
 */
function existsParts(body: unknown, step = true): { collection: string; where: unknown[]; through: unknown } {
    if (typeof body !== 'object' || body === null || Array.isArray(body)) {
        throw new Error(NOT_VALID)
    }
    const keys = Object.keys(body)
    const allowed = step ? ['collection', 'where', 'through'] : ['collection', 'where']
    if (!keys.includes('collection') || !keys.includes('where') || keys.some((key) => !allowed.includes(key))) {
        throw new Error(NOT_VALID)
    }
    const { collection, where: list, through } = body as Record<string, unknown>
    if (typeof collection !== 'string' || collection === '') {
        throw new Error(NOT_VALID)
    }
    const pairs = step ? `an exists takes 1 to ${MAX_PAIRS} pairs` : `a join step of an exists takes 1 to ${MAX_PAIRS} pairs`
    const where = listOf(list, MAX_PAIRS, pairs)
    if (where.length < 1) {
        throw new Error(pairs)
    }
    return { collection, where, through }
}

/** The first part of a pair: `{ other }` with a field name. */
function otherName(node: unknown): string {
    const [key, body] = nodeOf(node)
    if (key !== 'other' || typeof body !== 'string' || !FIELD_NAME.test(body)) {
        throw new Error(NOT_VALID)
    }
    return body
}
