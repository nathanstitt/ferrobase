// The declarations of `ferrobase:server`, the module of server code (spec section 6). The server supplies the module
// at run time; it does not exist on disk. Each package gets these declarations through its generated
// `packages/<p>/server/ferrobase-env.d.ts`, which references `@ferrobase/client/server` and fills `Schemas` with the schemas
// that the package can address: its own, core's, and those of its required peers and installed optional peers.
//
// The routes use the classes `Request` and `Response`, which this file does not declare: they come from the TypeScript
// library of the app (`"lib": ["DOM"]`). An app with no DOM library declares both classes itself.
//
// The builder functions of a filter are not in this module: they come from `@ferrobase/client/filter`, and the field
// references of each collection come from the generated `packages/<p>/server/ferrobase-fields.ts` (spec section 6.10).
//
// Packages trust each other (spec section 16.1): the packages of one app run in one runtime, and the globals are shared.
// A package that replaces a built-in can reach the functions of another package. The boundaries between packages (no
// import of a file of another package, one instance of this module for each package) stop mistakes and are not a
// sandbox. Install only packages that you trust.

declare module 'ferrobase:server' {
    import type { EventFilter, EventPage } from '@ferrobase/client/auth/events'
    import type { BuildIdentity } from '@ferrobase/client/build-identity'
    import type { FieldRef, Filter } from '@ferrobase/client/filter'
    import type { RpcFunction } from '@ferrobase/client/rpc'
    import type { CollectionHandle, ferrobaseSchema, FieldsOf, InferInsert, InferRow, KindOf, ValueOf } from '@ferrobase/client/schema'

    /**
     * The schemas that the package can address, by package name: `notes: typeof notes` for `packages/notes/schema.ts`. It
     * is empty here; the generated declaration file `packages/<p>/server/ferrobase-env.d.ts` fills it.
     */
    export interface Schemas {}

    /**
     * The handle of `users` with the extra fields of the app's `users.ts`: `users: (typeof appUsers)['users']`. It is
     * empty here, and for an app with no `users.ts`; the generated `ferrobase-env.d.ts` of each package fills it.
     */
    export interface AppUsers {}

    type FerrobaseHandles = Omit<(typeof ferrobaseSchema)['collections'], keyof AppUsers> & AppUsers
    type CollectionsOf<S> = S extends { readonly collections: infer C } ? C : never
    type PackageAddress = { [P in keyof Schemas & string]: `${P}/${keyof CollectionsOf<Schemas[P]> & string}` }[keyof Schemas & string]

    /** The address of each collection of the app: `<package>/<collection>`, and the name of each core collection (`users`). */
    export type Address = PackageAddress | (keyof FerrobaseHandles & string)

    type HandleOf<A extends string> = A extends `${infer P}/${infer N}`
        ? P extends keyof Schemas
            ? N extends keyof CollectionsOf<Schemas[P]>
                ? CollectionsOf<Schemas[P]>[N]
                : never
            : never
        : A extends keyof FerrobaseHandles
          ? FerrobaseHandles[A]
          : never
    type Handle<A extends Address> = Extract<HandleOf<A>, CollectionHandle>
    type Specs<A extends Address> = FieldsOf<Handle<A>>
    type IsJson<S> = KindOf<S> extends 'json' ? true : false

    /**
     * The record of a collection, as the database returns it: `id`, each field, and the read-only `_version`. A record of
     * `db.find` with `expand` also has `expand`: the related records that the reader may see, by the last segment of each
     * path. A forward relation gives the record (the key is missing when the link is null or its target is hidden); a back
     * relation (`comments_via_note`) gives the list of all readable children, empty for none. For a user's read, a path to
     * a collection whose read rule has `exists` gives no key. A related record has its own `expand` for the paths below
     * it. A key is never missing because the related rows were too large or too many: the find throws `result_too_large`,
     * or `too_many_rows` for more than 1,000 readable children of one record.
     */
    export type Rec<A extends Address> = InferRow<Handle<A>> & { readonly _version: number; readonly expand?: Record<string, unknown> }

    /** A record to create: a field with a default, and a field that is not required, can be left out; `id` too. */
    export type New<A extends Address> = Omit<InferInsert<Handle<A>>, 'id'> & { id?: string }

    /** The field references of a collection: `id` and each field that is not json, with its kind and value type. */
    export type Fields<A extends Address> = { readonly id: FieldRef<'ordered', string, A> } & {
        readonly [K in keyof Specs<A> & string as IsJson<Specs<A>[K]> extends true ? never : K]: FieldRef<KindOf<Specs<A>[K]>, ValueOf<Specs<A>[K]>, A>
    }

    /** The names of the fields of a collection that a filter and an order can name: `id` and each field that is not json. */
    type FieldName<A extends Address> = 'id' | { [K in keyof Specs<A> & string]: IsJson<Specs<A>[K]> extends true ? never : K }[keyof Specs<A> & string]
    type FieldValue<A extends Address, K> = K extends 'id' ? string : K extends keyof Specs<A> ? ValueOf<Specs<A>[K]> : never
    type IsOrdered<A extends Address, K> = K extends 'id' ? true : K extends keyof Specs<A> ? (KindOf<Specs<A>[K]> extends 'ordered' ? true : false) : false

    type FieldOperand<A extends Address> = { readonly _field: FieldName<A> }
    type EqualityOperators<A extends Address, V> = {
        readonly _eq?: V | FieldOperand<A>
        readonly _neq?: V | FieldOperand<A>
        readonly _in?: readonly V[]
        readonly _nin?: readonly V[]
        readonly _is_null?: boolean
    }
    type OrderingOperators<A extends Address, V> = {
        readonly _lt?: V | FieldOperand<A>
        readonly _lte?: V | FieldOperand<A>
        readonly _gt?: V | FieldOperand<A>
        readonly _gte?: V | FieldOperand<A>
    }
    type Operators<A extends Address, K> = IsOrdered<A, K> extends true
        ? EqualityOperators<A, FieldValue<A, K>> & OrderingOperators<A, FieldValue<A, K>>
        : EqualityOperators<A, FieldValue<A, K>>

    /** The filter JSON of a collection (2b revised spec, section 5), with its field names and value types. */
    type FilterJson<A extends Address> = { readonly [K in FieldName<A>]?: Operators<A, K> } & {
        readonly _and?: readonly FilterJson<A>[]
        readonly _or?: readonly FilterJson<A>[]
        readonly _not?: FilterJson<A>
    }

    /** A filter of a collection: the result of the builder functions on its field references, or its filter JSON. */
    export type Where<A extends Address> = Filter<A> | FilterJson<A>

    type OrderTerm<A extends Address> = { readonly field: FieldName<A>; readonly direction: 'asc' | 'desc'; readonly nulls?: 'first' | 'last' }

    /** The order of a read: 1 to 3 terms, as in a `sub`. */
    export type OrderBy<A extends Address> = readonly [OrderTerm<A>] | readonly [OrderTerm<A>, OrderTerm<A>] | readonly [OrderTerm<A>, OrderTerm<A>, OrderTerm<A>]

    export type Operation = 'create' | 'update' | 'delete'

    /** A user that server code acts as (`db.as`, `can`): the user of a context (`ctx.user`), or a record of `users`. */
    export interface User {
        readonly id: string
        readonly role: string
    }

    /**
     * The user of a context (`ctx.user`): the id, the role and the session values (`session.kind`, `session.mfa`; 1c spec
     * section 22a), with the package and the reason of a session of the kind `package` (null for each other kind). It
     * never holds a credential, a token or a secret. Server code that acts as a user (`db.as`) is a session of the kind
     * `server` with no second factor, whatever `session` it is given.
     */
    export interface Caller extends User {
        readonly session: {
            readonly kind: 'user' | 'api_token' | 'impersonation' | 'package' | 'server'
            readonly mfa: boolean
            readonly package: string | null
            readonly reason: string | null
        }
    }

    /**
     * `ctx.session` of a route and of a function of `rpc.define`: the kind of the caller's session, and the package that
     * started a session of the kind `package` and its reason (null for each other kind). Frozen.
     */
    export interface CallSession {
        readonly kind: 'user' | 'api_token' | 'impersonation' | 'package'
        readonly package: string | null
        readonly reason: string | null
    }

    /** A value of raw SQL. An array or an object binds as its JSON text, for `json_each`. */
    export type SqlValue = null | boolean | number | string | readonly unknown[] | { readonly [key: string]: unknown }

    /** One operation of `db.batch`. */
    export type BatchOperation = {
        [A in Address]:
            | { readonly create: A; readonly record: New<A> }
            | { readonly update: A; readonly id: string; readonly set: Partial<New<A>> }
            | { readonly delete: A; readonly id: string }
    }[Address]

    /** A name of a `fields` list: `id`, `_version` or a field of the collection. `id` and `_version` are always returned. */
    type ReadField<A extends Address> = (keyof InferRow<Handle<A>> & string) | '_version'
    /** A record of a read with `fields`: `id`, `_version` and the named fields. */
    export type Picked<A extends Address, F extends string> = Pick<InferRow<Handle<A>>, Extract<F | 'id', keyof InferRow<Handle<A>>>> & {
        readonly _version: number
        readonly expand?: Record<string, unknown>
    }
    /**
     * A record of a read whose list is an array of names, not a tuple: the list can hold only some of the names of its
     * type, so each named field is optional. `id` and `_version` are always there.
     */
    type LoosePicked<A extends Address, F extends string> = Pick<InferRow<Handle<A>>, Extract<'id', keyof InferRow<Handle<A>>>> &
        Partial<Pick<InferRow<Handle<A>>, Extract<F, keyof InferRow<Handle<A>>>>> & {
            readonly _version: number
            readonly expand?: Record<string, unknown>
        }
    /** An expand path: the full related records, or `{ path, fields }` for only those fields of the related records. */
    export type ExpandPath = string | { readonly path: string; readonly fields: readonly string[] }
    type FindQuery<A extends Address> = {
        readonly where?: Where<A>
        readonly orderBy?: OrderBy<A>
        readonly limit?: number
    } & (
        | {
              /**
               * 1 to 16 relation paths, as a subscription's `expand`, such as `author` or `comments_via_note.author`. An
               * item is a path (the full related records) or `{ path, fields }` (only those fields of the related records).
               */
              readonly expand?: readonly ExpandPath[]
              readonly maxBytes?: undefined
          }
        | {
              readonly expand?: undefined
              /**
               * The most stored bytes of the rows, an integer from 1 to 2^53 - 1 and at most the memory limit of the
               * call (above it: `invalid_request`). Each row counts the stored bytes of the columns that the read
               * selects (the listed `fields`, `id`, `_version`, and the columns of a field read rule): a text or a blob
               * its byte length, a number 8, null 0. The read measures a row before it copies it. When the next row
               * does not fit, the read throws `result_too_large` and gives no rows. With no `maxBytes`, the bound is a
               * quarter of the memory limit of the call (a JS string can take 2 bytes for each UTF-8 byte of a text),
               * and the message gives it as `the default read bound N (call memory / 4)`.
               * Not with `expand` (at run time a `TypeError`): a find with `expand` bounds its root rows and its related
               * rows at an eighth of the call memory each, and throws `result_too_large` above either.
               */
              readonly maxBytes?: number
          }
    )

    // One signature, not two overloads: a wrong `where` keeps its own error (TS2322), not "No overload matches this call".
    type FieldList<A extends Address> = readonly ReadField<A>[] | undefined
    /** The record of a read: `Rec<A>` with no `fields`; with a tuple `Picked<A, ...>`; with an array `LoosePicked<A, ...>`. */
    type ReadRecord<A extends Address, F> = F extends readonly string[]
        ? number extends F['length']
            ? LoosePicked<A, F[number]>
            : Picked<A, F[number]>
        : Rec<A>

    export interface ReadDb {
        /**
         * With `fields`, the record has only `id`, `_version` and the named fields. A record whose stored bytes are above
         * a quarter of the memory limit of the call throws `result_too_large`.
         */
        get<A extends Address, const F extends FieldList<NoInfer<A>> = undefined>(
            collection: A,
            id: string,
            options?: { readonly fields?: F }
        ): Promise<ReadRecord<A, F> | null>
        /** With `fields`, each record has only `id`, `_version` and the named fields. */
        find<A extends Address, const F extends FieldList<NoInfer<A>> = undefined>(
            collection: A,
            query?: FindQuery<NoInfer<A>> & { readonly fields?: F }
        ): Promise<ReadRecord<A, F>[]>
    }
    /** The function of a measure of `db.aggregate`. */
    export type AggregateFn = 'count' | 'sum' | 'avg' | 'min' | 'max'
    /** One measure: `count` with no `field` counts rows. `as` names its value in each group. */
    export interface Measure<A extends Address> {
        readonly fn: AggregateFn
        readonly field?: FieldName<A>
        readonly as: string
    }
    /** One group of an aggregate: the value of each `groupBy` field in order, and each measure's value by its `as`. */
    export interface AggregateGroup {
        readonly group: readonly (string | number | boolean | null)[]
        readonly values: { readonly [measure: string]: string | number | boolean | null }
    }
    export interface AggregateDb {
        /**
         * The groups of the rows that the reader may see (the same groups as an `agg` frame of the same user), in key order.
         * A text group field (text, enum, relation) groups by bytes: "Foo" and "foo" are two groups.
         * With no `groupBy`, one group with `group: []`. 0 to 2 group fields and 1 to 8 measures; no field with a field read rule, except for server code with full authority (`db`, `tx`, `ctx.admin.db`, the `ctx.db` of a hook).
         */
        aggregate<A extends Address>(
            collection: A,
            query: { readonly where?: Where<NoInfer<A>>; readonly groupBy?: readonly FieldName<NoInfer<A>>[]; readonly measures: readonly Measure<NoInfer<A>>[] }
        ): Promise<AggregateGroup[]>
    }
    /**
     * The options of a write. `key` is the own write key of a write of a job run (spec section 11.4): 16 to 64
     * characters of `[A-Za-z0-9_-]`. Give it to a write that only some runs make; such a write takes no order number,
     * and a run again with the key gets the stored answer, whatever its values are. Outside a job run, and on a write
     * inside a transaction, it is a `TypeError`.
     */
    export interface WriteOptions {
        readonly key?: string
    }
    /**
     * The options of `create` and `update`. With `record: false` the write reads and gives no record (the promise
     * resolves to `undefined`), so a write beside a large row does not hold that row in the call. This `record` is a
     * flag; the `record` of a create op of `batch` is the row. `delete` and `batch` give no record and refuse it, and
     * an unknown key is a `TypeError`.
     *
     * Outside a transaction, a write whose record does not fit in the memory of the call is still committed: it throws
     * a [`FerrobaseError`] `written_not_sent` whose `seq` is the sequence of the commit. Read the row again, or write
     * with `record: false`. A job run again gets the same error. Inside a transaction or a hook, running out of memory
     * ends the call and the transaction rolls back.
     */
    export interface CreateOptions extends WriteOptions {
        readonly record?: boolean
    }
    /** The options of `update`: as [`CreateOptions`]. */
    export interface UpdateOptions extends WriteOptions {
        readonly record?: boolean
    }
    export interface UserDb extends ReadDb, AggregateDb {
        create<A extends Address>(collection: A, record: New<NoInfer<A>>, options: WriteOptions & { readonly record: false }): Promise<void>
        create<A extends Address>(collection: A, record: New<NoInfer<A>>, options?: WriteOptions & { readonly record?: true }): Promise<Rec<A>>
        // A `record` known only at run time: the record or `undefined`.
        create<A extends Address>(collection: A, record: New<NoInfer<A>>, options?: CreateOptions): Promise<Rec<A> | undefined>
        update<A extends Address>(collection: A, id: string, set: Partial<New<NoInfer<A>>>, options: WriteOptions & { readonly record: false }): Promise<void>
        update<A extends Address>(collection: A, id: string, set: Partial<New<NoInfer<A>>>, options?: WriteOptions & { readonly record?: true }): Promise<Rec<A>>
        update<A extends Address>(collection: A, id: string, set: Partial<New<NoInfer<A>>>, options?: UpdateOptions): Promise<Rec<A> | undefined>
        delete<A extends Address>(collection: A, id: string, options?: WriteOptions): Promise<void>
        batch(operations: readonly BatchOperation[], options?: WriteOptions): Promise<void>
    }

    // A read with SQL as a user (`db.read`, spec section 6.5a).

    /** The brand of a fragment: only `read.sql`, `read.table`, `read.field`, `read.alias` and `read.join` make one. */
    const fragmentMark: unique symbol
    /**
     * A part of a statement of `db.read`. It is a frozen object with no property and no `then`: it is not a promise, and
     * a hand-made object is not a fragment (a `TypeError`).
     */
    export interface Fragment {
        readonly [fragmentMark]: true
    }
    /** The options of `read.all`. `timeoutMs` is the work time of the statement: 1 to 30,000 ms, 30,000 by default. */
    export interface ReadAllOptions {
        readonly timeoutMs?: number
        /** An abort interrupts the statement, and the promise rejects with `signal.reason`. */
        readonly signal?: AbortSignal | null
    }
    /** The options of `read.stream`. `batch` is the most rows of one batch: 1 to 1,000, 500 by default. */
    export interface ReadStreamOptions extends ReadAllOptions {
        readonly batch?: number
    }
    /** One row of `EXPLAIN QUERY PLAN` (`read.explain`). */
    export interface QueryPlanRow {
        readonly id: number
        readonly parent: number
        readonly detail: string
    }
    /**
     * The object of one read of `db.read`: the statements of the read run in one snapshot, as the user of the view. A
     * statement reads a table only through `read.table`. Each use after the function of `db.read` settles is
     * `invalid_request`.
     */
    export interface Read {
        /** A fragment: the text parts are SQL text; a `${fragment}` is joined; each other `${value}` is a bound value. */
        sql(text: TemplateStringsArray, ...values: (SqlValue | Fragment)[]): Fragment
        /**
         * The rows of the collection that the read rule of the user allows; a field that a field rule hides is null.
         * `where` filters them by fields of the collection that have no field read rule. It can use the index of the
         * table, also in a statement that can raise an error.
         */
        table<A extends Address>(collection: A, where?: Where<NoInfer<A>>): Fragment
        /** The quoted column of a field of the collection, or of its `id`. */
        field<A extends Address>(collection: A, field: (keyof Specs<A> & string) | 'id'): Fragment
        /** A quoted alias: `[A-Za-z_][A-Za-z0-9_]{0,63}`, not the name of a table, and not with `_`, `sqlite_` or `pragma_` first. */
        alias(name: string): Fragment
        /** The fragments with `separator` (a fragment or SQL text) between each two. */
        join(fragments: readonly Fragment[], separator: Fragment | string): Fragment
        /** Runs the statement and gives all its rows. The JSON of the rows is at most the memory limit of the call: else `too_many_rows`. */
        all<R = Record<string, unknown>>(statement: Fragment, options?: ReadAllOptions): Promise<R[]>
        /** The rows of one statement in batches, on one cursor. A stop of the loop closes the statement. One stream at a time. */
        stream<R = Record<string, unknown>>(statement: Fragment, options?: ReadStreamOptions): AsyncIterableIterator<R[]>
        stream<R = Record<string, unknown>>(text: TemplateStringsArray, ...values: (SqlValue | Fragment)[]): AsyncIterableIterator<R[]>
        /** The rows of `EXPLAIN QUERY PLAN` of the statement. The statement does not run. */
        explain(statement: Fragment): Promise<QueryPlanRow[]>
        /** The collections that the statements of this read that ran read so far (also through their rules), sorted. */
        collections(): string[]
    }
    /** A view that acts for a user outside a transaction: it has `read`, a read with SQL as that user. */
    export interface UserReadDb extends UserDb {
        /**
         * Opens one read snapshot, calls `fn`, and ends the snapshot when the promise of `fn` settles (also on a throw).
         * `holdMs` is the longest time that the read holds its snapshot: 1 to `--read-hold-max-ms`, 120,000 by default (or
         * `--read-hold-max-ms` when it is lower).
         */
        read<T>(fn: (read: Read) => Promise<T>, options?: { readonly holdMs?: number }): Promise<T>
    }
    /**
     * `ctx.db` of a route, a function of `rpc.define`, a function rule of a channel and a listener: the view of the caller.
     * Its transaction acts for the caller too: `tx` has the rules of the caller, and no `read`, `sql` or `as`.
     */
    export interface CallerDb extends UserReadDb {
        transaction<T>(run: (tx: UserDb) => Promise<T>, options?: WriteOptions): Promise<T>
    }
    export interface Tx extends UserDb {
        /** The same API with the rules of `user` on every read and write. It has no `sql`. */
        as(user: User): UserDb
        sql<R = Record<string, unknown>>(text: TemplateStringsArray, ...values: SqlValue[]): Promise<R[]>
    }

    /** The operation of a row of the audit log: a record write, or an event of the code (`event`). */
    export type AuditOp = 'create' | 'update' | 'delete' | 'event'

    /**
     * A query of `auditLog`. Each field is optional; `undefined`, `null` and an empty list are no filter, and the filters
     * are ANDed. `actor` is a user id (1 to 255 bytes). `collections` holds at most 64 addresses; `record` (1 to 255
     * bytes) needs exactly one collection. `from` (inclusive) and `to` (exclusive) are times in ms, and `from` must be
     * less than `to`. `ops` holds at most 4 operations (a repeated one counts). `kinds` holds at most 64 event kinds
     * (`^[a-z][a-z0-9_.-]{0,63}$`). `limit` is 1 to 200 (50 when not given). `before` is the `next` of a page, as it
     * came (the text is opaque): the next page starts after its last row.
     */
    export interface AuditQuery {
        readonly actor?: string | null
        readonly collections?: readonly Address[] | null
        readonly record?: string | null
        readonly from?: number | null
        readonly to?: number | null
        readonly ops?: readonly AuditOp[] | null
        readonly kinds?: readonly string[] | null
        readonly limit?: number | null
        readonly before?: string | null
    }

    /** A row of the audit log: a row of the `audit` collection. */
    export interface AuditRow {
        readonly id: string
        /** The time of the write, in ms. */
        readonly at: number
        readonly op: AuditOp
        /** The address of the collection; null for an event of no collection. */
        readonly collection: string | null
        /** The id of the record; null for an event of no record. */
        readonly record: string | null
        /** The value of the `parent` field of the registration (the last value for a delete); always null for an event. */
        readonly parent: string | null
        /**
         * `user` (a caller, an API token, an app password, an impersonated write (the target), or a user that
         * `withActor` named), `job` (a job or a cron run, also through `db.as(user)`), `cli` (the control socket), else
         * `system` (an `after` hook, a seed, an admin HTTP op of a superuser, and full authority with no `withActor`).
         */
        readonly actor_kind: 'user' | 'system' | 'cli' | 'job'
        /** The user id when `actor_kind` is `user`; else null. */
        readonly actor: string | null
        /**
         * The changed fields of a record write: each name with its old and its new value; null for an event. A redacted
         * field has the marker `{ _redacted: true }` as its old and its new value.
         */
        readonly changes: { readonly [field: string]: readonly [unknown, unknown] } | null
        /** The kind of an event; null for a record write. */
        readonly kind: string | null
        /** The JSON object of an event; null for a record write. */
        readonly detail: unknown
        /** The package of the code that wrote an event; null for a record write and for an event of the core. */
        readonly package: string | null
        readonly _seq: number
        readonly _version: number
    }

    /** A page of the audit log, newest first. `next` is the cursor of the next page; null when this page is the last. */
    export interface AuditPage {
        readonly rows: readonly AuditRow[]
        readonly next: string | null
    }

    /** The read of the audit log of a `db`. A transaction has none. */
    export interface AuditDb {
        /**
         * A page of the audit log, newest first (by `at`, then `_seq`, then `id`). The `db` of full authority (the module's
         * `db`, `ctx.admin.db`) reads each row. `db.as(user)` and `ctx.db` of a route read as the reader of the users row of
         * the user, read again in the read transaction of each page: a superuser reads each row; a manager (a role that is
         * in `auth.managerRoles` and in `auth.roles`) reads the rows of the collections registered with
         * `readers: 'managers'` and the events of no collection (a collection of the query that a manager does not read
         * gives no row); a disabled or deleted user, and each other user, is refused with `forbidden`. `ctx.db` of a route
         * also refuses an API token and a session that is not a sign-in or an impersonation session (`forbidden`). This
         * refusal covers each read path of `audit`: through sync, `db.find`, `db.get` and `db.read`, an API token gets no
         * row as a manager or as a superuser, only the rows of the records that it can read (and of a deleted record whose
         * `parent` row it can read). In a route, `ctx.db` and
         * `ctx.admin.db` read the caller again first: `session_ended` when the session of the caller ended, `server_busy`
         * when it could not be read. Other codes: `audit_query` (a bad query), `audit_cursor` (a
         * `before` that is not the `next` of a page), `unknown_collection`, and `unavailable_here` (in a hook, a guard, a
         * data step, or while a transaction of the call is open). A query that is not a plain object throws a `TypeError`.
         */
        auditLog(query?: AuditQuery | null): Promise<AuditPage>
    }

    /** An event of the code for the audit log (`db.audit.event`). */
    export interface AuditEvent {
        /** `^[a-z][a-z0-9_.-]{0,63}$`, for example `invoice.sent`. */
        readonly kind: string
        /**
         * The short name of a collection of this package (or its address `<package>/<short>`), stored as its address. A
         * collection of another package is refused. An event of a collection that is registered with `readers: 'managers'`
         * is read by each manager; an event of another registered collection only by a superuser.
         */
        readonly collection?: string | null
        /**
         * The id of the record that the event is about: 1 to 255 bytes. It needs `collection`. The event counts in the
         * cap of the rows of that record (`audit.maxPerRecord`). An event never has a `parent`.
         */
        readonly record?: string | null
        /** A JSON object of at most 1024 bytes of JSON text. */
        readonly detail: { readonly [key: string]: unknown }
    }

    /** The write of an event of the audit log. Only the `db` of full authority and its transaction have it. */
    export interface AuditEventDb {
        readonly audit: {
            /**
             * Writes `event` as a row of the audit log (`op` `event`), with the package of this code, the time, the commit
             * number and the actor of its commit: the caller, the user of `withActor(userId)`, `job` for a job or a cron
             * run, else `system`. Outside a transaction it is a commit of its own; on the handle of a transaction it joins
             * that commit, and a rollback leaves no row. The promise settles when the row is written (outside a
             * transaction) or when the event joined the transaction. A superuser reads each event; a manager reads an event
             * with no collection or of a `readers: 'managers'` collection; the readers of a record never read an event.
             * In a job run, an event outside `db.transaction` takes the next write key of the run, as a record write does:
             * a run again does not write it again. Codes:
             * `audit_event` (a bad kind, detail, collection or record, or more than 64 events in one commit),
             * `unknown_actor`, `unavailable_here` (in a hook and a guard: an event joins no savepoint). A value that is
             * not a plain object throws a `TypeError`.
             */
            event(event: AuditEvent): Promise<void>
        }
    }

    export interface Db extends Tx, AuditDb, AuditEventDb {
        /**
         * The same API with the rules of `user` on every read and write, `read` outside a transaction, and the read of the
         * audit log as `user`. It has no `sql`.
         */
        as(user: User): UserReadDb & AuditDb
        /**
         * In a job run the transaction is one write: `options.key` is its own key (`WriteOptions`). Its result must be
         * JSON: a run again that finds the key stored does not call `run`, and returns the stored result.
         */
        transaction<T>(run: (tx: Tx & AuditEventDb) => Promise<T>, options?: WriteOptions): Promise<T>
    }
    /** The `db` of full authority of server code: the module's `db`, `ctx.db` of a job, an `after` hook and a registry function, and `ctx.admin.db`. */
    export interface AdminDb extends Db {
        /**
         * The same full authority, and the rules of full authority; the record audit log (the `audit` collection) records
         * each write of it with `userId` as its actor (`actor_kind` `user`). Use it when server code does a user's action with full authority. A write
         * fails with `unknown_actor` and rolls back unless `userId` is the id of an enabled, not-deleted user. It has no `as`.
         */
        withActor(userId: string): Omit<Db, 'as'>
    }

    // The contexts of the hooks (spec section 9), one for each kind and operation.
    //
    // `user` is the user who caused the write: the caller of a client write, and the caller of a route or an RPC also
    // for a write of `ctx.admin.db` and for the writes of its hooks. It is null only for a write that no user caused: a
    // job, a cron run, the CLI, a seed, a migration, a public route with no caller, and the writes of an `after` hook.
    // `authority` says how the write ran, so a hook does not read a write of full authority as a write of `user`'s rules.
    // `authority` `user` does not mean that `user` is set: an op of `db.as(u)` in a job or an `after` hook has the
    // authority `user` and `user` null. A hook must not assume that `user` is set when `authority` is `user`.

    /**
     * How a write ran: `user` when the rules of a user ran for it (a client write, `ctx.db` of a route or an RPC,
     * `db.as(user)` and `tx.as(user)`), `full` when no rule ran (`db`, `ctx.admin.db`, the `db` of a hook, a job, a seed).
     * An op of `as(user)` is `user`, and `user` of its context stays the caller, not the user of `as`.
     */
    export type HookAuthority = 'user' | 'full'

    /**
     * Where a write came from: `client` for a batch of a client (the sync write path, and `records/write` of the HTTP
     * data API with its dry run, which a remote CLI `record write` uses), `server` for a write of server code (a route, an
     * RPC, a job, a cron run, a seed, a migration, the local CLI, a registry, a listener, a channel) and for
     * each write of an `after` hook (a new transaction), and `hook` for a write that a guard, a `before` or a `beforeCommit`
     * hook makes inside the transaction of another write, whatever that write was. `offboard` is for the commit of a user
     * delete, as its `after` hooks see it, for each row of that commit: the users row, each reassigned row, each write of
     * `hooks.offboard.before` and `hooks.offboard` and of the `before` hooks of those writes, and each removed row of
     * `group_members`. Only an
     * `after` hook gets `offboard`; a test of `origin === 'server'` does not match it. `client` is set only for a real
     * client batch. It says nothing of the rules: `authority` does. To keep a field that server code computes from
     * clients, use `fieldRules`; `origin` is for a hook that must act differently for a client write.
     */
    export type HookOrigin = 'client' | 'server' | 'hook' | 'offboard'

    /**
     * A guard of a `create`: `values` is the record as sent. A guard runs only for a user's op: `authority` is `user`.
     * `origin` is that of the write of the op.
     */
    export interface GuardCreateContext<A extends Address> {
        readonly user: Caller
        readonly authority: 'user'
        readonly origin: Exclude<HookOrigin, 'offboard'>
        readonly values: Readonly<New<A>>
        readonly db: ReadDb
    }
    /**
     * A guard of an `update`: `values` is the fields to set. `old` is the record as the earlier ops of the same batch on
     * its id left it (the values that those ops sent, before defaults, normalization and `before` hooks). For the first op
     * on an id it is the stored record as the user reads it. It is null for no record, for a record that the user cannot
     * read, and after an earlier delete in the batch. `old` that is not null does not mean a stored record: a new record
     * is a write of the `create` guard (the `operation` argument of `hooks.guard`), not `old === null`.
     */
    export interface GuardUpdateContext<A extends Address> {
        readonly user: Caller
        readonly authority: 'user'
        readonly origin: Exclude<HookOrigin, 'offboard'>
        readonly values: Readonly<Partial<New<A>>>
        readonly old: Readonly<Rec<A>> | null
        readonly db: ReadDb
    }
    /**
     * A guard of a `delete`: `old` is as for a guard of an `update` (the record as the earlier ops of the same batch left
     * it; for the first op on an id, the stored record as the user reads it; null for no record or a hidden one).
     */
    export interface GuardDeleteContext<A extends Address> {
        readonly user: Caller
        readonly authority: 'user'
        readonly origin: Exclude<HookOrigin, 'offboard'>
        readonly old: Readonly<Rec<A>> | null
        readonly db: ReadDb
    }
    /**
     * A `before` hook of a `create`: it changes `record` in place. `authority` is that of the op: a write of the hook's
     * own `db` is `full`, and its hooks keep the caller as `user`. `origin` is that of the write of the op: the hooks of a
     * write of the hook's own `db` see `hook`. A `json` field of each hook row is parsed at its first read, and one
     * that no hook changes keeps its stored text (README "The rows of a hook").
     */
    export interface BeforeCreateContext<A extends Address> {
        readonly record: Rec<A>
        readonly user: Caller | null
        readonly authority: HookAuthority
        readonly origin: Exclude<HookOrigin, 'offboard'>
        readonly db: Tx
    }
    /** A `before` hook of an `update`: it changes `record` in place. */
    export interface BeforeUpdateContext<A extends Address> {
        readonly record: Rec<A>
        readonly old: Readonly<Rec<A>>
        readonly user: Caller | null
        readonly authority: HookAuthority
        readonly origin: Exclude<HookOrigin, 'offboard'>
        readonly db: Tx
    }
    /** A `before` hook of a `delete`: it can only reject. */
    export interface BeforeDeleteContext<A extends Address> {
        readonly record: Readonly<Rec<A>>
        readonly user: Caller | null
        readonly authority: HookAuthority
        readonly origin: Exclude<HookOrigin, 'offboard'>
        readonly db: Tx
    }
    /** One record that a transaction changed: `record` is null for a delete, `old` is null for a create. */
    export interface Change<A extends Address> {
        readonly operation: Operation
        readonly id: string
        readonly record: Readonly<Rec<A>> | null
        readonly old: Readonly<Rec<A>> | null
    }
    /**
     * A `beforeCommit` hook. `authority` is the authority of the transaction (of its depth-0 write), not of each record:
     * one value for the transaction, not one for each change. A record that a hook wrote with full authority in a client
     * transaction still shows `user`. A transaction of `ctx.db` of a route is `user`; one of a full-authority `db` is
     * `full`, also when its writes use `tx.as(user)`. `origin` is that of the depth-0 write too, one value for the
     * transaction, so it is never `hook`: a record that a `before` hook wrote in a client transaction still shows `client`.
     * It is never `offboard`: a user delete runs no `beforeCommit` hook.
     */
    export interface BeforeCommitContext<A extends Address> {
        readonly changes: Change<A>[]
        readonly user: Caller | null
        readonly authority: HookAuthority
        readonly origin: Exclude<HookOrigin, 'hook' | 'offboard'>
        readonly db: Tx
    }
    /**
     * The stored run of an `after` hook. A run happens at least one time and can happen more than one time. `id` is the
     * same at each attempt of the run: use it as the key of an effect outside the database (a mail, a `fetch`). `attempt`
     * is 1 for the first attempt. `committedAt` is the time of the commit of the write, in milliseconds since 1970: the
     * same at each attempt.
     */
    export interface AfterRun {
        readonly id: string
        readonly attempt: number
        readonly committedAt: number
    }
    /**
     * An `after` hook of a `create`. `user`, `authority` and `origin` are those of the commit, as for `beforeCommit`:
     * `authority` is the authority of the transaction (of its depth-0 write), not of each record. A record that a hook
     * wrote with full authority in a client transaction still shows `user` and `client`. The commit of a user delete shows
     * `offboard`. The writes of the hook's own `db` are a new transaction: their hooks see `server`. `record` is the row at
     * the commit: read the current row with `db.get`.
     */
    export interface AfterCreateContext<A extends Address> {
        readonly record: Readonly<Rec<A>>
        readonly user: Caller | null
        readonly authority: HookAuthority
        readonly origin: Exclude<HookOrigin, 'hook'>
        readonly seq: number
        readonly run: AfterRun
        readonly db: AdminDb
    }
    export interface AfterUpdateContext<A extends Address> {
        readonly record: Readonly<Rec<A>>
        readonly old: Readonly<Rec<A>>
        readonly user: Caller | null
        readonly authority: HookAuthority
        readonly origin: Exclude<HookOrigin, 'hook'>
        readonly seq: number
        readonly run: AfterRun
        readonly db: AdminDb
    }
    /** An `after` hook of a `delete`: `record` is the deleted record. */
    export interface AfterDeleteContext<A extends Address> {
        readonly record: Readonly<Rec<A>>
        readonly user: Caller | null
        readonly authority: HookAuthority
        readonly origin: Exclude<HookOrigin, 'hook'>
        readonly seq: number
        readonly run: AfterRun
        readonly db: AdminDb
    }
    export interface JobContext<P> {
        readonly payload: P
        readonly job: { readonly id: string; readonly name: string; readonly attempt: number }
        readonly db: AdminDb
    }

    /**
     * The context of a data step of a migration. A step has `sql` only: no `db`, no `kv`, no `jobs.enqueue`, no
     * `fetch`, no timers. The record API checks the current schema, which the migration does not have yet.
     */
    export interface DataStepContext {
        /**
         * One statement on the connection of the migration, in its one transaction, with foreign keys off. It writes as the
         * SQL of the migration does: no change feed, no `_seq`, no `_version` raise. No DDL (the `.sql` file does that),
         * no table of the server (`_` and `sqlite_`).
         */
        sql<R = Record<string, unknown>>(text: TemplateStringsArray, ...values: SqlValue[]): Promise<R[]>
        readonly log: typeof log
        newId(): string
        /** The package of the migration, such as `notes`. */
        readonly package: string
        /** The file of the migration without `.sql`, such as `0002_titles`. */
        readonly migration: string
    }

    /**
     * The default export of `packages/<package>/migrations/NNNN_<name>.data.ts`: it runs right after the SQL of
     * `NNNN_<name>.sql`, in the same transaction. A throw, a timeout (`--migration-step-limit-ms`) or an out of memory
     * rolls the whole start back. `down` runs before the SQL down section in `migrate down`; with no `down`, the
     * migration cannot be reversed.
     */
    export interface DataStep {
        up(ctx: DataStepContext): Promise<void> | void
        down?(ctx: DataStepContext): Promise<void> | void
    }

    /**
     * Why a write gives a row a seat. An insert: `invite`, `create`, `setup` or `seed`. An update, the first that
     * matches: `enable` (the row was disabled), `role` (the role changed, in either direction), `superuser` (the flag
     * went from false to true). A later version can add a kind.
     */
    export type SeatKind = 'invite' | 'create' | 'setup' | 'seed' | 'enable' | 'role' | 'superuser' | (string & {})

    /** A `users` row as a seat rule sees it: never a credential or a token. */
    export interface SeatUser {
        readonly id: string
        readonly role: string
        readonly superuser: boolean
        readonly disabled: boolean
        readonly email: string | null
        readonly username: string | null
        readonly name: string
    }

    /** Who makes the write. `system` when the write names no one. */
    export type SeatActor =
        | { readonly kind: 'user'; readonly id: string }
        | { readonly kind: 'package'; readonly name: string }
        | { readonly kind: 'cli' }
        | { readonly kind: 'system' }

    /**
     * The context of a seat rule (`hooks.beforeSeat`). `seats` counts the live rows of `users` (not deleted, not
     * disabled) in the transaction of the write, without the row of the write; the earlier ops of the same batch count.
     * `byRole` has one entry for each role of a live row.
     */
    export interface SeatContext {
        readonly kind: SeatKind
        /** The row after the write. */
        readonly user: SeatUser
        /** The row before the write; null for an insert. */
        readonly old: SeatUser | null
        readonly actor: SeatActor
        readonly seats: { readonly live: number; readonly superusers: number; readonly byRole: Readonly<Record<string, number>> }
        /** Each function throws `unavailable_here`: a seat rule decides from its context only. */
        readonly db: Db
    }

    /** The leaver of a user delete, as its `users` row was before the delete. */
    export interface OffboardUser {
        readonly id: string
        readonly name: string
        readonly email: string | null
        readonly username: string | null
        readonly role: string
    }

    /** The new owner of the leaver's rows. */
    export interface OffboardTarget {
        readonly id: string
        readonly name: string
        readonly role: string
    }

    /**
     * The counts that an offboard hook can return, such as `{ addressesMoved: 2 }`: at most 32 keys, each key matches
     * `^[a-z][a-zA-Z0-9_]{0,31}$`, each value is a whole number from 0 to `Number.MAX_SAFE_INTEGER`.
     */
    export type OffboardCounts = Readonly<Record<string, number>>

    /** The context of an offboard hook (`hooks.offboard`, `hooks.offboard.before`). Both phases get the same values. */
    export interface OffboardContext {
        /** The leaver, as the row was before the delete. The row is still live while the hooks run. */
        readonly user: OffboardUser
        /** The new owner of the declared rows; null when the delete keeps them (always for a self-delete). */
        readonly to: OffboardTarget | null
        /**
         * The user who deletes; null for the CLI and the system (a seed). For a delete by `auth.admin.remove` of server
         * code it is the user of the calling route with the session kind `server`.
         */
        readonly actor: Caller | null
        /** The options of the request, which core does not read; `{}` when it has none. Frozen. */
        readonly options: Readonly<Record<string, unknown>>
        /** True for a dry run: all of the delete runs, then it rolls back. */
        readonly dryRun: boolean
        /** True when the leaver deletes the own account. */
        readonly self: boolean
        /** The transaction of the delete, with full authority (as the `db` of a `before` hook). */
        readonly db: Tx
    }

    /** An offboard hook: it returns nothing or the counts of what it did. */
    export type OffboardRun = (context: OffboardContext) => OffboardCounts | null | void | Promise<OffboardCounts | null | void>

    /** The answer of a user delete: the rewritten rows of each declared field, the counts of each package, the dry run mark. */
    export interface DeleteAnswer {
        readonly reassigned: Readonly<Record<string, number>>
        readonly packages: Readonly<Record<string, OffboardCounts>>
        readonly dryRun: boolean
    }

    /** The context of a build hook (`hooks.build`). */
    export interface BuildContext {
        /** The transaction of the hook, with full authority and no user. */
        readonly db: Tx
        /** The `buildId` of the build that runs, as `build.json` holds it (`dev` for `ferrobase dev`). */
        readonly buildId: string
        /** The `buildId` at which the hook of this package last ran to its end; `null` when it never did. */
        readonly previousBuildId: string | null
        /** The name of the package of the hook. */
        readonly package: string
    }

    type Run<C> = (context: C) => void | Promise<void>

    /** The registration of hooks. It works only while the entry module loads. The collection alone gives `A`. */
    export const hooks: {
        /**
         * The build hook of the package: it runs one time at the first start of a new build (`buildId`), and after a
         * `SIGHUP` reload or a package operation that gives a new build. It runs in one transaction with full authority:
         * its writes and its done-mark commit together. A hook that fails (a throw, a limit) leaves nothing, does not stop
         * the server, and runs again at the next start. A package has at most one (a second is the load error
         * `build_twice`). The limits are `--call-limit-ms`, `--transaction-limit-ms` and `--transaction-wall-limit-ms`, and
         * the calls that wait on a peer (`fetch`, `mail`) throw: enqueue a job for slow work.
         */
        build(run: Run<BuildContext>): void
        guard<A extends Address>(collection: A, operation: 'create', run: Run<GuardCreateContext<NoInfer<A>>>): void
        guard<A extends Address>(collection: A, operation: 'update', run: Run<GuardUpdateContext<NoInfer<A>>>): void
        guard<A extends Address>(collection: A, operation: 'delete', run: Run<GuardDeleteContext<NoInfer<A>>>): void
        before<A extends Address>(collection: A, operation: 'create', run: Run<BeforeCreateContext<NoInfer<A>>>): void
        before<A extends Address>(collection: A, operation: 'update', run: Run<BeforeUpdateContext<NoInfer<A>>>): void
        before<A extends Address>(collection: A, operation: 'delete', run: Run<BeforeDeleteContext<NoInfer<A>>>): void
        beforeCommit<A extends Address>(collection: A, run: Run<BeforeCommitContext<NoInfer<A>>>): void
        /**
         * The seat rule of the app. It runs before each insert or update of `users` that gives a row a seat (the row is
         * live after the write, and it was not live before, had no row, has another role, or became a superuser), in the
         * transaction of that write, whatever path writes it: an invite, a create, the first-run setup, a seed, an enable, a
         * role change, a superuser grant, a write of server code or of a client. `throw reject(code, message)` refuses the
         * seat: the write gets `seat_refused` with `message` (the code goes to the log only). Each other throw, a timeout,
         * the memory limit or no free runtime refuses the write with `seat_check_failed`. The value that it returns is
         * ignored: it cannot change the row. It is pure: each `db` call (also the module's `db`), `kv`, `jobs.enqueue`,
         * `secrets`, `tokens`, `codes`, `fetch`, `mail`, `push` and the timers throw `unavailable_here`; `config` and
         * `log` work. The rules of all packages run in the order of their registration, and the first refusal wins. A
         * raw SQL write (`db.sql`) is not checked. While a seat rule runs inside the write of a `before` or `beforeCommit`
         * hook, other pending work of that hook that calls `db`, `kv` or a timer gets `unavailable_here`.
         */
        beforeSeat(run: Run<SeatContext>): void
        /**
         * The offboard hook of the package: a user delete (an admin delete, a self-delete, a seed delete) calls it in its
         * transaction, after core wrote the new owner into each field that a schema declares with `offboard: 'reassign'`
         * and before the users row becomes deleted. `offboard.before(run)` registers a hook that runs before that rewrite.
         * Each phase runs the hooks of all packages in package-name order. A package has at most one hook of each phase
         * (a second is the load error `offboard_twice`).
         *
         * `throw reject(code, message)` refuses the delete: the caller gets `offboard_refused` (409) with the package, the
         * reason and the message. A `reject` that a `before` hook of a write of `ctx.db` throws, and that this hook does not
         * catch, refuses the delete the same way, with the reason of that hook. Each other throw, a timeout
         * (`--transaction-hook-limit-ms`, `--hook-wall-limit-ms`), the memory limit, and a return value that is not
         * nothing or a record of counts fail the delete with `offboard_failed` (500); the cause goes to the log only. A
         * write of `ctx.db` over `writes.maxChangeBytes` fails the delete with `write_too_large` (413), also when the hook
         * catches its error. Either way nothing of the delete commits.
         *
         * The writes of `ctx.db` run their guards and `before` hooks; the delete runs no `beforeCommit` and no `after`
         * hook. `ctx.db` cannot change the guarded `users` columns or read the private auth tables. `fetch`, `mail`, the
         * timers and the other side requests throw `unavailable_here`; `jobs.enqueue` is held to the commit, so a dry run
         * drops it.
         */
        offboard: {
            (run: OffboardRun): void
            before(run: OffboardRun): void
        }
        after<A extends Address>(collection: A, operation: 'create', run: Run<AfterCreateContext<NoInfer<A>>>): void
        after<A extends Address>(collection: A, operation: 'update', run: Run<AfterUpdateContext<NoInfer<A>>>): void
        after<A extends Address>(collection: A, operation: 'delete', run: Run<AfterDeleteContext<NoInfer<A>>>): void
    }

    /** Jobs: `define` works only while the entry module loads; `enqueue` returns the id of the job. */
    export const jobs: {
        define<P = unknown>(name: string, run: Run<JobContext<P>>, options?: { readonly attempts?: number; readonly concurrency?: number }): void
        enqueue(
            name: string,
            payload: unknown,
            options?: {
                readonly delay?: number
                /** A key is 1 to 255 bytes, with no NUL. */
                readonly key?: string
                /**
                 * `package` is the name of another installed package (the first part of its collection addresses). The job
                 * runs as a job of that package: its code, its grants and its attempts. No declaration is needed. An
                 * unknown package or job gives `unknown_job`. A text that is not a package name gives
                 * `invalid_request`. The server logs `job_enqueued_cross`.
                 *
                 * With `package` for another package, the `key` is also a key of the sender: it removes a duplicate only
                 * of an enqueue of the same sender. A sender cannot take a key that the owner of the job uses.
                 *
                 * Any installed package can enqueue any job of your package with any payload. A job must check its
                 * payload as it checks the input of a route.
                 */
                readonly package?: string
            }
        ): Promise<string>
    }

    /**
     * Schedules: `schedule` works only while the entry module loads. `spec` has five fields (minute, hour, day of the
     * month, month, day of the week) in UTC, each one `*`, a number, a range `a-b`, a list `a,b`, or a step `/s` after `*`
     * or a range; months are 1-12 or `jan`-`dec`, days of the week 0-7 (0 and 7 are Sunday) or `sun`-`sat`; when both day
     * fields are not `*`, a day matches either. `name` is unique in the bundle (`[a-z][a-z0-9_.:-]*`, at most 64 bytes); `job`
     * names a job of `jobs.define`. A run enqueues that job with the payload. A run that a stop of the server missed is
     * enqueued one time, not once for each missed run, and a run is a job: it can happen twice (at least once).
     */
    export const cron: {
        schedule<P>(name: string, spec: string, job: string, options?: { readonly payload?: P }): void
    }

    /**
     * The client address of a request, as the server computes it. `address` is the address in canonical form (an IPv4
     * address in IPv6 form is the IPv4 address). `network` is the range of the address for a limit: the address with `/32`
     * for IPv4, its `/64` for IPv6 (as `2001:db8:1:2::/64`).
     */
    export interface ClientAddress {
        readonly address: string
        readonly network: string
    }

    /**
     * `ctx.auth` of a route and of a function of `rpc.define`. It acts for the caller: the server reads the caller's session
     * again at each call. Jobs, hooks, `after`, cron, seeds, data steps, listeners and channel rules have no `ctx.auth`, and
     * `ctx.admin` has no read of the auth event log. The auth event log (`_auth_events`) is not the record audit log
     * (the `audit` collection).
     */
    export interface AuthContext {
        /**
         * A page of the auth event log, newest first, with the filters of R48. A superuser reads each event; a manager reads the
         * manager view (the own events, and those of each user who is not a superuser, of any role, of the kinds that
         * a manager may read). The answer is the JSON of R48.
         *
         * A filter that is not a plain object (such as a string), or a filter field of a wrong type, throws a `TypeError`
         * (no code); `undefined` and `null` are no filter. An unknown field or a bad value throws
         * `invalid_request`. Other codes: `forbidden` (no manager or superuser, an API token caller, or a session that is
         * not a sign-in or an impersonation session), `rate_limited` (600 calls in 5 minutes for each user),
         * `session_ended` (the caller's session ended), `server_busy` (the caller could not be read again, or the server is
         * stopping), `limit_exceeded` (past the cap of reads in flight in one call), `server_error` (a server fault; the log
         * has the cause), and `unavailable_here` (a public route with no caller, a `ctx.auth` kept and called in a call
         * that has no caller, or a server with no auth service).
         */
        events(filter?: EventFilter): Promise<EventPage>
        /** The users that the package signs in. Any package may use it: no capability is necessary. */
        readonly users: {
            /**
             * The user of `email`, or a new one. The route call must first redeem an email-proof code of this package for
             * this email (`codes.issue` with `proof: 'email'`), else `proof_required`. `role` must be in `auth.roles`, and must
             * not be a manager role, `owner`, `admin` or `auth.firstRole` (else `invalid_target`, also for a user that
             * exists). Give a constant role, never a value from the request.
             * A user that is found (not deleted) comes back as it is, with no change, and `created` is false. A new user
             * gets `role`, a verified email, no password, and `name` (1 to 200 characters) or the local part of the email;
             * the seat check of the app (`hooks.beforeSeat`) sees the actor `package`. The event is `user.created`.
             *
             * It works only in a route call, outside a transaction (else `unavailable_here`). Other codes:
             * `invalid_request` (a bad name, an unknown option), `invalid_email`, `invalid_target`, `rate_limited` (class K
             * of the client address), `not_found` (the package is not installed now), `seat_refused` (402, the message of
             * the app) and `conflict` (the email is taken outside the users of the server). Options that are not a plain
             * object, and an `email`, a `role` or a `name` that is not a string, throw a `TypeError` (no code).
             */
            ensure(options: { readonly email: string; readonly role: string; readonly name?: string }): Promise<{
                user: { id: string; role: string; name: string; email: string }
                created: boolean
            }>
        }
        /** The sessions that the package starts. Any package may use it: no capability is necessary. */
        readonly sessions: {
            /**
             * Starts a session of the kind `package` for the user `userId`, and answers the sign-in answer for the route to
             * put in its body. A browser request (one with an `Origin`, a `Sec-Fetch-Site` or a `Sec-Fetch-Mode` header)
             * gets no `refreshToken`: the server adds the refresh cookie `__Host-fb_refresh` to the answer of the route.
             * Another request gets `refreshToken` in the answer. The route call must first redeem an email-proof code of
             * this package for the user's email now (`codes.issue` with `proof: 'email'`). With `demo: true` no proof is
             * necessary, but the demo marker of the user must be this package. Else `proof_required`. A demo start counts
             * in a fixed ceiling: 600 for one package and one user in 60 minutes. The session never passes
             * step-up. `reason` is 1 to 200 bytes with no control, format or line character. `ttlMs` is from 300000
             * (5 minutes) to `auth.sessionMaxDays`; with no `ttlMs` the normal limits hold. When the user has
             * `auth.packageSessions.maxPerUser` live sessions of the package (default 1000), the oldest ends.
             *
             * When the route answers with a status of 500 or more, throws, or answers before the start ends (a start that it
             * did not await), the session ends and no cookie goes. The promise of a start that the route did not await
             * never settles.
             *
             * It works only in a route call of the method `POST`, `PUT`, `PATCH` or `DELETE`, outside a transaction, before
             * the route answers, and one time for each call (else `unavailable_here`; `invalid_request` for another method;
             * a second start is `conflict`). Other codes:
             * - `invalid_request`: a bad option, `reason`, `ttlMs` or `demo`.
             * - `origin_refused`: a browser request whose origin is not the app's own.
             * - `not_found`: the package is not installed now, no such user, or a deleted one.
             * - `user_disabled`.
             * - `invalid_target`: a superuser, a manager role, the first role, or a role that is not in `auth.roles`.
             * - `proof_required`: no email proof of the user in this call, or a demo start of a user without the marker of
             *   this package.
             * - `mfa_enrolled`: the user has a second factor.
             * - `mfa_required`: the org requires a second factor.
             * - `insecure_transport` and `rate_limited`.
             *
             * A `userId` or a `reason` that is not a string, options that are not a plain object, and a `ttlMs` that is
             * not a whole number, and a `demo` that is not a boolean throw a `TypeError` (no code).
             */
            start(
                userId: string,
                options: { readonly reason: string; readonly ttlMs?: number; readonly demo?: boolean },
            ): Promise<{
                accessToken: string
                expiresAt: number
                refreshToken?: string
                user: {
                    id: string
                    name: string
                    email: string | null
                    username: string | null
                    role: string
                    superuser: boolean
                    emailVerified: boolean
                }
                /** The server's tag of the user, for the client that gets this answer. It identifies the account: do not log it. */
                userTag: string | null
                session: { id: string; kind: 'package'; mfa: false; provedAt: 0; package: string; reason: string }
            }>
        }
    }

    /**
     * The context of a route. `user` is the signed-in user; a route with `{ public: true }` also takes a request with none, so
     * its `user` can be null. `db` reads and writes with the rules of `user`; `admin.db` has full authority. `params` has the
     * decoded value of each `:name` and `*name` of the path (a rest is its segments joined with `/`); `route` is the pattern.
     */
    export interface RouteContext<Public extends boolean = false> {
        readonly user: Public extends true ? User | null : User
        /** The caller's session; `null` in a public route with no caller. */
        readonly session: Public extends true ? CallSession | null : CallSession
        readonly db: CallerDb & ReadDb & AuditDb
        readonly admin: { readonly db: AdminDb }
        /**
         * The auth of the call: `events` reads the auth event log for the caller (in a public route with no caller, a call
         * throws `unavailable_here`); `users.ensure` and `sessions.start` sign a visitor in (any package; a public route
         * may call them).
         */
        readonly auth: AuthContext
        readonly params: Readonly<Record<string, string>>
        readonly route: string
        /**
         * The client address of the request; frozen. The server gives the client address by its rule: the socket peer, or,
         * behind a trusted proxy, the forwarded client. A route never sees `X-Forwarded-For`, `Forwarded`, `X-Real-IP`,
         * `True-Client-IP` or `CF-Connecting-IP`. `null` for a request with no peer address (mostly in a test).
         */
        readonly client: ClientAddress | null
        /** `kv.limit` of the package (the same function): for example, a limit for each `client.network`. */
        readonly limit: typeof kv.limit
    }
    /** A route function: it answers with a WinterTC `Response`; any other result is a server error (500). */
    export type RouteFunction<Public extends boolean = false> = (request: Request, ctx: RouteContext<Public>) => Response | Promise<Response>
    /** The options of a route: `public` takes a request with no user; `stream` reads a body of up to 1 GiB as a stream. */
    export interface RouteOptions<Public extends boolean = boolean> {
        readonly public?: Public
        readonly stream?: boolean
    }
    /** One registration function: the type of `ctx.user` follows the literal `public` option (no option is `User`). */
    export interface RouteRegistration {
        (path: string, run: RouteFunction<true>, options: RouteOptions<true> & { readonly public: true }): void
        (path: string, run: RouteFunction<false>, options?: RouteOptions<false>): void
        (path: string, run: RouteFunction<boolean>, options: RouteOptions<boolean>): void
    }
    /**
     * Routes below `/api/<package>`: they work only while the entry module loads. `path` is `/` and segments joined with `/`: a
     * literal (1 to 64 characters of `[A-Za-z0-9._~-]`), `:name`, and a last `*name` (the rest, one segment or more); a name is
     * `[a-z][A-Za-z0-9_]*`; a trailing `/` is refused. A literal wins over `:name`, which wins over `*name`. Two routes of one
     * method and one shape (`/notes/:id` and `/notes/:key`) refuse the bundle. A `GET` route serves `HEAD` too.
     */
    export const routes: {
        get: RouteRegistration
        post: RouteRegistration
        put: RouteRegistration
        patch: RouteRegistration
        delete: RouteRegistration
    }

    /** The request of a page document for a `pages.frameAncestors` function. */
    export interface FrameRequest {
        /** The decoded value of each `:name` of the pattern. */
        readonly params: Readonly<Record<string, string>>
        /** The raw path of the request: the percent forms stay, and the query is not in it. */
        readonly path: string
    }
    /**
     * The context of a `pages.frameAncestors` function. It has no user. `admin.db` has full authority; the module's `db`
     * throws `unavailable_here` in the call.
     */
    export interface FrameContext {
        readonly params: Readonly<Record<string, string>>
        /** Full authority, as `ctx.admin.db` of a route. The visitor of the page has no session, so no `ctx.db` acts for a user. */
        readonly admin: { readonly db: AdminDb }
    }
    /**
     * The `frame-ancestors` sources of a page: `'any'` (each origin), `'none'`, or a list of 0 to 32 origins
     * (`https://host[:port]` or `http://host[:port]`; no `*`, no user, no path, query or fragment). An empty list is
     * `'none'`. A listed origin of the same site as `publicUrl()` (here the scheme does not count), and an `http` origin
     * when the public URL is `https`, give `'none'` for the page (`isAllowedFrameOrigin`).
     */
    export type FrameAncestorsAnswer = 'any' | 'none' | readonly string[]
    /**
     * The frame policy of the page documents of the app (not of `/api`, files or assets). `pattern` is a page path in the
     * grammar of `routes` with literals and `:name` only: a `*name` is refused, so a sub-path never matches. A pattern whose
     * first segment is `api`, `ws`, `ota`, `assets` or `_test` is refused, and so is `/` (the app index). A literal segment
     * matches only its own bytes (`/p/%66orms/x` does not match `/p/forms/:token`). Two patterns of one shape, in one package or in
     * two packages, refuse the load (`frame_conflict`). It works only while the entry module loads.
     *
     * The server calls `fn` at each load of a page document whose path matches. A throw, a timeout, an answer of another
     * shape, or one origin that is not valid gives `'none'` (the page cannot be framed).
     */
    export const pages: {
        frameAncestors(
            pattern: string,
            fn: (request: FrameRequest, ctx: FrameContext) => FrameAncestorsAnswer | Promise<FrameAncestorsAnswer>,
        ): void
    }

    /** The context of a function of `rpc.define`. It has no `params` and no `route`: a call is no request. */
    export interface RpcContext {
        /** The caller. A call always has one. */
        readonly user: User
        /** The caller's session. */
        readonly session: CallSession
        /**
         * The rules of the caller: each read and write of it is one that the caller may make (a token without `write` cannot
         * write). `read` is a read with SQL as the caller.
         */
        readonly db: CallerDb & ReadDb
        /** Full authority; `ctx.admin.db` is the only way to act beyond the caller's rights. */
        readonly admin: { readonly db: AdminDb }
        /** The read of the auth event log for the caller. `users.ensure` and `sessions.start` throw `unavailable_here` in a call. */
        readonly auth: AuthContext
        /** The call: its id, the one that the client sent. */
        readonly call: { readonly id: string }
        /**
         * The client address of the call; frozen. The server computes it one time by its rule (the socket peer, or, behind a
         * trusted proxy, the forwarded client): at the upgrade of the sync socket, or for the request of the data API. No
         * later message changes it. `null` for a socket or a request with no peer address (mostly in a test). The `ctx` of
         * a job, a hook or a cron task has no `client`.
         */
        readonly client: ClientAddress | null
        /** `kv.limit` of the package (the same function). */
        readonly limit: typeof kv.limit
    }

    /**
     * Defines a function that a client calls by name (`client.call('<package>.<name>', args)`); it works only while the entry
     * module loads. `name` is `<package>.<name>`: the package part is the package of this module and the rest matches
     * `[a-z][a-zA-Z0-9]{0,63}`; a name that two `define` calls give refuses the bundle. `args` and the result are JSON; an
     * `undefined` result is `null`, and a result that JSON cannot write is a `server_error`. `scope` is `'write'` by
     * default. An API token needs the `read` scope for each call (the answer carries data), and a `'write'` function also
     * needs `write`; else the call gets `insufficient_scope`. A read through `ctx.db` needs `read`, and a write needs
     * `write`. The function runs as a route does (the same limit and the same places).
     */
    export const rpc: {
        define<Name extends `${string}.${string}`, Args, Result>(
            name: Name,
            handler: (args: Args, ctx: RpcContext) => Result | Promise<Result>,
            options?: { readonly scope?: 'read' | 'write' }
        ): RpcFunction<Name, Args, Awaited<Result>>
    }

    /** The context of a function rule of a channel. */
    export interface ChannelRuleContext {
        /** The user of the connection. */
        readonly user: User
        /** The key of the subscription (the text after the `:` of the channel), or null when it has none. */
        readonly key: string | null
        /** The rules of the user: each read of it is one that the user may make. `read` is a read with SQL as the user. */
        readonly db: CallerDb & ReadDb
    }

    /**
     * A rule of a channel: `'signedIn'` (each connection with a user), `{ row, can }` (the key is a row id of the collection
     * `row`, and the user passes when the `read` or the `update` rule of that row passes, also again after each commit that
     * changes what the rule reads), or a function (server code decides at the subscribe, or at the first publish of the
     * subscription; its answer holds for the life of the subscription). A function that throws, that does not give a
     * boolean or that runs past the call limit refuses.
     */
    export type ChannelRule =
        | 'signedIn'
        | { readonly row: `${string}/${string}`; readonly can: 'read' | 'update' }
        | ((ctx: ChannelRuleContext) => boolean | Promise<boolean>)

    /**
     * Channels: messages that the server does not store, from clients and from server code to the subscribers of a channel
     * and key (`<package>.<name>:<key>`).
     */
    export const channels: {
        /**
         * Defines a channel; it works only while the entry module loads. `name` is `<package>.<name>` as for `rpc.define`; a
         * name that two `define` calls give refuses the bundle. `subscribe` is required; with no `publish`, no client can
         * publish. `maxBytes` (1 to 65,536) bounds the JSON text of one message; `publishPerSecond` (1 to 50) bounds the
         * client publishes of one subscription. A value out of these bounds, or a `row` collection that the schema does not
         * have, refuses the bundle.
         */
        define(
            name: `${string}.${string}`,
            options: {
                readonly subscribe: ChannelRule
                readonly publish?: ChannelRule
                readonly maxBytes?: number
                readonly publishPerSecond?: number
            }
        ): void
        /** Publishes `data` (JSON) to the channel `<package>.<name>:<key>` of this package. */
        publish(channel: string, data: unknown): Promise<void>
    }

    /**
     * The next frame of a connection: `'line'` (up to LF; a CR before the LF is removed too), `{ bytes }` (exactly this
     * count of bytes) or `{ until }` (the lines up to a line equal to this text).
     */
    export type NextFrame = 'line' | { readonly bytes: number } | { readonly until: string }

    /** What a listener call gives back. Each member is optional. */
    export interface ListenerResult<S> {
        /** The new connection state. Absent: the state does not change. At most 64 KiB of JSON. */
        readonly state?: S
        /** The form of the next frame. Absent: `'line'`. */
        readonly next?: NextFrame
        /** True: the server sends what the call wrote, then closes the connection. */
        readonly close?: boolean
    }

    /** The context of a listener call. */
    export interface ListenerContext<S> {
        /** The name of the listener, `<package>.<name>`. */
        readonly listener: string
        /** An id of the connection, for logs. It is not secret. */
        readonly connection: string
        /** The address of the peer, as text. */
        readonly peer: { readonly address: string }
        /** The server name that the client gave in TLS, or null. Null on a plain listener. */
        readonly tls: { readonly serverName: string | null } | null
        /** The connection state. Null before the first call returns a state. */
        readonly state: S | null
        /** The user of the connection, after `authenticate`. Null before. */
        readonly user: Caller | null
        /** `db.as(user)`. It throws `unavailable_here` while `user` is null. */
        readonly db: CallerDb & ReadDb
        /** Full authority. */
        readonly admin: { readonly db: AdminDb }
        /**
         * Checks a bearer (an API token or an access token of part 1c). On success the connection has this user for each
         * later call, and the promise gives the user. On failure it throws `invalid_token`. A valid token with no `read`
         * scope throws `insufficient_scope`, and the connection keeps the user it had. `ctx.user` and `ctx.db` of the call
         * that authenticates do not change: they act for the new user from the next call on.
         */
        authenticate(token: string): Promise<Caller>
        /** Sends bytes to the peer (a text is sent as UTF-8). The promise resolves when the server took the bytes. */
        write(data: string | Uint8Array): Promise<void>
    }

    /** The definition of a listener. */
    export interface ListenerDefinition<S> {
        /** The port that the listener asks for, such as 993. The operator can give another one. */
        readonly port: number
        /** The longest line, in bytes, without its end. Default 8 KiB, at most 64 KiB. */
        readonly maxLine?: number
        /** The longest frame of the forms `bytes` and `until`, in bytes. Default 1 MiB, at most 8 MiB. */
        readonly maxFrame?: number
        /** The longest time with no complete frame, in ms. Default 5 minutes, at least 1 s, at most 1 hour. */
        readonly idleMs?: number
        /** Fixed bytes that the server sends before each close that it starts (busy, a limit, a swap, a stop); at most 512 bytes of UTF-8. */
        readonly closeReply?: string
        /** One call when a connection opens, before the first frame. It can write a greeting. */
        onConnect?(ctx: ListenerContext<S>): ListenerResult<S> | void | Promise<ListenerResult<S> | void>
        /** One call for each frame. */
        onFrame(frame: Uint8Array, ctx: ListenerContext<S>): ListenerResult<S> | void | Promise<ListenerResult<S> | void>
    }

    /**
     * Listeners: `define` works only while the entry module loads. `name` is `<package>.<name>`: the package part is the
     * package of this module, and the rest matches `[a-z][a-z0-9-]{0,31}`; a name that two `define` calls give refuses the
     * bundle, and a package has at most 16 listeners. The manifest must ask for the short name in `capabilities.listen`,
     * and the operator must grant it, else the bundle is refused (`capability_missing`). A listener accepts nothing until
     * the operator binds it (`listeners.bind`).
     */
    export const listeners: {
        define<S = unknown>(name: `${string}.${string}`, definition: ListenerDefinition<S>): void
    }

    /**
     * One entry of the core registry `ferrobase.audit`: a collection of this package that the audit log records. Each
     * commit that changes a record of the collection writes one row of the core collection `audit`, in the same
     * transaction, with the old and the new value of each field of `fields` that changed. A user reads the rows of a
     * record while that user can read the record; a superuser reads all rows.
     *
     * The server refuses the bundle at load (`audit_registration`) when `collection` is not a collection of this
     * package, when two entries name the same collection, when a field of `fields` or `redact` is not a field of the
     * collection, is a system column or occurs two times, when a field is in `fields` and in `redact`, when a field of
     * `fields` has a field read rule, when `fields` and `redact` together have 0 or more than 64 fields, or when
     * `parent` is not a required relation field of the collection, is in `redact`, has a field read rule (each reader of
     * a row reads its `parent`), points to a collection of another package, or points to a collection that each
     * signed-in user reads while not each user reads the record. An entry of a wrong shape (an unknown member, or a
     * member of a wrong type or value) refuses the bundle with `registry_value`. A bundle has at most 64 entries, for all
     * its packages together.
     */
    export interface AuditDecl {
        /** The short name of a collection of this package. */
        readonly collection: string
        /** The fields to record. `fields` can be empty when `redact` is not. */
        readonly fields: readonly string[]
        /**
         * The fields whose change is recorded with no value. The old and the new value of each one is the marker
         * `{ _redacted: true }`, so a row does not show the value, its length, or whether it is null. A create and a
         * delete write the marker for each redacted field; an update writes it only for a field that changed. A redacted
         * field can have a field read rule. Not given: no field.
         */
        readonly redact?: readonly string[]
        /**
         * A required relation field of the collection. After the record is deleted, its rows are readable by each user who
         * can read the row that this field names. Name a parent only when each user who reads the parent row can also read
         * the record: else the history of a deleted record goes to users who could not read the record. With no parent,
         * only a superuser and, with `readers: 'managers'`, each manager read the rows of a deleted record.
         */
        readonly parent?: string
        /**
         * Who reads the rows, besides a superuser. `'rule'` (the default): each user who can read the record (or, after
         * its delete, the parent row). `'managers'`: also each manager (a role that is in `auth.managerRoles` and in
         * `auth.roles`), for each row of the collection, also after the delete of the record. The server refuses the
         * bundle at load (`registry_value`) for any other value.
         */
        readonly readers?: 'rule' | 'managers'
    }

    /**
     * The registries of the server. The core declares `ferrobase.audit`. A Rust package of the server adds each of its
     * registries as a member, in its own declaration file (interface merging), with the type of the value of a data
     * registry or the function type of a function registry (`RegistryFunction`).
     */
    export interface Registries {
        /** The audit log of records (`AuditDecl`). */
        'ferrobase.audit': AuditDecl
    }

    /** The context of a function entry of a registry. */
    export interface RegistryContext {
        /** The name of the registry. */
        readonly registry: string
        /** The place of this entry among the entries of the registry, from 0. */
        readonly entry: number
        /** The user that the server acts for, or null. */
        readonly user: Caller | null
        /** Full authority, as in an `after` hook. */
        readonly db: AdminDb
        /** `db.as(user)`: the rules of `user`. Null when `user` is null. */
        readonly as: UserReadDb | null
    }

    /** A function entry of a registry. Its result must be JSON (own data properties only) that the registry accepts. */
    export type RegistryFunction<I, R> = (input: I, ctx: RegistryContext) => R | Promise<R>

    /**
     * Gives an entry to a registry of the server. It works only while the entry module loads. A name that the server does
     * not declare refuses the bundle (`unknown_registry`), so does a second entry of a registry of one entry
     * (`registry_conflict`) and a data value that its registry does not accept (`registry_value`).
     */
    export const registries: {
        provide<N extends keyof Registries & string>(name: N, value: Registries[N]): void
    }

    /**
     * The key-value store of the package. A key is 1 to 512 bytes of UTF-8; a value is JSON of at most 64 KiB. In a hook or
     * in `db.transaction` a set, a delete or a hit of `limit` is part of the transaction; outside, it is its own small write. A guard cannot
     * use it (`unavailable_here`).
     */
    export const kv: {
        /** The value of `key`, or null when no live row has it. */
        get<T = unknown>(key: string): Promise<T | null>
        /**
         * Sets the value of `key`; true when it set. `ttl` is in milliseconds, 1 to 30 days. With `ifAbsent` the row is set
         * only when no live row has the key (an expired row counts as absent).
         */
        set(key: string, value: unknown, options?: { readonly ttl?: number; readonly ifAbsent?: boolean }): Promise<boolean>
        /** Deletes the row of `key`; true when a live row was deleted. */
        delete(key: string): Promise<boolean>
        /**
         * A page of the live rows whose key starts with `prefix` and sorts after `after`, in key order; `limit` is 1 to 1,000
         * (the default). A page stops once its keys and values hold 4 MiB (it has at least one row): then, or when `limit`
         * ended it with rows left, `more` is true and `cursor` (the last key) is the `after` of the next page.
         */
        list<T = unknown>(options?: {
            readonly prefix?: string
            readonly after?: string
            readonly limit?: number
        }): Promise<{ key: string; value: T }[] & { readonly more: boolean; readonly cursor: string | null }>
        /**
         * One hit on the fixed-window counter `key` of the package. `key` is 1 to 512 bytes of UTF-8, `max` a whole number
         * from 1 to 1,000,000, `windowMs` a whole number of milliseconds from 1 to 30 days, `cost` a whole number from 0 to
         * 1,000,000 (default 1); a value out of its range is a `TypeError`. The first counted hit starts a window of
         * `windowMs`. A hit counts `cost` hits, and it counts only when the count of the window plus `cost` is at most
         * `max`. A refused hit counts nothing. A `cost` of 0 is a probe: it writes nothing and starts no window. A probe
         * gives `allowed: false` only when the count is above `max` (after a lower `max`); `remaining: 0` shows a full
         * window, so test `remaining` and not `allowed`. When the window ends, the next counted hit starts a new one.
         * Parallel hits never count more than `max`. In a hook or in `db.transaction` a hit is part of
         * the transaction, and a rollback takes it back: for an abuse limit, call it outside `db.transaction`. Also
         * `ctx.limit` of a route and of an RPC function.
         */
        limit(options: {
            readonly key: string
            readonly max: number
            readonly windowMs: number
            readonly cost?: number
        }): Promise<LimitAnswer>
    }

    /**
     * The answer of `kv.limit`. `allowed` is true when the hit counted. `remaining` is the hits that the window still
     * allows (for a refusal, the hits that the live window still allows, or `max` when no window is live). `retryAfterMs`
     * is, for a refusal, the milliseconds until the window ends; 0 when the hit counted, and 0 when `cost` is more than
     * `max`, because no window allows that hit.
     */
    export interface LimitAnswer {
        readonly allowed: boolean
        readonly remaining: number
        readonly retryAfterMs: number
    }

    /** A file that the files service of the server stores. */
    export interface StoredFile {
        readonly id: string
        readonly size: number
        /** The type that the server found in the first bytes, else the type that `put` was given, else `application/octet-stream`. */
        readonly type: string
        readonly name: string
        /** The time of the upload, in milliseconds. */
        readonly createdAt: number
    }

    /**
     * Files of the server (a `file` field holds the id of one). Each call acts with full authority and has no owner. Like
     * `fetch`, each call throws `unavailable_here` while the module loads, in a guard, a `before` or `beforeCommit` hook,
     * or a migration step, and in `db.transaction` (it waits on the disk and the writer), and on a server that has no data directory.
     */
    export const files: {
        /**
         * Stores a body (a string, bytes, a `Blob` or a `ReadableStream`) as an unattached file. A body over the limit of the
         * server (`files.maxUploadMb`) is `too_large`; a stream that fails is `upload_cut`, and no file is made. `name` is 1 to
         * 255 bytes with no control character (the default is `file`); `type` is only a claim (a `type/subtype` of at most 255
         * bytes, else an error): the bytes decide first. A call has a limited number of uploads and open files at one time
         * (as it has fetches), and the process shares the uploads of the upload route (`files.uploads`): the one past a limit is
         * `limit_exceeded`.
         */
        put(body: BodyInit, options?: { readonly name?: string; readonly type?: string }): Promise<StoredFile>
        /**
         * The row and the bytes of a file; `not_found` for no file. Read `body` to its end or cancel it.
         *
         * With `thumb` (`'200x200'`), `body` is the thumbnail of that size, and `file.type` (`image/webp`) and `file.size`
         * are those of the thumbnail. The sizes and errors are those of the thumbnail route, with no access check:
         * `not_found`, `thumb_unsupported`, `server_busy`, `read_only`, `server_error`.
         */
        get(id: string, options?: { readonly thumb?: string }): Promise<{ file: StoredFile; body: ReadableStream<Uint8Array> }>
        /**
         * A URL of the file, which works with no bearer: a signed URL for `minutes` (1 to 10,080, which is 7 days; the default
         * is `files.urlMinutes`, which the server holds to 1 to 10,080 at its start), or, for a file that a `public` field holds, the URL with no end. `not_found` for no file.
         */
        url(id: string, options?: { readonly minutes?: number }): Promise<string>
        /** Deletes an unattached file: true. `not_found` for no file, and `conflict` for a file that a record holds. */
        delete(id: string): Promise<true>
    }

    /**
     * An address of `mail.send`: a bare address (`ann@example.test`), or an address with a display name. An address is
     * ASCII. A name is 1 to 128 bytes of UTF-8 with no `"`, `<`, `>`, line break or hidden character, and no space at its
     * start, at its end or next to a space; a non-ASCII name, or a name that holds `=?`, is sent as an encoded word. A
     * hidden character is a control or format character (Unicode Cf), U+2028, U+2029, U+034F, U+115F, U+1160, U+2800,
     * U+3164, a variation selector or a tag character.
     */
    export type MailAddress = string | { readonly address: string; readonly name?: string }

    /**
     * An attachment of `mail.send`. `name` is the filename: 1 to 255 bytes with no `"`, `<`, `>`, `/`, `\`, line break or
     * hidden character, and no space at its start, at its end or next to a space; a filename that holds `=?` is sent in
     * the RFC 2231 form. `type` is a content type `token/token` of at most 127 bytes, with no parameters. `bytes` is the
     * content: the server reads only the bytes of the view, and the JS makes no copy of them.
     */
    export interface MailAttachment {
        readonly name: string
        readonly type: string
        readonly bytes: Uint8Array | ArrayBufferView | ArrayBuffer
    }

    /**
     * The value of the header `Auto-Submitted` (RFC 3834). `auto-generated` is the default. Use `no` only for a mail that a
     * person writes and sends through server code (a message of a user to another user).
     */
    export type MailAutoSubmitted = 'auto-generated' | 'auto-replied' | 'auto-forwarded' | 'no'

    /**
     * One header of the app. `name` is `X-` and then letters, digits or `-`, at most 64 bytes; it is not `X-Ferrobase-…`
     * and not a header that the server writes. `value` is 1 to 256 bytes of UTF-8 with no line break or hidden character;
     * a non-ASCII value, or a value that holds `=?`, is sent as encoded words.
     */
    export interface MailHeader {
        readonly name: string
        readonly value: string
    }

    /** The limits of `mail.send` on this server: the keys `mail.*` of the same names. */
    export interface MailLimits {
        /** The most recipients (`to`, `cc` and `bcc`) of one mail. */
        readonly maxRecipients: number
        /** The most attachments of one mail. */
        readonly maxAttachments: number
        /** The most bytes of all attachments of one mail, before encoding. */
        readonly maxAttachmentBytes: number
        /** The most bytes of one encoded mail. */
        readonly maxMessageBytes: number
        /** The most `mail.send` calls of the server in one minute. */
        readonly sendsPerMinute: number
        /** The most `mail.send` calls of one package in one minute (the resolved `mail.packageSendsPerMinute`). */
        readonly packageSendsPerMinute: number
    }

    /**
     * The options of `mail.send`. The content is either `template` with an optional `data`, or `subject` and `text` with an
     * optional `html`.
     */
    export interface MailSendOptions {
        /** One address or a list of them: at least one. */
        readonly to: MailAddress | readonly MailAddress[]
        readonly cc?: MailAddress | readonly MailAddress[]
        /** Only in the envelope of the mail: no header names a bcc address. */
        readonly bcc?: MailAddress | readonly MailAddress[]
        /** The `Reply-To` of this mail, in place of `mail.replyTo`. */
        readonly replyTo?: MailAddress
        /** The name of the sender, in place of the name of `mail.from`. The address of `mail.from` does not change. */
        readonly fromName?: string
        /** One line of at most 512 bytes. */
        readonly subject?: string
        /** At most 1 MiB. */
        readonly text?: string
        /** At most 1 MiB. */
        readonly html?: string
        /** The name of a template of the app in `mail/`, `[a-z][a-z0-9_-]{0,63}`; never a template of auth. */
        readonly template?: string
        /** The values of the template: a plain object of at most 64 KiB of JSON. */
        readonly data?: Record<string, unknown>
        /** At most `mail.maxAttachments` attachments of at most `mail.maxAttachmentBytes` bytes in all. */
        readonly attachments?: readonly MailAttachment[]
        /** The value of `Auto-Submitted`; `auto-generated` when absent. */
        readonly autoSubmitted?: MailAutoSubmitted
        /** One header of the app. */
        readonly header?: MailHeader
    }

    /** The answer of `mail.send`. */
    export interface MailSent {
        /** `smtp` when the server sends mail through an SMTP server, `capture` when it writes the mail to a file. */
        readonly transport: 'smtp' | 'capture'
        /** The SMTP code of the answer of the server, or null when the transport has none. */
        readonly code: number | null
        /** The number of recipients of the mail: `to`, `cc` and `bcc`. */
        readonly recipients: number
        /**
         * The addresses that the SMTP server refused while it took the mail for the others, in the order of the request
         * (`to`, then `cc`, then `bcc`). Empty when it refused none, and always empty for `capture`. Each of them got no
         * mail. A 4xx refusal is temporary: send to that address again later. A 5xx refusal is permanent: a new send to
         * that address fails again.
         */
        readonly refused: readonly string[]
    }

    /** The code of a `FerrobaseError` of `mail.send`. See `mail.send` for when each comes. */
    export type MailErrorCode =
        | 'invalid_request'
        | 'invalid_email'
        | 'not_found'
        | 'rate_limited'
        | 'too_many_recipients'
        | 'attachment_too_large'
        | 'limit_exceeded'
        | 'mail_refused'
        | 'mail_deferred'
        | 'mail_failed'
        | 'unavailable_here'

    /**
     * Mail of the server. Like `fetch`, a call throws `unavailable_here` while the module loads, in a guard, a `before` or
     * `beforeCommit` hook, or a migration step, and in `db.transaction` (it waits on the network), and on a server that has no mail service.
     */
    export const mail: {
        /**
         * Sends one mail from `mail.from` of the server to the recipients of `to`, `cc` and `bcc`. Each mail has the header
         * `X-Ferrobase-Origin: package/<name>` (the package of the caller) and `Auto-Submitted`. One call counts one mail in
         * `mail.sendsPerMinute` and one in `mail.packageSendsPerMinute` of its package (by default half of
         * `mail.sendsPerMinute`, at least 1), all or none, whatever its number of recipients. When the mails in flight fill
         * the memory budget of the server ((`mail.smtp.pool` + 1) × `mail.maxMessageBytes`), a call waits. A wrong type is a `TypeError` with no code. The codes
         * (`MailErrorCode`):
         * - `invalid_request`: a value that the checks refuse: an unknown option, an empty `to` list, one address two times in `to`,
         *   `cc` and `bcc` (case is ignored), a bad name, filename, type, subject or header, a text that is too large.
         * - `invalid_email`: an address of `to`, `cc`, `bcc` or `replyTo` that is not one bare address.
         * - `not_found`: no template of that name.
         * - `rate_limited`: over `mail.sendsPerMinute` or `mail.packageSendsPerMinute`; the message names the key.
         * - `too_many_recipients`: more recipients than `mail.maxRecipients` (or 500).
         * - `attachment_too_large`: more attachment bytes than `mail.maxAttachmentBytes` (or 25 MiB), or attachments that do
         *   not fit the memory of the call (raise `routeMemoryMb` of a route or rpc function).
         * - `limit_exceeded`: more attachments than `mail.maxAttachments` (or 50), a mail over `mail.maxMessageBytes`, or too
         *   many mails and fetches of the call in flight.
         * - `mail_refused`: the SMTP server refused the mail: a 5xx reply to MAIL, to DATA or to the end of the data, or
         *   each recipient refused with at least one 5xx. Do not try again.
         * - `mail_deferred`: the mail certainly did not go: a fault before or during the connect, TLS or AUTH (also a 5xx
         *   reply there and a refused password), a 4xx reply to MAIL, to DATA or to the end of the data, or each recipient refused with a
         *   4xx. A retry is safe.
         * - `mail_failed`: the outcome is unknown: the connection closed, failed or timed out after the whole mail was sent.
         *   A retry can send the mail two times.
         * - `unavailable_here`: not allowed in this place, or no mail service.
         */
        send(options: MailSendOptions): Promise<MailSent>
        /** The limits of `mail.send` on this server. It throws `unavailable_here` where `mail.send` throws it. */
        limits(): Promise<MailLimits>
    }

    /** The options of `push.send`: the devices (exactly one of `users` and `devices`) and the message. */
    export interface PushSendOptions {
        /** The ids of 1 to 100 users: each device of each user gets the message. */
        users?: string[]
        /** The ids of 1 to 500 devices (`_push_devices`). */
        devices?: string[]
        title?: string
        body?: string
        /** At most 64 pairs of texts; the key and value rules are those of the push services. */
        data?: Record<string, string>
        badge?: number
        sound?: string
        collapseKey?: string
        /**
         * 1 to 64 bytes of printable ASCII: a later push with the same tag replaces the shown one (Android
         * `notification.tag`, iOS `apns-collapse-id`). It needs a `title` or a `body`. With `collapseKey` also, iOS gets the tag.
         */
        tag?: string
        ttlSeconds?: number
    }

    /** The answer of `push.send`: `devices.length` is the number of devices that the call tried. */
    export interface PushSent {
        /** The devices that the push service took the message for. */
        readonly sent: number
        /** The devices that failed. */
        readonly failed: number
        /** The devices that the push service called invalid and that the call disabled. */
        readonly disabled: number
        /** Each device that the call tried, in the order in which the server read the devices. No entry holds a token. */
        readonly devices: ReadonlyArray<PushSentDevice>
    }

    /** One device of `PushSent`. */
    export interface PushSentDevice {
        /** The id of the device. */
        readonly id: string
        /** The id of its user. */
        readonly user: string
        readonly platform: 'ios' | 'android' | 'unknown'
        /** `gone`: the push service calls the token invalid. */
        readonly result: 'sent' | 'failed' | 'gone'
        /** `null` for `sent`; `unregistered` or `bad_token` for `gone`; the code of the failure for `failed`. */
        readonly reason: string | null
        /** True when this call disabled the device. */
        readonly disabled: boolean
    }

    /**
     * Push notifications of the server. Like `fetch`, a call throws `unavailable_here` while the module loads, in a guard,
     * a `before` or `beforeCommit` hook, or a migration step, and in `db.transaction` (it waits on the network), and on a server that has no push service. A value that the
     * checks refuse is `invalid_request`.
     */
    export const push: {
        /** Sends one message to the devices of `users` or to the `devices` (exactly one of the two). */
        send(options: PushSendOptions): Promise<PushSent>
        /**
         * Removes every device of `users` (1 to 100 ids), or the `devices` (1 to 500 ids): exactly one of the two.
         * `removed` is the number of devices that went. It is refused where `send` is.
         */
        removeDevices(options: { users: string[] } | { devices: string[] }): Promise<{ readonly removed: number }>
    }

    /** One part of a document that the output of a conversion does not keep. */
    export interface ConvertWarning {
        /** The part of the converter that wrote the warning. */
        target: string
        message: string
    }

    /**
     * File conversion on the server. Each conversion runs in a worker process with limits of memory, CPU time and wall
     * time, and with no network. A format name is 1 to 16 lower-case letters (`docx`, `pdf`, `html`, ...). Like `fetch`, a
     * call throws `unavailable_here` while the module loads, in a guard, a `before` or `beforeCommit` hook, or a
     * migration step, and in `db.transaction` (a conversion can take minutes), and on a server that has no convert service. A wrong type is a `TypeError`. An option that the
     * function does not have, and a model that is not JSON (a getter, a function, a cycle, a value that is not finite) or
     * that is nested deeper than 512 levels, are `invalid_request`. More than 8 calls in flight in one call (conversions,
     * fetches and mails together) is `limit_exceeded`. A format or a pair of formats that the converter does not support
     * is `unsupported_format`; no free worker within `convert.waitMs` (10 s by default), or by 1 s before the wall limit
     * of the call, is `server_busy`, which the call can catch; each other failure (a damaged
     * file, a limit, an input over 256 MiB) is `convert_failed`.
     *
     * The limits for server code: the input, the source and the output file are each at most 256 MiB; a larger output
     * is `convert_failed`. The JSON text of a model is at most 8 MiB in each direction: a `read` whose model is larger,
     * and a `write` whose model text is larger, are `convert_failed` with a fixed message. A call on a shared thread has
     * a memory limit of 16 MiB for all its values, so an output or a model that does not fit in it ends the call at its
     * memory limit. Convert a larger document with `file`, or in a Rust package, which has no 8 MiB model limit.
     */
    export const convert: {
        /** The file `bytes` of the format `from`, as a file of the format `to`. */
        file(bytes: Uint8Array, options: { from: string; to: string }): Promise<{ bytes: Uint8Array; warnings: ConvertWarning[] }>
        /**
         * With `store`, the output goes to the files service and not to the call, so it does not count against the memory
         * limit of the call. `file` is the answer of `files.put`, and the write has its authority, limits and errors. A
         * server with no files service is `unavailable_here`.
         */
        file(bytes: Uint8Array, options: { from: string; to: string; store: { name?: string } }): Promise<{ file: StoredFile; warnings: ConvertWarning[] }>
        /** The model of the document `bytes`. */
        read(bytes: Uint8Array, options: { format: 'docx' | 'xlsx' }): Promise<{ model: unknown; warnings: ConvertWarning[] }>
        /** The model `model` as a file; with `source`, written into that file, so that the parts that the model does not hold stay. */
        write(model: unknown, options: { format: 'docx' | 'xlsx'; source?: Uint8Array }): Promise<{ bytes: Uint8Array; warnings: ConvertWarning[] }>
        /** The text of the document `bytes`. */
        text(bytes: Uint8Array, options: { format: string }): Promise<{ text: string; warnings: ConvertWarning[] }>
    }

    /** The settings of this package (`pkg.<package>.<key>`, spec 7.3). They change at a restart. */
    export const config: {
        /**
         * The value of the setting `key` of this package: a text, an integer, a boolean, or a duration in ms. `undefined`
         * when it has no value and no default. Throws `config_unknown_key` for a key that the manifest does not declare.
         */
        get(key: string): string | number | boolean | undefined
    }

    /**
     * The secrets of this package (`pkg.<package>.<key>`). A stored secret changes at once: each call reads it again. A value from the env hides the stored secret and changes at a restart. It works in a
     * route, a job and an `after` run; not in a guard, a hook or a data step, and not while the module loads
     * (`unavailable_here`).
     */
    export const secrets: {
        /** The secret `key` of this package, or `null`. Rejects with `secret_unknown_key` for a key that the manifest does not declare. */
        get(key: string): Promise<string | null>
    }

    /**
     * Signed tokens for public routes: stateless (no table), so a token cannot be revoked before its end; a use that must be
     * revocable is a code (`codes`). The token is HMAC-SHA-256 signed with a key that the server holds and that server code
     * never sees. They work in a route, a job, a hook and `db.transaction`; not in a guard and not while the module loads
     * (`unavailable_here`). On a server that has no key, each throws `unavailable_here`. A master key rotation or a secrets
     * reset makes each token invalid (`invalid_token`).
     */
    export const tokens: {
        /**
         * The text of a signed token. `purpose` is 1 to 64 characters of `a-z 0-9 _ . : -`; `subject` is 1 to 256 bytes of
         * UTF-8; `data` is JSON of at most 2 KiB (default null); `ttl` is in milliseconds, 1 second to 30 days. A value out of
         * its limit is a `TypeError`. The text is at most 4 KiB.
         */
        sign(options: {
            readonly purpose: string
            readonly subject: string
            readonly data?: unknown
            readonly ttl: number
        }): Promise<string>
        /**
         * What a token holds, when `text` is a token of this server, of `purpose`, that has not ended. It throws a
         * `FerrobaseError` `invalid_token` (one fixed message, whatever the cause: the text, the MAC or the purpose) or
         * `token_expired`. `expiresAt` is the end of the token in milliseconds since the Unix epoch.
         */
        verify<T = unknown>(text: string, options: { readonly purpose: string }): Promise<{ subject: string; data: T; expiresAt: number }>
    }

    /**
     * One-time codes for public routes (a code that an e-mail or a message carries): the server keeps a keyed hash, never the
     * code. A code works one time, ends after 5 wrong tries, and ends at its `ttl`. They work outside `db.transaction` only:
     * in a transaction, a hook, a guard and while the module loads they throw `unavailable_here` (a code is not part of a
     * record write). On a server that has no key, each throws `unavailable_here`. A master key rotation or a secrets reset
     * makes each live code invalid (`invalid_code`); a code that was issued while the rotation committed can be dead when it
     * is given out.
     */
    export const codes: {
        /**
         * Makes a code. `id` names it (a ULID: send it with the code); `code` is the digits, to give to the person. `ttl` is
         * in milliseconds, 1 second to 1 hour; `digits` is 6 to 10 (6 when it is not given); `purpose` and `subject` are as
         * for `tokens.sign`. A value out of its limit is a `TypeError`.
         */
        issue(options: {
            readonly purpose: string
            readonly subject: string
            readonly ttl: number
            readonly digits?: number
        }): Promise<{ id: string; code: string }>
        /**
         * Makes an email-proof code and mails it: server code never sees the code. `subject` must be an email (else
         * `invalid_email`); the server keeps its normal form. `ttl` is 1 second to 15 minutes. The mail is plain text only.
         * `mail.text` holds `{code}` one time, as a word of its own: a space, a tab or a line end (or the start or end of the
         * text) is on each side of it, so no URL holds the code. The server puts the code there. `mail.subject` is one
         * line of 1 to 512 bytes. This works only in a route call (else `unavailable_here`). A redeem of the code in a route call proves
         * the email for that call only (for `ctx.auth`). Each issue counts in class K: by the email (5 in 15 minutes by
         * default) and by the client address; over the limit it is `rate_limited` and no mail goes. A value out of its
         * limit is a `TypeError`.
         */
        issue(options: {
            readonly purpose: string
            readonly subject: string
            readonly ttl: number
            readonly digits?: number
            readonly proof: 'email'
            readonly mail: { readonly subject: string; readonly text: string }
        }): Promise<{ id: string }>
        /**
         * The `subject` of the code, and the code is used. It throws a `FerrobaseError` `invalid_code` (one fixed message) for
         * each other case: no such `id`, another `purpose`, a wrong `code`, a used, ended or expired code, and a `code` that
         * is not 6 to 10 digits. In a route call, each redeem checks class T of the client address first (`rate_limited`),
         * and a wrong code of an email-proof code counts there.
         */
        redeem(options: { readonly id: string; readonly code: string; readonly purpose: string }): Promise<string>
    }

    /** The `yjs` field of one row. The field can be of another package. */
    export interface YjsTarget {
        readonly collection: string
        readonly id: string
        readonly field: string
    }

    /**
     * The payload of a `yjs.onAppend` job: the document, its sequence, and the sequence that the last run with no error
     * saw.
     */
    export interface YjsAppendPayload {
        readonly target: YjsTarget
        readonly seq: number
        readonly fromSeq: number
    }

    /** A kept version of a document. `createdBy` is `null` for a version of server code with full authority. */
    export interface YjsVersion {
        readonly id: string
        readonly seq: number
        readonly kind: string
        readonly label: string | null
        readonly createdBy: string | null
        readonly createdAt: number
    }

    /**
     * The documents of the `yjs` fields. In a route or a function a call checks the row rules of the caller (read for
     * `state` and `versions`, update for the others); in a job and a hook it has full authority. They work in a call only,
     * not while the module loads and not in a guard or a hook of a write (`unavailable_here`).
     */
    export const yjs: {
        /**
         * The full encoded state and its document sequence. With `seq`, the state at that sequence, when it is kept (else
         * `not_retained`).
         */
        state(target: YjsTarget, options?: { readonly seq?: number }): Promise<{ state: Uint8Array; seq: number }>
        /**
         * Appends one Yjs v1 update as new edits, and returns the new sequence. With `expectSeq`, it commits only at that
         * sequence (else `stale_revision` with `seq`). With `version`, the state before it is kept under that label.
         * An update over the slice size is applied as slices: a failure after the first one throws `partial_apply` with
         * `cause`, `seq`, `applied` and `slices`. In `db.transaction` such an update throws `update_too_large`.
         */
        apply(target: YjsTarget, update: Uint8Array, options?: { readonly expectSeq?: number; readonly version?: string }): Promise<number>
        /** Keeps the current state as a version. */
        createVersion(target: YjsTarget, options?: { readonly label?: string; readonly kind?: 'manual' | 'auto' }): Promise<{ id: string; seq: number }>
        /** The versions of the document, oldest first. */
        versions(target: YjsTarget): Promise<YjsVersion[]>
        /** Deletes a version. `false` when the document has no version with that id. */
        deleteVersion(target: YjsTarget, versionId: string): Promise<boolean>
        /** Keeps the current state, then makes the content equal to the version with new edits. Returns the new sequence. */
        restore(target: YjsTarget, versionId: string, options?: { readonly expectSeq?: number }): Promise<number>
        /**
         * A signed credential for one document. It holds while the row `share` exists (a row of this package) and until
         * `expiresAt` (milliseconds since the Unix epoch).
         */
        shareToken(options: {
            readonly document: YjsTarget
            readonly role: 'read' | 'edit'
            readonly share: { readonly collection: string; readonly id: string }
            readonly expiresAt: number
        }): Promise<string>
        /**
         * Registers the one after-append trigger of a `yjs` field of this package (`'<collection>.<field>'`), while the
         * entry module loads. `handler` runs as a job when no append came for `delayMs` (at least 1,000; default
         * `yjs.appendDelayMs`), and before the document parks. It runs at least one time for each append, one run at a
         * time for each document, and its own appends do not trigger it again. `ctx.payload` is its first argument.
         */
        onAppend(
            field: string,
            handler: (payload: YjsAppendPayload, ctx: JobContext<YjsAppendPayload>) => unknown,
            options?: { readonly delayMs?: number }
        ): void
    }

    /** The database with full authority. */
    export const db: AdminDb

    /**
     * True when the rules let `user` do `operation` on `record`. For `'update'`, `set` is the changed fields.
     * For `'create'`, `record` is the candidate record. For `'read'`, `'update'` and `'delete'`, only `record.id`
     * is used: the rules run on the stored record with that id (and for `'update'` on the stored record with
     * `set` on it), never on this copy. When no record has that id, the answer is `false`.
     */
    export function can<A extends Address>(
        user: User,
        operation: 'read' | Operation,
        collection: A,
        record: Readonly<Rec<NoInfer<A>>> | Readonly<New<NoInfer<A>>>,
        set?: Readonly<Partial<New<NoInfer<A>>>>
    ): Promise<boolean>

    /** As `can` (the same record is read), but it throws the forbidden error (`rule_denied`) when the answer is no. */
    export function authorize<A extends Address>(
        user: User,
        operation: 'read' | Operation,
        collection: A,
        record: Readonly<Rec<NoInfer<A>>> | Readonly<New<NoInfer<A>>>,
        set?: Readonly<Partial<New<NoInfer<A>>>>
    ): Promise<void>

    /**
     * User deletes as the user of the call: in a route call, a function of `rpc.define` and a listener call. The call needs
     * a user of a sign-in session; a call with no user, an API token and an impersonation session get `not_allowed`. In a
     * guard, a hook, an offboard hook, a seat rule, a transaction, a job, `after`, cron and a seed, each throws
     * `unavailable_here`. The answer is that of R44. The errors are those of R44 and R57: `not_allowed`,
     * `transfer_target_invalid`, `offboard_refused` (with `reason`), `offboard_failed`, `write_too_large`, `last_owner`,
     * `last_superuser`, `invalid_request`, `server_busy`.
     */
    export const auth: {
        readonly admin: {
            /**
             * Deletes the user `userId`. The user of the call must be a superuser, or a manager whose role is above the
             * target's role (never the own row, never a superuser). No step-up: the route owns the confirmation.
             */
            remove(
                userId: string,
                options?: { readonly transferTo?: string; readonly options?: Readonly<Record<string, unknown>>; readonly dryRun?: boolean }
            ): Promise<DeleteAnswer>
        }
        /**
         * Deletes the account of the user of the call (keep mode: no `transferTo`). The session of the call needs a fresh
         * step-up proof (`reauth_required` otherwise). The last owner and the last superuser cannot.
         */
        removeSelf(options?: { readonly options?: Readonly<Record<string, unknown>>; readonly dryRun?: boolean }): Promise<DeleteAnswer>
    }

    /**
     * The error of a primitive. `seq` is only on `written_not_sent`: the sequence of the commit of a write whose record
     * was not sent to the call.
     */
    export interface FerrobaseError extends Error {
        readonly name: 'FerrobaseError'
        readonly code: string
        readonly field?: string
        readonly reason?: string
        readonly seq?: number
    }

    /** The error that rejects a write: `throw reject('last_owner', 'A project needs one owner', { field: 'role' })`. */
    export function reject(code: string, message: string, options?: { readonly field?: string }): Error & {
        readonly code: 'rejected'
        readonly reason: string
        readonly field?: string
    }

    /**
     * Log events with the target `ferrobase::server_code`. `context` is a short dotted text, the same for one call site.
     * `extra` is logged as its JSON text, at most 8 KiB (longer text is cut, and the event has `extra_cut`); a value that
     * JSON cannot write is logged as `[not JSON: <reason>]` with `extra_invalid`. A log call never throws.
     */
    export const log: {
        debug(context: string, message: string, extra?: unknown): void
        info(context: string, message: string, extra?: unknown): void
        warn(context: string, message: string, extra?: unknown): void
        error(context: string, message: string, extra?: unknown): void
    }

    /**
     * A new ULID. In a job run, the next id of the run: each run of the job makes the same ids until the run diverges;
     * then the ids are random (spec section 11.4).
     */
    export function newId(): string

    /**
     * The size in bytes (UTF-8) of the JSON of `record[field]`, for a row that a hook got or any other object. A `json`
     * field of a hook row that no code read or set is measured by its stored text, with no parse; each other value by
     * `JSON.stringify`. A field that the record does not have is 0. Throws a `TypeError` for a `record` that is not an
     * object or a `field` that is not a string.
     */
    export function jsonBytes(record: object, field: string): number

    /**
     * The identity of the build that holds this code: the same values as `build` of `ferrobase:packages` (README "What
     * build.json holds"). Frozen; it works at load too.
     */
    export const build: BuildIdentity

    /**
     * `http.publicUrl` with its trailing `/`, for example for a link in a mail of a job or a hook. `null` in a check of the
     * server code and in a command with no server, so do not rely on it at load; read it in a call.
     */
    export function publicUrl(): string | null

    /**
     * True when the web origin `origin` is of the same site as `publicUrl()`: the same scheme and the same registrable
     * domain by the Public Suffix List (an IP address or `localhost` is its own site; the port does not count). False for
     * a text that is not a web origin and with no public URL. It works at load too.
     */
    export function isSameSite(origin: string): boolean

    /**
     * True when `pages.frameAncestors` accepts `origin` in its list: a web origin, not of the same site as the public URL
     * (here the scheme does not count), and not `http` when the public URL is `https`. False with no public URL. It works
     * at load too.
     */
    export function isAllowedFrameOrigin(origin: string): boolean

    // Only the declarations above with `export` are the module's exports.
    export {}
}
