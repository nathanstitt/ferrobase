import { describe, expect, expectTypeOf, it, vi } from 'vitest'
import {
    and,
    auditTarget,
    bool,
    collection,
    date,
    defineSchema,
    enumOf,
    eq,
    exists,
    extendUsers,
    ferrobaseSchema,
    ferrobaseTables,
    type FieldRef,
    file,
    type InferInsert,
    type InferRow,
    type RowRefs,
    gt,
    gte,
    inList,
    int,
    isNull,
    isSchema,
    isUsersExtension,
    json,
    lt,
    lte,
    ne,
    not,
    or,
    real,
    relation,
    MANAGER_ROLES_MARKER,
    type RuleExpr,
    type AnyRuleExpr,
    type CollectionDefinition,
    compileFilter,
    session,
    text,
    user,
    userOrManager,
    yjs,
} from '../src/schema.ts'
import { FerrobaseError } from '../src/protocol.ts'
import type { GroupField } from '../src/aggregate.ts'
import type { SearchOrderField } from '../src/search.ts'

/** The read rule of a private field of `users`: the user, or a manager (spec 1c, section 5.1). */
const PRIVATE = { _or: [{ id: { _eq: { _user: 'id' } } }, { _user: { role: { _in: ['$managerRoles'] } } }] }

/** The read rule of the group collections: a user whose role is not `guest`. */
const NOT_GUEST = { _user: { role: { _neq: 'guest' } } }

/** The write rule of the group collections: a manager. */
const MANAGERS = { _user: { role: { _in: ['$managerRoles'] } } }

/** The owner of a row of `app_passwords`: `user = _user.id`. */
const OWNER = { user: { _eq: { _user: 'id' } } }

/**
 * The compiled core schema: `users` with the fields and rules of spec 1c, section 5.1, the group collections, and
 * `app_passwords` (plan dav-1a, ruling 10): the owner reads and deletes, and no client creates or updates a row.
 */
const CORE_COMPILED = {
    formatVersion: 7,
    collections: {
        users: {
            fields: {
                name: { type: 'text', required: true, default: '' },
                role: { type: 'text', required: true, default: 'member', read: PRIVATE },
                email: { type: 'text', required: false, read: PRIVATE },
                username: { type: 'text', required: false, read: PRIVATE },
                email_verified: { type: 'bool', required: true, default: false, read: PRIVATE },
                disabled: { type: 'bool', required: true, default: false, read: PRIVATE },
                superuser: { type: 'bool', required: true, default: false, read: PRIVATE },
                // Spec 1c, section 6a (Q1): no field rule, so each signed-in user reads it, as `id` and `name`.
                deleted: { type: 'bool', required: true, default: false },
                // The package-sessions design, T3: the demo marker is private, as `role`.
                demo_package: { type: 'text', required: false, read: PRIVATE },
            },
            indexes: [{ fields: ['role', 'id'], unique: false }],
            rules: { read: {}, create: null, update: null, delete: null },
        },
        user_groups: {
            fields: { name: { type: 'text', required: true }, description: { type: 'text', required: false } },
            indexes: [{ fields: ['name'], unique: true }],
            rules: { read: NOT_GUEST, create: MANAGERS, update: MANAGERS, delete: MANAGERS },
        },
        group_members: {
            fields: {
                group_id: { type: 'relation', target: 'user_groups', onDelete: 'cascade', required: true },
                user: { type: 'relation', target: 'users', onDelete: 'cascade', required: true },
            },
            indexes: [
                { fields: ['group_id', 'user'], unique: true },
                { fields: ['user'], unique: false },
            ],
            rules: { read: NOT_GUEST, create: MANAGERS, update: MANAGERS, delete: MANAGERS },
        },
        app_passwords: {
            fields: {
                user: { type: 'relation', target: 'users', onDelete: 'cascade', required: true },
                name: { type: 'text', required: true },
                scopes: { type: 'text', required: true },
                created: { type: 'date', required: true },
                last_used: { type: 'date', required: false },
            },
            indexes: [{ fields: ['user'], unique: false }],
            rules: { read: OWNER, create: null, update: null, delete: OWNER },
        },
        audit: {
            fields: {
                at: { type: 'date', required: true },
                op: { type: 'enum', values: ['create', 'update', 'delete', 'event'], required: true },
                collection: { type: 'text', required: false },
                record: { type: 'text', required: false },
                parent: { type: 'text', required: false },
                actor_kind: { type: 'enum', values: ['user', 'system', 'cli', 'job'], required: true },
                actor: { type: 'text', required: false },
                changes: { type: 'json', required: false },
                kind: { type: 'text', required: false },
                detail: { type: 'json', required: false },
                package: { type: 'text', required: false },
            },
            indexes: [
                { fields: ['collection', 'record', 'at'], unique: false },
                { fields: ['collection', 'parent', 'at'], unique: false },
                { fields: ['at', '_seq', 'collection', 'op'], unique: false },
                { fields: ['collection', 'at', '_seq', 'id', 'op'], unique: false },
                { fields: ['actor', 'at', '_seq', 'collection'], unique: false },
                { fields: ['kind', 'at', '_seq'], unique: false },
            ],
            rules: { read: { _auditTarget: {} }, create: null, update: null, delete: null },
        },
    },
}

const notes = () =>
    defineSchema({
        notes: collection({
            fields: {
                title: text({ required: true }),
                private: bool({ default: false }),
                state: enumOf(['draft', 'done'], { default: 'draft' }),
                due: date(),
                owner: relation('users', { required: true, onDelete: 'cascade' }),
            },
            indexes: [{ fields: ['owner'] }, { fields: ['owner', 'title'], unique: true }],
            rules: {
                read: (note) => or(eq(note.private, false), eq(note.owner, user.id)),
                create: (note) => eq(note.owner, user.id),
                update: (note) => eq(note.owner, user.id),
                delete: (note) => eq(note.owner, user.id),
            },
        }),
    })

describe('compiled schema', () => {
    it('compiles the example of the spec, with the keys in a fixed order', () => {
        const expected = {
            formatVersion: 7,
            collections: {
                notes: {
                    fields: {
                        title: { type: 'text', required: true },
                        private: { type: 'bool', required: false, default: false },
                        state: { type: 'enum', values: ['draft', 'done'], required: false, default: 'draft' },
                        due: { type: 'date', required: false },
                        owner: { type: 'relation', target: 'users', onDelete: 'cascade', required: true },
                    },
                    indexes: [
                        { fields: ['owner'], unique: false },
                        { fields: ['owner', 'title'], unique: true },
                    ],
                    rules: {
                        read: {
                            _or: [{ private: { _eq: false } }, { owner: { _eq: { _user: 'id' } } }],
                        },
                        create: { owner: { _eq: { _user: 'id' } } },
                        update: { owner: { _eq: { _user: 'id' } } },
                        delete: { owner: { _eq: { _user: 'id' } } },
                    },
                },
            },
        }
        const { compiled } = notes()
        expect(compiled).toEqual(expected)
        expect(JSON.stringify(compiled)).toBe(JSON.stringify(expected))
    })

    it('compiles each field type with each option', () => {
        const { compiled } = defineSchema({
            all: collection({
                fields: {
                    a: text({ default: 'x', unique: true }),
                    b: int({ required: true, default: 3 }),
                    c: real({ default: 1.5 }),
                    d: bool({ required: true }),
                    e: date({ default: 0 }),
                    f: enumOf(['p', 'q'], { required: true }),
                    g: json<{ a: number }>({ default: { a: 1 } }),
                    h: json(),
                    i: relation('all'),
                    j: relation('users', { onDelete: 'setNull' }),
                    k: relation('users', { required: true, onDelete: 'restrict', unique: true }),
                },
            }),
        })
        expect(compiled.collections.all?.fields).toEqual({
            a: { type: 'text', required: false, default: 'x' },
            b: { type: 'int', required: true, default: 3 },
            c: { type: 'real', required: false, default: 1.5 },
            d: { type: 'bool', required: true },
            e: { type: 'date', required: false, default: 0 },
            f: { type: 'enum', values: ['p', 'q'], required: true },
            g: { type: 'json', required: false, default: { a: 1 } },
            h: { type: 'json', required: false },
            i: { type: 'relation', target: 'all', onDelete: 'restrict', required: false },
            j: { type: 'relation', target: 'users', onDelete: 'setNull', required: false },
            k: { type: 'relation', target: 'users', onDelete: 'restrict', required: true },
        })
        expect(Object.keys(compiled.collections.all?.fields.b ?? {})).toEqual(['type', 'required', 'default'])
        expect(Object.keys(compiled.collections.all?.fields.k ?? {})).toEqual(['type', 'target', 'onDelete', 'required'])
        expect(Object.keys(compiled.collections.all?.fields.f ?? {})).toEqual(['type', 'values', 'required'])
    })

    it('relation drain compiles to the key, and is left out when it is not true', () => {
        const { compiled } = defineSchema({
            folders: collection({ fields: {} }),
            links: collection({
                fields: {
                    folder: relation('folders', { onDelete: 'setNull', drain: true }),
                    other: relation('folders', { onDelete: 'setNull', drain: false }),
                    plain: relation('folders', { onDelete: 'setNull' }),
                },
            }),
        })
        expect(compiled.collections.links?.fields.folder).toEqual({
            type: 'relation',
            target: 'folders',
            onDelete: 'setNull',
            required: false,
            drain: true,
        })
        for (const name of ['other', 'plain']) {
            expect(new Set(Object.keys(compiled.collections.links?.fields[name] ?? {}))).toEqual(new Set(['type', 'target', 'onDelete', 'required']))
        }
    })

    it('drain on a relation that is not setNull, or on another field, throws with the text of the server', () => {
        const refusal = /^collection "links", field "folder": drain is only for a relation with onDelete setNull$/
        for (const onDelete of ['cascade', 'restrict'] as const) {
            const build = () =>
                defineSchema({
                    folders: collection({ fields: {} }),
                    links: collection({ fields: { folder: relation('folders', { onDelete, drain: true } as never) } }),
                })
            expect(build, onDelete).toThrow(refusal)
        }
        // The default of `onDelete` is `restrict`.
        expect(() =>
            defineSchema({
                folders: collection({ fields: {} }),
                links: collection({ fields: { folder: relation('folders', { drain: true } as never) } }),
            })
        ).toThrow(refusal)
        // A JS schema skips the types: the key on a field that is not a relation.
        const handMade = { compiled: { type: 'text', required: false, drain: true }, unique: false } as never
        expect(() => defineSchema({ links: collection({ fields: { folder: handMade } }) })).toThrow(refusal)
    })

    it('relation offboard reassign compiles to the key', () => {
        const { compiled } = defineSchema({
            tasks: collection({
                fields: {
                    assignee: relation('users', { offboard: 'reassign' }),
                    owner: relation('users', { required: true }),
                },
            }),
        })
        expect(compiled.collections.tasks?.fields.assignee).toEqual({
            type: 'relation',
            target: 'users',
            onDelete: 'restrict',
            required: false,
            offboard: 'reassign',
        })
        expect(new Set(Object.keys(compiled.collections.tasks?.fields.owner ?? {}))).toEqual(new Set(['type', 'target', 'onDelete', 'required']))
    })

    it('relation offboard reassign to the core address ferrobase/users compiles, also with a local users', () => {
        // The server reads `ferrobase/users` as the core collection, so it takes the option there.
        const { compiled } = defineSchema({ tasks: collection({ fields: { assignee: relation('ferrobase/users', { offboard: 'reassign' }) } }) })
        expect(compiled.collections.tasks?.fields.assignee).toEqual({
            type: 'relation',
            target: 'ferrobase/users',
            onDelete: 'restrict',
            required: false,
            offboard: 'reassign',
        })
        const local = defineSchema({
            users: collection({ fields: { title: text() } }),
            tasks: collection({ fields: { assignee: relation('ferrobase/users', { offboard: 'reassign' }) } }),
        })
        expect(local.compiled.collections.tasks?.fields.assignee).toEqual({
            type: 'relation',
            target: 'ferrobase/users',
            onDelete: 'restrict',
            required: false,
            offboard: 'reassign',
        })
    })

    it('offboard on a relation to another collection throws offboard_field_invalid', () => {
        const build = () =>
            defineSchema({
                notes: collection({ fields: { title: text() } }),
                tasks: collection({ fields: { note: relation('notes', { offboard: 'reassign' } as never) } }),
            })
        expect(build).toThrow(/^offboard_field_invalid: collection "tasks", field "note": /)
        const local = () =>
            defineSchema({
                users: collection({ fields: { title: text() } }),
                tasks: collection({ fields: { assignee: relation('users', { offboard: 'reassign' }) } }),
            })
        expect(local).toThrow(/^offboard_field_invalid: collection "tasks", field "assignee": /)
    })

    it('offboard with another value or on a field that is not a relation throws offboard_field_invalid', () => {
        // A JS schema has no types, so the run-time check is the only guard.
        const keep = () => defineSchema({ tasks: collection({ fields: { assignee: relation('users', { offboard: 'keep' } as never) } }) })
        expect(keep).toThrow(/^offboard_field_invalid: collection "tasks", field "assignee": unknown offboard "keep"; use reassign$/)
        // text() never copies the key, so the spec is made by hand, as a JS schema can.
        const handMade = { compiled: { type: 'text', required: false, offboard: 'reassign' }, unique: false } as never
        const notRelation = () => defineSchema({ tasks: collection({ fields: { title: handMade } }) })
        expect(notRelation).toThrow(/^offboard_field_invalid: collection "tasks", field "title": .*this field is not a relation$/)
    })

    it('compiles a file field with each option, and with none', () => {
        const { compiled } = defineSchema({
            notes: collection({
                fields: {
                    photo: file({ required: true, public: true, maxBytes: 1000, types: ['image/*'], thumbs: ['200x200'] }),
                    doc: file(),
                },
            }),
        })
        expect(compiled.formatVersion).toBe(7)
        expect(compiled.collections.notes?.fields.photo).toEqual({
            type: 'file',
            required: true,
            public: true,
            maxBytes: 1000,
            types: ['image/*'],
            thumbs: ['200x200'],
        })
        expect(Object.keys(compiled.collections.notes?.fields.doc ?? {})).toEqual(['type', 'required', 'public', 'maxBytes', 'types', 'thumbs'])
        expect(compiled.collections.notes?.fields.doc).toEqual({ type: 'file', required: false, public: false, maxBytes: null, types: [], thumbs: [] })
    })

    it('compiles maxBytes of a text field, and no key with no value', () => {
        const { compiled } = defineSchema({ notes: collection({ fields: { short: text({ maxBytes: 10 }), long: text() } }) })
        expect(compiled.collections.notes?.fields.short).toEqual({ type: 'text', required: false, maxBytes: 10 })
        expect(Object.keys(compiled.collections.notes?.fields.long ?? {})).toEqual(['type', 'required'])
    })

    it('compiles maxBytes of a json field, and no key with no value', () => {
        const { compiled } = defineSchema({ notes: collection({ fields: { short: json({ maxBytes: 10 }), long: json() } }) })
        expect(compiled.collections.notes?.fields.short).toEqual({ type: 'json', required: false, maxBytes: 10 })
        expect(Object.keys(compiled.collections.notes?.fields.long ?? {})).toEqual(['type', 'required'])
    })

    it.each([
        ['text', (maxBytes: number) => text({ maxBytes })],
        ['json', (maxBytes: number) => json({ maxBytes })],
    ])('refuses a maxBytes of a %s field that is not an integer from 1 to 16 MiB', (_kind, field) => {
        const build = (maxBytes: number) => () => defineSchema({ notes: collection({ fields: { body: field(maxBytes) } }) })
        for (const maxBytes of [0, 1.5, -1, 16_777_217, Number.MAX_SAFE_INTEGER, Number.NaN, '10' as never, null as never]) {
            expect(build(maxBytes), String(maxBytes)).toThrow(/^collection "notes", field "body": maxBytes must be an integer from 1 to 16777216$/)
        }
        expect(build(16_777_216)).not.toThrow()
    })

    it('turns unique: true on a field into an index, after the declared indexes, in field order', () => {
        const { compiled } = defineSchema({
            people: collection({
                fields: { email: text({ unique: true }), name: text(), handle: text({ unique: true }) },
                indexes: [{ fields: ['name'] }],
            }),
        })
        expect(compiled.collections.people?.indexes).toEqual([
            { fields: ['name'], unique: false },
            { fields: ['email'], unique: true },
            { fields: ['handle'], unique: true },
        ])
    })

    it('compiles a missing rule to null and a collection with no options to empty indexes', () => {
        const { compiled } = defineSchema({ bare: collection({ fields: { a: text() } }) })
        expect(compiled.collections.bare).toEqual({
            fields: { a: { type: 'text', required: false } },
            indexes: [],
            rules: { read: null, create: null, update: null, delete: null },
        })
    })

    it('keeps collections and fields in declaration order', () => {
        const { compiled } = defineSchema({
            zeta: collection({ fields: { b: text(), a: text() } }),
            alpha: collection({ fields: { z: text() } }),
        })
        expect(Object.keys(compiled.collections)).toEqual(['zeta', 'alpha'])
        expect(Object.keys(compiled.collections.zeta?.fields ?? {})).toEqual(['b', 'a'])
    })

    it('does not validate names, relation targets or default types: Rust does', () => {
        const { compiled } = defineSchema({
            'Bad Name': collection({ fields: { 'Also-Bad': relation('nowhere', { default: 5 as never }) } }),
        })
        expect(compiled.collections['Bad Name']?.fields['Also-Bad']).toEqual({
            type: 'relation',
            target: 'nowhere',
            onDelete: 'restrict',
            required: false,
            default: 5,
        })
    })
})

describe('rules', () => {
    it('calls a rule one time with a proxy that gives { field: name }, id included', () => {
        const rule = vi.fn((row: Record<'id' | 'title', FieldRef<'ordered'>>) => eq(row.id, row.title))
        const { compiled } = defineSchema({ n: collection({ fields: { title: text() }, rules: { read: rule } }) })
        expect(rule).toHaveBeenCalledTimes(1)
        expect(compiled.collections.n?.rules.read).toEqual({ id: { _eq: { _field: 'title' } } })
    })

    it('lets a row own the id: eq(row.id, user.id)', () => {
        const { compiled } = defineSchema({
            users2: collection({ fields: {}, rules: { read: (row) => eq(row.id, user.id) } }),
        })
        expect(compiled.collections.users2?.rules.read).toEqual({ id: { _eq: { _user: 'id' } } })
    })

    // The trees of the builder stay inside the client; one side is a user value, because two literals are refused.
    it('builds every operator and wraps literals', () => {
        expect(eq('a', user.role)).toEqual({ eq: [{ value: 'a' }, { user: 'role' }] })
        expect(ne(null, user.id)).toEqual({ ne: [{ value: null }, { user: 'id' }] })
        expect(lt(1, user.role)).toEqual({ lt: [{ value: 1 }, { user: 'role' }] })
        expect(lte(user.role, 2)).toEqual({ lte: [{ user: 'role' }, { value: 2 }] })
        expect(gt(1, user.id)).toEqual({ gt: [{ value: 1 }, { user: 'id' }] })
        expect(gte(user.id, 2)).toEqual({ gte: [{ user: 'id' }, { value: 2 }] })
        expect(and(eq(user.role, 1), not(eq(2, user.role)))).toEqual({
            and: [{ eq: [{ user: 'role' }, { value: 1 }] }, { not: { eq: [{ value: 2 }, { user: 'role' }] } }],
        })
        expect(user.id).toEqual({ user: 'id' })
        expect(user.role).toEqual({ user: 'role' })
    })

    it('throws, naming the collection and the field, when a rule reads a field that does not exist', () => {
        expect(() =>
            defineSchema({
                notes: collection({
                    fields: { title: text() },
                    rules: { read: (row) => eq((row as unknown as { missing: FieldRef<'ordered'> }).missing, 1) },
                }),
            })
        ).toThrow(/notes.*read.*missing|notes.*missing/s)
    })
})

describe('operators that a field type does not allow', () => {
    // The type is too wide on purpose: the types would refuse these rules, and the builder must refuse them at run time too.
    type Row = Record<'id' | 'title' | 'private' | 'state' | 'owner' | 'due' | 'data', FieldRef<'ordered'>>
    const build = (rule: (row: Row) => ReturnType<typeof eq>) =>
        defineSchema({
            things: collection({
                fields: {
                    title: text(),
                    private: bool(),
                    state: enumOf(['a', 'b']),
                    owner: relation('users'),
                    due: date(),
                    data: json(),
                },
                rules: { update: rule as never },
            }),
        })

    it('refuses an ordering operator on a bool, enum or relation field, and names the collection, rule, field and operator', () => {
        expect(() => build((row) => lt(row.private, true))).toThrow(/collection "things": the update rule compares the bool field "private" with "lt"/)
        expect(() => build((row) => gte('a', row.state))).toThrow(/collection "things": the update rule compares the enum field "state" with "gte"/)
        expect(() => build((row) => or(eq(row.title, 'x'), gt(row.owner, 'x')))).toThrow(
            /collection "things": the update rule compares the relation field "owner" with "gt"/
        )
    })

    it('refuses an ordering operator on a file field as on a relation field', () => {
        const withFile = (rule: (row: Record<'photo', FieldRef<'ordered'>>) => ReturnType<typeof eq>) =>
            defineSchema({ things: collection({ fields: { photo: file() }, rules: { update: rule as never } }) })
        expect(() => withFile((row) => gt(row.photo, 'x'))).toThrow(/collection "things": the update rule compares the file field "photo" with "gt"/)
    })

    it('refuses a null literal with an ordering operator; isNull and not(isNull) are _is_null', () => {
        expect(() => build((row) => lte(row.due, null as never))).toThrow(/collection "things": the update rule compares null with "lte"; use isNull\(x\), or not\(isNull\(x\)\)$/)
        expect(build((row) => and(isNull(row.due), not(isNull(row.title)))).compiled.collections.things?.rules.update).toEqual({
            _and: [{ due: { _is_null: true } }, { title: { _is_null: false } }],
        })
    })

    it('refuses a json field in any comparison', () => {
        expect(() => build((row) => eq(row.data, 1))).toThrow(/collection "things": the update rule compares the json field "data" with "eq"/)
        expect(() => build((row) => not(ne(1, row.data)))).toThrow(/the json field "data" with "ne"/)
        expect(() => build((row) => lt(row.data, 1))).toThrow(/the json field "data" with "lt"/)
    })

    it('allows ordering on text, date, id and user.id', () => {
        expect(() => build((row) => and(lt(row.title, 'm'), gt(row.due, 0), gte(row.id, user.id)))).not.toThrow()
    })
})

describe('operands and expressions', () => {
    const note = (): { title: FieldRef<'ordered'> } => {
        let row: { title: FieldRef<'ordered'> } | undefined
        defineSchema({
            n: collection({
                fields: { title: text() },
                rules: {
                    read: (r) => {
                        row = r
                        return eq(r.title, 1)
                    },
                },
            }),
        })
        return row as { title: FieldRef<'ordered'> }
    }

    it('freezes the user marker', () => {
        expect(Object.isFrozen(user)).toBe(true)
        expect(Object.isFrozen(user.id)).toBe(true)
        expect(Object.isFrozen(user.role)).toBe(true)
    })

    it('refuses an operand that is not a scalar, a field reference or the user marker, and names the helper', () => {
        const row = note()
        expect(() => eq(row.title, undefined as never)).toThrow(/eq.*undefined/)
        expect(() => ne(row.title, (() => 1) as never)).toThrow(/ne/)
        expect(() => lt(row.title, Symbol('s') as never)).toThrow(/lt/)
        expect(() => lte(row.title, 1n as never)).toThrow(/lte/)
        expect(() => gt(row.title, Number.NaN)).toThrow(/gt/)
        expect(() => gte(Number.POSITIVE_INFINITY, 1)).toThrow(/gte/)
        expect(() => eq(row.title, { field: 'x' } as never)).toThrow(/eq/)
        expect(() => eq(row.title, { user: 'id' } as never)).toThrow(/eq/)
        expect(() => eq(row.title, {} as never)).toThrow(/eq/)
    })

    it('refuses an expression that the helpers did not make', () => {
        const good = eq(user.role, 1)
        expect(() => and(good, { eq: [{ value: 1 }, { value: 1 }] } as never)).toThrow(/and/)
        expect(() => or(undefined as never)).toThrow(/or/)
        expect(() => not({ not: good } as never)).toThrow(/not/)
        expect(and(good, not(good))).toEqual({ and: [good, { not: good }] })
    })
})

describe('names that a plain object cannot carry', () => {
    it('throws for a collection named __proto__, with the name', () => {
        expect(() => defineSchema({ ['__proto__']: collection({ fields: {} }) })).toThrow(/"__proto__"/)
    })

    it('throws for a field named __proto__, with the name', () => {
        expect(() => defineSchema({ n: collection({ fields: { ['__proto__']: text() } }) })).toThrow(/"__proto__"/)
    })
})

describe('rule proxy and rule results', () => {
    it('gives undefined for then and toJSON, and lists the valid fields in the error for another unknown key', () => {
        let seen: Record<string, unknown> = {}
        defineSchema({
            n: collection({
                fields: { title: text() },
                rules: {
                    read: (row) => {
                        seen = row as unknown as Record<string, unknown>
                        return eq(row.id, 1)
                    },
                },
            }),
        })
        expect(seen.then).toBeUndefined()
        expect(seen.toJSON).toBeUndefined()
        expect(() => seen.constructor).toThrow(/"constructor".*id, title/)
    })

    it('gives a field reference for then and toJSON when the collection declares a field of that name', () => {
        let seen: Record<string, unknown> = {}
        defineSchema({
            n: collection({
                fields: { then: text(), toJSON: text() },
                rules: {
                    read: (row) => {
                        seen = row as unknown as Record<string, unknown>
                        return eq(row.id, 1)
                    },
                },
            }),
        })
        expect(seen.then).toEqual({ field: 'then' })
        expect(seen.toJSON).toEqual({ field: 'toJSON' })
    })

    it('throws when a rule returns something that is not an expression', () => {
        expect(() => defineSchema({ notes: collection({ fields: {}, rules: { read: () => true as never } }) })).toThrow(
            /collection \"notes\": the read rule must return an expression/
        )
        expect(() => defineSchema({ notes: collection({ fields: {}, rules: { update: (row) => row as never } }) })).toThrow(
            /collection \"notes\": the update rule must return an expression/
        )
        expect(() => defineSchema({ notes: collection({ fields: {}, rules: { delete: (() => undefined) as never } }) })).toThrow(
            /collection \"notes\": the delete rule must return an expression/
        )
    })
})

describe('defineSchema', () => {
    it('refuses one collection definition under two names, naming both', () => {
        const shared = collection({ fields: { a: text() } })
        expect(() => defineSchema({ first: shared, second: shared })).toThrow(/"first".*"second"/)
    })

    it('accepts one collection definition in two separate schemas', () => {
        const shared = collection({ fields: { a: text() } })
        expect(defineSchema({ one: shared }).compiled.collections.one).toEqual(defineSchema({ two: shared }).compiled.collections.two)
    })

    it('gives compiled and one handle for each collection, by name and under collections', () => {
        const schema = notes()
        expect(schema.notes.name).toBe('notes')
        expect(schema.notes.compiled).toBe(schema.compiled.collections.notes)
        expect(schema.collections.notes).toBe(schema.notes)
    })

    it('refuses the reserved collection names compiled and collections', () => {
        expect(() => defineSchema({ compiled: collection({ fields: {} }) })).toThrow(/"compiled".*reserved/)
        expect(() => defineSchema({ collections: collection({ fields: {} }) })).toThrow(/"collections".*reserved/)
    })

    it('marks its result so that isSchema can tell it from a look-alike', () => {
        const schema = notes()
        expect(isSchema(schema)).toBe(true)
        expect(isSchema({ compiled: schema.compiled, collections: schema.collections })).toBe(false)
        expect(isSchema({ ...schema })).toBe(false)
        expect(isSchema(JSON.parse(JSON.stringify(schema)))).toBe(false)
        for (const value of [undefined, null, 5, 'schema', [], () => schema]) {
            expect(isSchema(value)).toBe(false)
        }
    })
})

// ---- Part 1b: inList, isNull, user.role, exists, field rules ----

type AnyRow = Record<'id' | 'title' | 'state' | 'n' | 'owner' | 'data' | 'project', FieldRef<'ordered'>>

/** One collection `things` with a field of each kind, and the given rules (typed wide: the run-time checks are under test). */
const things = (rules: Record<string, (row: AnyRow) => RuleExpr>) =>
    defineSchema({
        things: collection({
            fields: {
                title: text(),
                state: enumOf(['draft', 'done']),
                n: int(),
                owner: relation('users'),
                data: json(),
            },
            rules: rules as never,
        }),
    })

describe('inList and isNull', () => {
    it('compiles inList with several literals and with an empty list', () => {
        const { compiled } = things({
            read: (row) => inList(row.state, ['draft', 'done']),
            create: (row) => inList(row.n, [1, 2]),
            update: (row) => inList(row.title, []),
        })
        expect(compiled.collections.things?.rules.read).toEqual({ state: { _in: ['draft', 'done'] } })
        expect(compiled.collections.things?.rules.create).toEqual({ n: { _in: [1, 2] } })
        expect(compiled.collections.things?.rules.update).toEqual({ title: { _in: [] } })
    })

    it('allows 100 literals and refuses 101, naming the limit', () => {
        const hundred = Array.from({ length: 100 }, (_, i) => i)
        expect(() => things({ read: (row) => inList(row.n, hundred) })).not.toThrow()
        expect(() => things({ read: (row) => inList(row.n, [...hundred, 100]) })).toThrow(/inList.*101.*100/)
    })

    it('takes a user value as the first argument in a rule', () => {
        const { compiled } = things({ read: () => inList(user.role, ['owner', 'admin']), update: () => inList(user.id, []) })
        expect(compiled.collections.things?.rules.read).toEqual({ _user: { role: { _in: ['owner', 'admin'] } } })
        expect(compiled.collections.things?.rules.update).toEqual({ _user: { id: { _in: [] } } })
    })

    it('refuses a first argument that is not a field or a user value, and a literal that is not a scalar', () => {
        expect(() => inList('x' as never, ['x'])).toThrow(/inList/)
        expect(() => inList({ user: 'id' } as never, ['x'])).toThrow(/inList/)
        expect(() => things({ read: (row) => inList(row.n, [{} as never]) })).toThrow(/inList/)
        expect(() => things({ read: (row) => inList(row.n, 'abc' as never) })).toThrow(/inList/)
    })

    it('refuses a hole in the list of inList, naming the collection and rule', () => {
        // `.map` skips a hole, so the builder must see it as undefined.
        for (const values of [[, 'done'], ['draft', , 'done'], ['draft', ,], new Array(2)]) {
            expect(() => things({ read: (row) => inList(row.state, values as never) }), String(values.length)).toThrow(
                /collection "things": the read rule: inList: a literal must be a string, a finite number, a boolean or null; got undefined/
            )
        }
    })

    it('refuses an undefined argument of and and or', () => {
        expect(() => things({ read: (row) => and(eq(row.n, 1), undefined as never) })).toThrow(/and: an argument must be an expression/)
        expect(() => things({ read: (row) => or(...([, eq(row.n, 1)] as never[])) })).toThrow(/or: an argument must be an expression/)
    })

    it('refuses a hole that a changed expression puts in a list of the tree', () => {
        const holeIn = (list: unknown[], index: number) => {
            delete list[index]
        }
        const cases: ((row: AnyRow) => ReturnType<typeof eq>)[] = [
            (row) => {
                const expr = and(eq(row.n, 1), eq(row.n, 2))
                holeIn((expr as { and: unknown[] }).and, 0)
                return expr
            },
            (row) => {
                const expr = or(eq(row.n, 1), eq(row.n, 2))
                holeIn((expr as { or: unknown[] }).or, 1)
                return expr
            },
            (row) => {
                const expr = inList(row.n, [1, 2])
                holeIn((expr as { in: [unknown, unknown[]] }).in[1], 0)
                return expr
            },
            (row) => {
                const expr = eq(row.n, 1)
                holeIn((expr as { eq: unknown[] }).eq, 1)
                return expr
            },
        ]
        for (const read of cases) {
            expect(() => things({ read })).toThrow(/collection "things": the read rule has a part that is not an expression/)
        }
    })

    it('refuses a json field in inList, naming the collection and rule', () => {
        expect(() => things({ delete: (row) => inList(row.data, [1]) })).toThrow(/collection "things": the delete rule compares the json field "data" with "in"/)
    })

    it('compiles isNull as its own node: _is_null true, and not of it _is_null false', () => {
        expect(isNull(user.role)).toEqual({ isNull: { user: 'role' } })
        const { compiled } = things({ read: (row) => isNull(row.n), update: (row) => not(isNull(row.title)), delete: () => isNull(user.id) })
        expect(compiled.collections.things?.rules.read).toEqual({ n: { _is_null: true } })
        expect(compiled.collections.things?.rules.update).toEqual({ title: { _is_null: false } })
        expect(compiled.collections.things?.rules.delete).toEqual({ _user: { id: { _is_null: true } } })
        expect(() => things({ read: () => isNull(null) })).toThrow(
            /^collection "things": the read rule uses isNull of a value that is not a field, a user value or a session value$/
        )
    })
})

/** The read rule of `things` in the compiled schema. */
const compiledRead = (read: (row: AnyRow) => RuleExpr) => things({ read }).compiled.collections.things?.rules.read

describe('a null literal in a rule', () => {
    it.each([
        ['eq', (row: AnyRow) => eq(row.title, null)],
        ['ne', (row: AnyRow) => ne(row.title, null)],
        ['eq', (row: AnyRow) => eq(null, row.title)],
        ['ne', (row: AnyRow) => not(ne(row.title, null))],
        ['lt', (row: AnyRow) => lt(row.title, null as never)],
        ['gte', (row: AnyRow) => gte(null as never, row.n)],
    ])('a rule with %s and null is refused with the isNull hint', (operator, read) => {
        expect(() => things({ read })).toThrow(`collection "things": the read rule compares null with "${operator}"; use isNull(x), or not(isNull(x))`)
    })

    it('a rule with inList and null, and an exists pair with null, are refused, each with its hint', () => {
        expect(() => things({ update: (row) => inList(row.title, ['a', null] as never) })).toThrow(
            'collection "things": the update rule uses inList: the list holds null; use isNull(x), or not(isNull(x))'
        )
        // A pair has no test for null, so its hint does not name isNull.
        expect(() => withMembers(() => exists(members, (m) => eq(m.role, null)))).toThrow(
            'collection "notes": the read rule uses exists: a pair cannot hold a null literal: compare with a field of the row or a user value'
        )
        expect(() => withMembers((note) => exists(members, (m) => and(eq(m.project, note.project), eq(null, m.role))))).toThrow(
            'exists: a pair cannot hold a null literal: compare with a field of the row or a user value'
        )
    })

    it('the builders still accept null, for the filter of an aggregate; isNull and not(isNull) compile to _is_null', () => {
        expect(eq(user.id, null)).toEqual({ eq: [{ user: 'id' }, { value: null }] })
        expect(compiledRead((row) => isNull(row.title))).toEqual({ title: { _is_null: true } })
        expect(compiledRead((row) => not(isNull(row.title)))).toEqual({ title: { _is_null: false } })
        expect(compiledRead(() => isNull(user.id))).toEqual({ _user: { id: { _is_null: true } } })
    })
})

describe('user.role', () => {
    it('compiles user.role', () => {
        const { compiled } = things({ read: (row) => and(eq(user.role, 'admin'), eq(row.owner, user.id)) })
        expect(compiled.collections.things?.rules.read).toEqual({
            _and: [{ _user: { role: { _eq: 'admin' } } }, { owner: { _eq: { _user: 'id' } } }],
        })
    })

    it('refuses another user value: it reads as undefined', () => {
        const name = (user as unknown as Record<string, unknown>).name
        expect(name).toBeUndefined()
        expect(() => things({ read: () => eq(name as never, 'x') })).toThrow(/eq.*undefined/)
    })
})

const members = collection({
    fields: {
        project: relation('projects', { required: true }),
        user: relation('users', { required: true }),
        role: text(),
        meta: json(),
    },
    rules: { read: (m) => eq(m.user, user.id) },
})

/** `notes` with the given read rule, in a schema with `members`. */
const withMembers = (read: (note: AnyRow) => ReturnType<typeof eq>, extra: Record<string, ReturnType<typeof collection>> = {}) =>
    defineSchema({
        members,
        notes: collection({
            fields: { project: relation('projects', { required: true }), title: text(), data: json() },
            rules: { read: read as never },
        }),
        ...extra,
    })

describe('exists', () => {
    it('compiles one pair and an and of pairs, with each operand form on the side of the row', () => {
        const one = withMembers((note) => exists(members, (m) => eq(m.project, note.project)))
        expect(one.compiled.collections.notes?.rules.read).toEqual({
            _exists: { _collection: 'members', _on: { project: { _field: 'project' } } },
        })
        // A field of the other collection is a key of `_on`, so it can stand in one pair only: the literal goes in a second exists.
        const all = withMembers((note) =>
            and(
                exists(members, (m) => and(eq(m.project, note.project), eq(m.user, user.id), eq(m.role, user.role))),
                exists(members, (m) => eq(m.role, 'owner'))
            )
        )
        expect(all.compiled.collections.notes?.rules.read).toEqual({
            _and: [
                { _exists: { _collection: 'members', _on: { project: { _field: 'project' }, user: { _user: 'id' }, role: { _user: 'role' } } } },
                { _exists: { _collection: 'members', _on: { role: 'owner' } } },
            ],
        })
        expect(() => withMembers(() => exists(members, (m) => and(eq(m.role, user.role), eq(m.role, 'owner'))))).toThrow(
            /collection "notes": the read rule has no JSON form: an exists names the field "role" of the other collection twice/
        )
    })

    it('puts the field of the other collection first when it is on the right', () => {
        const { compiled } = withMembers((note) => exists(members, (m) => and(eq(note.project, m.project), eq('owner', m.role))))
        expect(compiled.collections.notes?.rules.read).toEqual({
            _exists: { _collection: 'members', _on: { project: { _field: 'project' }, role: 'owner' } },
        })
    })

    it('can stand under or and not', () => {
        const { compiled } = withMembers((note) => or(eq(note.title, 'x'), not(exists(members, (m) => eq(m.user, user.id)))))
        expect(compiled.collections.notes?.rules.read).toEqual({
            _or: [{ title: { _eq: 'x' } }, { _not: { _exists: { _collection: 'members', _on: { user: { _user: 'id' } } } } }],
        })
    })

    it('resolves a collection that is declared after the rule, two collections that refer to each other, and a self reference', () => {
        const a = collection({
            fields: { key: text() },
            // A rule that names a collection whose rules name this one (or itself) needs its return type: TypeScript cannot infer a cycle.
            rules: { read: (row): RuleExpr => exists(b, (other) => eq(other.key, row.key)) },
        })
        const b = collection({
            fields: { key: text() },
            rules: {
                read: (row): RuleExpr => exists(a, (other) => eq(other.key, row.key)),
                update: (row): RuleExpr => exists(b, (sibling) => eq(sibling.key, row.key)),
            },
        })
        const { compiled } = defineSchema({ a, b })
        expect(compiled.collections.a?.rules.read).toEqual({ _exists: { _collection: 'b', _on: { key: { _field: 'key' } } } })
        expect(compiled.collections.b?.rules.read).toEqual({ _exists: { _collection: 'a', _on: { key: { _field: 'key' } } } })
        expect(compiled.collections.b?.rules.update).toEqual({ _exists: { _collection: 'b', _on: { key: { _field: 'key' } } } })
    })

    it('names a core collection ferrobase/<name> in an app, and by its short name in the core schema', () => {
        const app = defineSchema({ n: collection({ fields: {}, rules: { read: () => exists(ferrobaseTables.users, (u) => eq(u.id, user.id)) } }) })
        expect(app.compiled.collections.n?.rules.read).toEqual({ _exists: { _collection: 'ferrobase/users', _on: { id: { _user: 'id' } } } })
        const expected = CORE_COMPILED
        expect(defineSchema(ferrobaseTables).compiled).toEqual(expected)
        expect(ferrobaseSchema.compiled).toEqual(expected)
        expect(ferrobaseSchema.users.compiled).toBe(ferrobaseSchema.compiled.collections.users)
        expect(isSchema(ferrobaseSchema)).toBe(true)
        const selfRef = defineSchema({
            users: ferrobaseTables.users,
            n: collection({ fields: {}, rules: { read: () => exists(ferrobaseTables.users, (u) => eq(u.id, user.id)) } }),
        })
        expect(selfRef.compiled.collections.n?.rules.read).toEqual({ _exists: { _collection: 'users', _on: { id: { _user: 'id' } } } })
    })

    it('exports the built-in tables as ferrobaseTables and ferrobaseSchema, and no export named core', async () => {
        // `core` is a package name an app can use, so the module gives no export of that name.
        const names = Object.keys(await import('../src/schema.ts'))
        expect(names).toContain('ferrobaseTables')
        expect(names).toContain('ferrobaseSchema')
        expect(names).not.toContain('core')
        expect(names).not.toContain('coreSchema')
    })

    it('refuses a first argument that is not a collection definition, naming the collection and rule', () => {
        const schema = withMembers((note) => eq(note.title, 'x'))
        expect(() => withMembers(() => exists(schema.members as never, () => eq(user.id, 1)))).toThrow(
            /collection "notes": the read rule.*exists.*collection definition/
        )
        expect(() => withMembers(() => exists('members' as never, () => eq(user.id, 1)))).toThrow(/collection "notes": the read rule.*exists/)
    })

    it('refuses a definition that is not in the schema and is not a core collection, naming the collection and rule', () => {
        const stray = collection({ fields: { a: text() } })
        expect(() => withMembers((note) => exists(stray, (s) => eq(s.a, note.title)))).toThrow(
            /collection "notes": the read rule uses exists on a collection that is not in this schema/
        )
    })

    it('throws, with the valid names, when the callback reads a field that the other collection does not have', () => {
        expect(() => withMembers(() => exists(members, (m) => eq((m as unknown as Record<'nope', FieldRef<'ordered'>>).nope, 1)))).toThrow(
            /collection "notes": the read rule.*"nope".*id, project, user, role, meta/
        )
    })

    it('refuses a condition that is not eq or an and of eq', () => {
        expect(() => withMembers(() => exists(members, (m) => ne(m.user, user.id)))).toThrow(/collection "notes": the read rule.*exists.*eq/)
        expect(() => withMembers(() => exists(members, (m) => or(eq(m.user, user.id))))).toThrow(/collection "notes": the read rule.*exists.*eq/)
        expect(() => withMembers(() => exists(members, (m) => and(eq(m.user, user.id), not(eq(m.role, 'x')))))).toThrow(
            /collection "notes": the read rule.*exists.*eq/
        )
        expect(() => withMembers(() => exists(members, (m) => inList(m.role as never, ['x'])))).toThrow(/collection "notes": the read rule/)
        expect(() => withMembers(() => exists(members, () => and()))).toThrow(/collection "notes": the read rule.*exists/)
        expect(() => withMembers(() => exists(members, () => true as never))).toThrow(/collection "notes": the read rule.*exists/)
    })

    it('refuses a pair with no field of the other collection, and a pair with one on both sides', () => {
        expect(() => withMembers((note) => exists(members, () => eq(note.title, 'x')))).toThrow(
            /collection "notes": the read rule.*exists.*no field of the other collection/
        )
        expect(() => withMembers(() => exists(members, (m) => eq(m.user, m.project)))).toThrow(
            /collection "notes": the read rule.*exists.*two fields of the other collection/
        )
    })

    it('refuses exists inside exists', () => {
        expect(() =>
            withMembers((note) => exists(members, (m) => and(eq(m.project, note.project), exists(members, (m2) => eq(m2.user, user.id)))))
        ).toThrow(/collection "notes": the read rule.*exists inside/)
    })

    it('refuses more than 8 exists in one rule', () => {
        const one = () => exists(members, (m) => eq(m.user, user.id))
        expect(() => withMembers(() => and(one(), one(), one(), one(), one(), one(), one(), one()))).not.toThrow()
        expect(() => withMembers(() => and(one(), one(), or(one(), one()), one(), one(), one(), one(), one()))).toThrow(
            /collection "notes": the read rule has 9 exists \(an exists with through counts 2\); at most 8/
        )
    })

    it('refuses a field of the other collection outside its exists', () => {
        let leaked: FieldRef<'ordered'> | undefined
        expect(() =>
            withMembers((note) =>
                and(
                    exists(members, (m) => {
                        leaked = m.role as unknown as FieldRef<'ordered'>
                        return eq(m.user, user.id)
                    }),
                    eq(note.title, leaked as FieldRef<'ordered'>)
                )
            )
        ).toThrow(/collection "notes": the read rule uses the field "role" of the other collection of an exists outside that exists/)
    })

    it('refuses a field of the other collection of another exists in a pair', () => {
        let leaked: FieldRef<'ordered'> | undefined
        expect(() =>
            withMembers((note) =>
                and(
                    exists(members, (m) => {
                        leaked = m.role as unknown as FieldRef<'ordered'>
                        return eq(m.project, note.project)
                    }),
                    exists(members, () => eq(leaked as never, 'x'))
                )
            )
        ).toThrow(/collection "notes": the read rule.*another exists/)
    })

    it('refuses a json field on either side of a pair', () => {
        expect(() => withMembers(() => exists(members, (m) => eq(m.meta as never, 1)))).toThrow(
            /collection "notes": the read rule compares the json field "meta" of the other collection/
        )
        expect(() => withMembers((note) => exists(members, (m) => eq(m.role, note.data)))).toThrow(
            /collection "notes": the read rule compares the json field "data" with "eq"/
        )
    })

    it('refuses a hole that a changed exists puts in its pairs', () => {
        const read = (note: AnyRow) => {
            const expr = exists(members, (m) => and(eq(m.project, note.project), eq(m.user, user.id)))
            delete (expr as { exists: { where: unknown[] } }).exists.where[0]
            return expr
        }
        expect(() => withMembers(read)).toThrow(/collection "notes": the read rule has a part that is not an expression/)
    })
})

// Task 1e of plan mail-2 (ruling 49): one join step in exists, and at most 8 counted exists in a rule.
describe('exists with through (J0 exists_with_through_compiles)', () => {
    const mailMembers = collection({
        fields: { mailbox: relation('mailboxes', { required: true }), user: relation('users'), group_id: relation('user_groups'), role: text(), meta: json() },
    })
    /** `notes` with the given read rule, in a schema with `mail_members`. */
    const withMailMembers = (read: (note: Record<'mailbox' | 'title', FieldRef<'equality'>>) => RuleExpr) =>
        defineSchema({
            mail_members: mailMembers,
            notes: collection({ fields: { mailbox: relation('mailboxes', { required: true }), title: text() }, rules: { read: read as never } }),
        })
    const byGroup = (note: Record<'mailbox', FieldRef<'equality'>>) =>
        exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), {
            through: [ferrobaseTables.group_members, (g, m) => and(eq(g.group_id, m.group_id), eq(g.user, user.id))],
        })
    const direct = (note: Record<'mailbox', FieldRef<'equality'>>) => exists(mailMembers, (m) => and(eq(m.mailbox, note.mailbox), eq(m.user, user.id)))
    const BY_GROUP = {
        _exists: {
            _collection: 'mail_members',
            _on: { mailbox: { _field: 'mailbox' } },
            _through: { _collection: 'ferrobase/group_members', _on: { group_id: { _other: 'group_id' }, user: { _user: 'id' } } },
        },
    }

    it('compiles the mail form of ruling 8 to the JSON of ruling 49', () => {
        const { compiled } = withMailMembers((note) => or(direct(note), byGroup(note)))
        expect(compiled.collections.notes?.rules.read).toEqual({
            _or: [{ _exists: { _collection: 'mail_members', _on: { mailbox: { _field: 'mailbox' }, user: { _user: 'id' } } } }, BY_GROUP],
        })
        // A literal and a field of the row are operands of a pair of the step too; the field of the other collection can stand on either side.
        const step = (value: (note: Record<'title', FieldRef<'equality'>>) => FieldRef<'equality'> | string) =>
            withMailMembers((note) =>
                exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), {
                    through: [ferrobaseTables.group_members, (g, m) => and(eq(m.group_id, g.group_id), eq(g.user, value(note)))],
                })
            ).compiled.collections.notes?.rules.read
        const through = (user: unknown) => ({
            _exists: {
                _collection: 'mail_members',
                _on: { mailbox: { _field: 'mailbox' } },
                _through: { _collection: 'ferrobase/group_members', _on: { group_id: { _other: 'group_id' }, user } },
            },
        })
        expect(step((note) => note.title)).toEqual(through({ _field: 'title' }))
        expect(step(() => 'u1')).toEqual(through('u1'))
    })

    /** The condition of a join step through `J`, from `mail_members`. */
    type FieldsOf<T> = T extends CollectionDefinition<infer F, infer _H, infer _U, infer _X> ? F : never
    type JoinCondition<J> = NonNullable<Parameters<typeof exists<FieldsOf<typeof mailMembers>, FieldsOf<J>>>[2]>['through'][1]
    /** `notes` whose read rule is a `mail_members` row of the note's mailbox with a join step through `ferrobaseTables.group_members`. */
    const groupStep = (condition: JoinCondition<typeof ferrobaseTables.group_members>) =>
        withMailMembers((note) => exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), { through: [ferrobaseTables.group_members, condition] }))

    it('refuses a step with no pair that names a field of the other collection; the twin passes', () => {
        expect(() => groupStep((g) => eq(g.user, user.id))).toThrow(
            /collection "notes": the read rule: exists: the join step has no pair that names a field of the other collection/
        )
        expect(() => groupStep((g, m) => eq(g.group_id, m.group_id))).not.toThrow()
    })

    it('refuses a pair of the step with no field of the join collection, or with two; the twin passes', () => {
        expect(() => groupStep((g, m) => and(eq(g.group_id, m.group_id), eq(m.user, user.id)))).toThrow(
            /collection "notes": the read rule: exists: a pair of the join step compares no field of the join collection/
        )
        expect(() => groupStep((g, m) => and(eq(g.group_id, m.group_id), eq(g.user, g.group_id)))).toThrow(
            /collection "notes": the read rule: exists: a pair of the join step compares two fields of the join collection/
        )
        expect(() => groupStep((g, m) => and(eq(g.group_id, m.group_id), eq(g.user, user.id)))).not.toThrow()
    })

    it('refuses an exists inside the condition of a step; the twin passes', () => {
        const nested = () =>
            withMailMembers((note) =>
                exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), {
                    through: [ferrobaseTables.group_members, (g, m) => and(eq(g.group_id, m.group_id), exists(mailMembers, (o) => eq(o.user, user.id)))],
                })
            )
        expect(nested).toThrow(/collection "notes": the read rule: exists: the join step has an exists inside it; exists inside a join step is not allowed/)
        expect(() => withMailMembers((note) => and(byGroup(note), exists(mailMembers, (o) => eq(o.user, user.id))))).not.toThrow()
    })

    it("refuses the rule's own collection as the join collection; the twin passes", () => {
        const groups = collection({ fields: { group_id: relation('user_groups', { required: true }) } })
        // A rule that names its own collection needs its return type: TypeScript cannot infer a cycle.
        const notes = collection({
            fields: { mailbox: relation('mailboxes', { required: true }), group_id: relation('user_groups') },
            rules: {
                read: (note): RuleExpr => exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), { through: [notes, (j, m) => eq(j.group_id, m.group_id)] }),
                update: (note): RuleExpr => exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), { through: [groups, (j, m) => eq(j.group_id, m.group_id)] }),
            },
        })
        expect(() => defineSchema({ mail_members: mailMembers, groups, notes })).toThrow(
            /collection "notes": the read rule uses exists with a join step on its own collection; the join collection cannot be the rule's own collection/
        )
        const twin = collection({
            fields: { mailbox: relation('mailboxes', { required: true }) },
            rules: { read: (note): RuleExpr => exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), { through: [groups, (j, m) => eq(j.group_id, m.group_id)] }) },
        })
        expect(defineSchema({ mail_members: mailMembers, groups, notes: twin }).compiled.collections.notes?.rules.read).toEqual({
            _exists: { _collection: 'mail_members', _on: { mailbox: { _field: 'mailbox' } }, _through: { _collection: 'groups', _on: { group_id: { _other: 'group_id' } } } },
        })
    })

    it('refuses a pair of the step where neither field is required; the twins pass', () => {
        const optional = collection({ fields: { group_id: relation('user_groups'), owner: relation('users', { required: true }) } })
        const step = (condition: JoinCondition<typeof optional>) =>
            defineSchema({
                mail_members: mailMembers,
                optional,
                notes: collection({
                    fields: { mailbox: relation('mailboxes', { required: true }) },
                    rules: { read: (note): RuleExpr => exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), { through: [optional, condition] }) },
                }),
            })
        expect(() => step((o, m) => eq(o.group_id, m.group_id))).toThrow(
            /collection "notes": the read rule uses exists with a join step that compares "group_id" of the join collection with "group_id" of the other collection, and neither is required/
        )
        expect(() => step((o, m) => eq(o.owner, m.user))).not.toThrow()
        expect(() => step((o, m) => eq(o.group_id, m.mailbox))).not.toThrow()
        expect(() => step((o, m) => eq(o.group_id, m.id))).not.toThrow()
    })

    it('refuses a step on a collection that is not in the schema, a json field and a null literal in a step', () => {
        const stray = collection({ fields: { group_id: text() } })
        expect(() =>
            withMailMembers((note) => exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), { through: [stray, (s, m) => eq(s.group_id, m.group_id)] }))
        ).toThrow(/collection "notes": the read rule uses exists with a join step on a collection that is not in this schema and is not a core collection/)
        expect(() => groupStep((g, m) => eq(g.group_id, m.meta as unknown as string))).toThrow(/collection "notes": the read rule compares the json field "meta" of the other collection/)
        expect(() => groupStep((g, m) => and(eq(g.group_id, m.group_id), eq(g.user, null as unknown as string)))).toThrow(
            /collection "notes": the read rule uses exists: a pair cannot hold a null literal/
        )
        const notADefinition = { through: ['group_members', (g: never) => g] } as unknown as { through: [typeof ferrobaseTables.group_members, JoinCondition<typeof ferrobaseTables.group_members>] }
        expect(() => withMailMembers((note) => exists(mailMembers, (m) => eq(m.mailbox, note.mailbox), notADefinition))).toThrow(
            /collection "notes": the read rule.*exists.*join step.*collection definition/
        )
    })

    it('counts an exists with through as 2: 4 plain and 2 with through pass, 9 counted are refused', () => {
        const plain = (note: Record<'mailbox', FieldRef<'equality'>>) => direct(note)
        expect(() => withMailMembers((note) => and(plain(note), plain(note), plain(note), plain(note), byGroup(note), byGroup(note)))).not.toThrow()
        expect(() => withMailMembers((note) => and(byGroup(note), byGroup(note), byGroup(note), byGroup(note)))).not.toThrow()
        expect(() => withMailMembers((note) => and(plain(note), plain(note), plain(note), plain(note), plain(note), byGroup(note), byGroup(note)))).toThrow(
            /collection "notes": the read rule has 9 exists \(an exists with through counts 2\); at most 8 are allowed/
        )
        expect(() => withMailMembers((note) => or(byGroup(note), byGroup(note), byGroup(note), byGroup(note), byGroup(note)))).toThrow(
            /collection "notes": the read rule has 10 exists/
        )
    })
})

describe('field rules', () => {
    const admin = () => eq(user.role, 'admin')

    it('compiles read and write on the field after default, and leaves them out when not given', () => {
        const { compiled } = defineSchema({
            people: collection({
                fields: {
                    name: text({ required: true }),
                    salary: int({ default: 0 }),
                    level: enumOf(['a', 'b']),
                    boss: relation('people', { onDelete: 'setNull' }),
                    notes: json(),
                },
                fieldRules: {
                    salary: { read: (row) => or(eq(row.id, user.id), admin()), write: admin },
                    level: { write: (row) => eq(row.name, 'x') },
                    boss: { read: admin },
                    notes: { read: admin },
                },
            }),
        })
        const fields = compiled.collections.people?.fields
        expect(fields?.salary).toEqual({
            type: 'int',
            required: false,
            default: 0,
            read: { _or: [{ id: { _eq: { _user: 'id' } } }, { _user: { role: { _eq: 'admin' } } }] },
            write: { _user: { role: { _eq: 'admin' } } },
        })
        expect(Object.keys(fields?.salary ?? {})).toEqual(['type', 'required', 'default', 'read', 'write'])
        expect(Object.keys(fields?.level ?? {})).toEqual(['type', 'values', 'required', 'write'])
        expect(fields?.level).toMatchObject({ write: { name: { _eq: 'x' } } })
        expect(Object.keys(fields?.boss ?? {})).toEqual(['type', 'target', 'onDelete', 'required', 'read'])
        expect(Object.keys(fields?.notes ?? {})).toEqual(['type', 'required', 'read'])
        expect(fields?.name).toEqual({ type: 'text', required: true })
    })

    it('refuses a key of fieldRules that is not a field, id included, naming the collection and the key', () => {
        expect(() => defineSchema({ people: collection({ fields: { name: text() }, fieldRules: { nope: { read: admin } } }) as never })).toThrow(
            /collection "people": fieldRules has the key "nope", which is not a field of the collection \(fields: name\)/
        )
        expect(() => defineSchema({ people: collection({ fields: { name: text() }, fieldRules: { id: { read: admin } } }) as never })).toThrow(
            /collection "people": fieldRules has the key "id"/
        )
    })

    it('throws, with the valid names, when a field rule reads a field that the collection does not have', () => {
        expect(() =>
            defineSchema({
                people: collection({
                    fields: { name: text() },
                    fieldRules: { name: { read: (row) => eq((row as unknown as Record<'nope', FieldRef<'ordered'>>).nope, 1) } },
                }),
            })
        ).toThrow(/collection "people": the name.read rule reads the field "nope".*id, name/)
    })

    it('refuses exists in a field rule', () => {
        expect(() =>
            defineSchema({
                members,
                people: collection({ fields: { name: text() }, fieldRules: { name: { write: () => exists(members, (m) => eq(m.user, user.id)) } } }),
            })
        ).toThrow(/collection "people": the name.write rule uses exists; a field rule cannot/)
    })

    it('refuses auditTarget in a field rule, and writes it in a row rule', () => {
        expect(() => defineSchema({ people: collection({ fields: { name: text() }, fieldRules: { name: { read: () => auditTarget() } } }) })).toThrow(
            /collection "people": the name.read rule uses auditTarget; a field rule cannot use auditTarget/
        )
        const { compiled } = defineSchema({ people: collection({ fields: { name: text() }, rules: { read: () => auditTarget() } }) })
        // The builder writes the node; the server refuses it in any rule but the read rule of the core collection audit.
        expect(compiled.collections.people?.rules.read).toEqual({ _auditTarget: {} })
    })

    it('refuses a json field in a field rule, and an ordering of a bool field', () => {
        expect(() =>
            defineSchema({ people: collection({ fields: { data: json(), name: text() }, fieldRules: { name: { read: (row) => eq(row.data as never, 1) } } }) })
        ).toThrow(/collection "people": the name.read rule compares the json field "data" with "eq"/)
        expect(() =>
            defineSchema({ people: collection({ fields: { b: bool(), name: text() }, fieldRules: { name: { read: (row) => lt(row.b as never, 1) } } }) })
        ).toThrow(/collection "people": the name.read rule compares the bool field "b" with "lt"/)
    })

    it('refuses a field rule that names a field with a read rule, itself included, naming the collection, the rule and the field', () => {
        const people = (fieldRules: Record<string, unknown>) =>
            defineSchema({ people: collection({ fields: { name: text(), salary: int() }, fieldRules: fieldRules as never }) as never })
        expect(() => people({ salary: { read: (row: { salary: never }) => gt(row.salary, 5) } })).toThrow(
            /collection "people": the salary\.read rule names the field "salary", which has a read rule; a field rule can name only id, fields without a read rule, and the user/
        )
        expect(() => people({ salary: { read: admin }, name: { read: (row: { salary: never }) => eq(row.salary, 1) } })).toThrow(
            /collection "people": the name\.read rule names the field "salary", which has a read rule/
        )
        expect(() => people({ salary: { read: admin, write: (row: { salary: never }) => eq(row.salary, 0) } })).toThrow(
            /collection "people": the salary\.write rule names the field "salary", which has a read rule/
        )
        expect(() => people({ salary: { read: admin }, name: { write: (row: { salary: never }) => eq(row.salary, 0) } })).toThrow(
            /collection "people": the name\.write rule names the field "salary"/
        )
    })

    it('allows a field rule over id, fields without a read rule and the user, and a row rule over any field', () => {
        const { compiled } = defineSchema({
            people: collection({
                fields: { name: text(), salary: int() },
                fieldRules: { salary: { read: (row) => or(eq(row.id, user.id), eq(row.name, 'x')), write: (row) => eq(row.name, 'x') } },
                rules: { read: (row) => gt(row.salary, 5), update: (row) => gt(row.salary, 5) },
            }),
        })
        expect(compiled.collections.people?.fields.salary?.write).toEqual({ name: { _eq: 'x' } })
    })

    it('refuses a unique index on a field with a read rule, from unique: true or from an index, and allows a plain index', () => {
        const hidden = { code: { read: admin } }
        expect(() => defineSchema({ things: collection({ fields: { code: text({ unique: true }), title: text() }, fieldRules: hidden }) })).toThrow(
            /collection "things": the unique index on \(code\) holds the field "code", which has a read rule; a unique index cannot hold one \(a plain index can\)/
        )
        expect(() =>
            defineSchema({
                things: collection({ fields: { code: text(), title: text() }, indexes: [{ fields: ['title', 'code'], unique: true }], fieldRules: hidden }),
            })
        ).toThrow(/collection "things": the unique index on \(title, code\) holds the field "code"/)
        const { compiled } = defineSchema({
            things: collection({
                fields: { code: text(), title: text({ unique: true }) },
                indexes: [{ fields: ['title', 'code'] }],
                fieldRules: hidden,
            }),
        })
        expect(compiled.collections.things?.indexes).toEqual([
            { fields: ['title', 'code'], unique: false },
            { fields: ['title'], unique: true },
        ])
    })

    it('throws when a field rule returns something that is not an expression', () => {
        expect(() => defineSchema({ people: collection({ fields: { name: text() }, fieldRules: { name: { read: () => true as never } } }) })).toThrow(
            /collection \"people\": the name\.read rule must return an expression/
        )
    })
})

describe('the same bytes on two evaluations', () => {
    it('compiles a schema that uses every new form to the same JSON twice', () => {
        const build = () => {
            const m = collection({
                fields: { project: relation('projects', { required: true }), user: relation('users', { required: true }) },
                rules: { read: (row) => eq(row.user, user.id) },
            })
            const n = collection({
                fields: {
                    project: relation('projects', { required: true }),
                    state: enumOf(['draft', 'done'], { default: 'draft' }),
                    salary: int(),
                },
                fieldRules: { salary: { read: () => eq(user.role, 'admin'), write: () => eq(user.role, 'admin') } },
                rules: {
                    read: (note) => exists(m, (o) => and(eq(o.project, note.project), eq(o.user, user.id))),
                    create: (note) => inList(note.state, ['draft', 'done']),
                    update: (note) => or(isNull(note.salary), exists(ferrobaseTables.users, (u) => eq(u.id, user.id))),
                },
            })
            return JSON.stringify(defineSchema({ members: m, notes: n }).compiled)
        }
        expect(build()).toBe(build())
    })
})

describe('the JSON form of the compiled schema (format 7)', () => {
    it('writes a row rule in the Hasura spelling: _or, _eq, a value of the user, and a user value on the left', () => {
        const { compiled } = defineSchema({
            notes: collection({
                fields: { owner: text({ required: true }) },
                rules: { read: (row) => or(eq(row.owner, user.id), eq(user.role, 'admin')) },
            }),
        })
        expect(compiled.formatVersion).toBe(7)
        expect(compiled.collections.notes?.rules.read).toEqual({ _or: [{ owner: { _eq: { _user: 'id' } } }, { _user: { role: { _eq: 'admin' } } }] })
    })

    it('writes exists as _exists with _collection and _on, and a field rule in the same form', () => {
        const team = collection({ fields: { member: text(), role: text() } })
        const { compiled } = defineSchema({
            team,
            docs: collection({
                fields: { body: text(), owner: text() },
                rules: { read: () => exists(team, (t) => and(eq(t.member, user.id), eq(t.role, 'editor'))) },
                fieldRules: { body: { read: (doc) => not(isNull(doc.owner)) } },
            }),
        })
        expect(compiled.collections.docs?.rules.read).toEqual({ _exists: { _collection: 'team', _on: { member: { _user: 'id' }, role: 'editor' } } })
        expect(compiled.collections.docs?.fields.body?.read).toEqual({ owner: { _is_null: false } })
    })

    it('the core schema has format 7 and its read rules in the JSON form, with the manager roles marker', () => {
        expect(MANAGER_ROLES_MARKER).toBe('$managerRoles')
        expect(ferrobaseSchema.compiled).toEqual(CORE_COMPILED)
        // The server hashes the text of the compiled file, so the order of the fields is part of the result.
        expect(Object.keys(ferrobaseSchema.compiled.collections.users?.fields ?? {})).toEqual([
            'name',
            'role',
            'email',
            'username',
            'email_verified',
            'disabled',
            'superuser',
            'deleted',
            'demo_package',
        ])
        // The server fills the marker of each private field's read rule and of each write rule of the 2 group
        // collections; the marker is in no other place.
        const text = JSON.stringify(ferrobaseSchema.compiled)
        expect(text.split(JSON.stringify(MANAGER_ROLES_MARKER)).length - 1).toBe(7 + 2 * 3)
    })

    it('a rule with no JSON form fails with the collection and the rule in the message', () => {
        // The builder does not check field names (the server does); the JSON form has none that is not [a-z][a-z0-9_]*.
        expect(() => defineSchema({ notes: collection({ fields: { Title: text() }, rules: { update: (row) => eq(row.Title, 'x') } }) })).toThrow(
            /^collection "notes": the update rule has no JSON form: the tree is not valid$/
        )
        expect(() => defineSchema({ notes: collection({ fields: { Title: text(), body: text() }, fieldRules: { body: { write: (row) => eq(row.Title, 'x') } } }) })).toThrow(
            /^collection "notes": the body.write rule has no JSON form: the tree is not valid$/
        )
    })

    it('a rule refuses a comparison of two literals, naming the collection and the rule; the builders only build', () => {
        const rules = [() => eq(1, 1), () => ne('a', 'b'), () => lt(1, 2), () => lte(1, 2), () => gt('a', 'b'), () => gte(true, false), () => or(eq(user.role, 'a'), not(eq(1, 2)))]
        for (const read of rules) {
            expect(() => defineSchema({ n: collection({ fields: {}, rules: { read } }) })).toThrow(/^collection "n": the read rule compares two literals; compare a field or a value of the user$/)
        }
        expect(() => defineSchema({ n: collection({ fields: { a: text() }, fieldRules: { a: { write: () => eq(1, 1) } } }) })).toThrow(
            /^collection "n": the a.write rule compares two literals; compare a field or a value of the user$/
        )
        expect(eq(1, 1)).toEqual({ eq: [{ value: 1 }, { value: 1 }] })
    })
})

describe('session values in rules (spec 1c, section 22a)', () => {
    type DocRule = (row: Record<'id' | 'owner' | 'kind' | 'secret', FieldRef<'ordered'>>) => AnyRuleExpr
    /** One collection `docs` with the given rules (typed wide: the run-time checks are under test). */
    const docs = (rules: Record<string, DocRule>) =>
        defineSchema({ docs: collection({ fields: { owner: relation('users'), kind: text(), secret: text() }, rules: rules as never }) })

    it('compiles eq(session.mfa, true) to {"_session": {"mfa": {"_eq": true}}}', () => {
        const { compiled } = docs({ read: () => eq(session.mfa, true) })
        expect(compiled.collections.docs?.rules.read).toEqual({ _session: { mfa: { _eq: true } } })
        expect(compiled.formatVersion).toBe(7)
    })

    it('compiles the example of the spec, and a session value as the operand of a field', () => {
        const { compiled } = docs({
            read: (doc) => and(eq(doc.owner, user.id), eq(session.mfa, true)),
            update: (doc) => eq(doc.kind, session.kind),
            delete: () => inList(session.kind, ['user', 'api_token']),
            create: () => not(isNull(session.kind)),
        })
        const rules = compiled.collections.docs?.rules
        expect(rules?.read).toEqual({ _and: [{ owner: { _eq: { _user: 'id' } } }, { _session: { mfa: { _eq: true } } }] })
        expect(rules?.update).toEqual({ kind: { _eq: { _session: 'kind' } } })
        expect(rules?.delete).toEqual({ _session: { kind: { _in: ['user', 'api_token'] } } })
        expect(rules?.create).toEqual({ _session: { kind: { _is_null: false } } })
    })

    it('compiles a field rule on session.kind, and a literal on the left turns', () => {
        const { compiled } = defineSchema({
            docs: collection({
                fields: { secret: text() },
                rules: { read: () => eq('server', session.kind) },
                fieldRules: { secret: { read: () => ne(session.kind, 'api_token') } },
            }),
        })
        expect(compiled.collections.docs?.rules.read).toEqual({ _session: { kind: { _eq: 'server' } } })
        expect(compiled.collections.docs?.fields.secret?.read).toEqual({ _session: { kind: { _neq: 'api_token' } } })
    })

    it('compiles session.package and session.reason (the package-sessions plan, Task 2)', () => {
        const { compiled } = docs({
            read: () => eq(session.package, 'demo'),
            create: () => isNull(session.reason),
            update: () => inList(session.kind, ['package']),
            delete: (doc) => eq(doc.kind, session.reason),
        })
        const rules = compiled.collections.docs?.rules
        expect(rules?.read).toEqual({ _session: { package: { _eq: 'demo' } } })
        expect(rules?.create).toEqual({ _session: { reason: { _is_null: true } } })
        expect(rules?.update).toEqual({ _session: { kind: { _in: ['package'] } } })
        expect(rules?.delete).toEqual({ kind: { _eq: { _session: 'reason' } } })
        expect(Object.isFrozen(session.package)).toBe(true)
        expect(Object.isFrozen(session.reason)).toBe(true)
    })

    it('freezes the session marker and refuses one that the module did not make', () => {
        expect(Object.isFrozen(session)).toBe(true)
        expect(Object.isFrozen(session.mfa)).toBe(true)
        expect(Object.isFrozen(session.kind)).toBe(true)
        expect(() => eq({ session: 'mfa' } as never, true)).toThrow(/eq/)
    })

    it('refuses a session value in a pair of exists, as the server does', () => {
        const members = collection({ fields: { kind: text() } })
        const pair = (m: { kind: FieldRef<'ordered'> }) => eq(m.kind, session.kind as never)
        expect(() => defineSchema({ members, docs: collection({ fields: { kind: text() }, rules: { read: () => exists(members, pair as never) } }) })).toThrow(
            /^collection "docs": the read rule uses exists: a pair cannot hold a session value$/
        )
    })

    it('refuses a session value in a filter with unsupported_expression; a field of the row is the positive control', () => {
        const handle = defineSchema({ docs: collection({ fields: { kind: text() } }) }).docs
        const where = (row: { kind: FieldRef<'ordered'> }) => eq(row.kind, session.kind)
        let thrown: unknown
        try {
            compileFilter(handle, where as never)
        } catch (error) {
            thrown = error
        }
        expect(thrown instanceof FerrobaseError && thrown.code === 'unsupported_expression').toBe(true)
        expect(String(thrown)).toMatch(/session\.kind/)
        expect(compileFilter(handle, (row) => eq(row.kind, 'x'))).toEqual({ eq: [{ field: 'kind' }, { value: 'x' }] })
    })

    it('refuses session.package and session.reason in a filter with unsupported_expression', () => {
        const handle = defineSchema({ docs: collection({ fields: { kind: text() } }) }).docs
        const wheres = [
            (row: { kind: FieldRef<'ordered'> }) => eq(row.kind, session.package),
            () => isNull(session.reason),
        ]
        for (const where of wheres) {
            let thrown: unknown
            try {
                compileFilter(handle, where as never)
            } catch (error) {
                thrown = error
            }
            expect(thrown instanceof FerrobaseError && thrown.code === 'unsupported_expression').toBe(true)
            expect(String(thrown)).toMatch(/session\.(package|reason)/)
        }
    })
})

describe('the yjs field type and derived text fields (format 7, spec 10.1)', () => {
    const docs = () =>
        collection({
            fields: {
                title: text({ required: true }),
                body: yjs({ protectedKeys: ['clientAuthors'], text: { field: 'body_text', from: 'xmlFragment:prosemirror' } }),
                body_text: text({ derived: true }),
            },
            rules: { read: () => eq(user.role, 'member') },
            search: { fields: ['title', 'body_text'] },
        })

    it('compiles a yjs field and a derived text field as the server reads them', () => {
        const { compiled } = defineSchema({ docs: docs() })
        expect(compiled.formatVersion).toBe(7)
        const fields = compiled.collections.docs?.fields
        expect(fields?.body).toEqual({
            type: 'yjs',
            required: true,
            protectedKeys: ['clientAuthors'],
            text: { field: 'body_text', from: 'xmlFragment:prosemirror' },
        })
        expect(Object.keys(fields?.body ?? {})).toEqual(['type', 'required', 'protectedKeys', 'text'])
        expect(fields?.body_text).toEqual({ type: 'text', required: false, derived: true })
        expect(fields?.title).toEqual({ type: 'text', required: true })
        expect(compiled.collections.docs?.search?.fields).toEqual(['title', 'body_text'])
        const plain = defineSchema({ notes: collection({ fields: { body: yjs() } }) }).compiled
        expect(plain.collections.notes?.fields.body).toEqual({ type: 'yjs', required: true, protectedKeys: [] })
    })

    it('types a yjs field as a string that a row always has and an insert may leave out, and leaves derived fields out', () => {
        const schema = defineSchema({ docs: docs() })
        expectTypeOf<InferRow<typeof schema.docs>>().toEqualTypeOf<{ id: string; title: string; body: string }>()
        expectTypeOf<InferInsert<typeof schema.docs>>().toEqualTypeOf<{ id: string; title: string; body?: string }>()
        // A filter, an order of a search and a group of an aggregate cannot name the derived field (the server refuses it).
        expectTypeOf<keyof RowRefs<typeof schema.docs>>().toEqualTypeOf<'id' | 'title' | 'body'>()
        expectTypeOf<SearchOrderField<typeof schema.docs>>().toEqualTypeOf<'id' | 'title' | 'body'>()
        expectTypeOf<GroupField<typeof schema.docs>>().toEqualTypeOf<'id' | 'title' | 'body'>()
        // @ts-expect-error: an extractor names its kind, text, xmlFragment or map
        yjs({ text: { field: 'body_text', from: 'html:x' } })
    })

    it('refuses each wrong yjs or derived field, as the server does, and names the field', () => {
        const build = (fields: Record<string, unknown>, more: object = {}) => () =>
            defineSchema({ docs: collection({ fields, ...more } as never) })
        const derived = text({ derived: true })
        const toText = (from = 'text:a') => yjs({ text: { field: 'body_text', from: from as 'text:a' } })
        const cases: [() => unknown, RegExp][] = [
            [build({ body: yjs() }, { fieldRules: { body: { read: () => eq(user.role, 'x') } } }), /^yjs_field_rule: collection "docs", field "body"/],
            [build({ body: yjs() }, { fieldRules: { body: { write: () => eq(user.role, 'x') } } }), /^yjs_field_rule: collection "docs", field "body"/],
            [build({ body: yjs() }, { indexes: [{ fields: ['body'] }] }), /the field "body": an index cannot hold a yjs field/],
            [build({ title: text(), body: yjs() }, { search: { fields: ['title', 'body'] } }), /the field "body" is yjs; a search index holds text fields only/],
            [build({ body: toText('text:a'), other: toText('text:b'), body_text: derived }), /the field "other": the yjs field "body" also writes its text to "body_text"/],
            [build({ body: toText() }), /the field "body": text\.field "body_text" must be a text field of this collection with derived: true/],
            [build({ body: toText(), body_text: text() }), /text\.field "body_text" must be a text field of this collection with derived: true/],
            [build({ body_text: derived }, { fieldRules: { body_text: { read: () => eq(user.role, 'x') } } }), /the field "body_text": a derived field cannot have a field rule/],
            [build({ body_text: derived }, { fieldRules: { body_text: { write: () => eq(user.role, 'x') } } }), /the field "body_text": a derived field cannot have a field rule/],
            [build({ body_text: text({ derived: true, default: 'x' } as never) }), /the field "body_text": a derived field cannot have a default/],
            [build({ body_text: text({ derived: true, required: true } as never) }), /the field "body_text": a derived field cannot be required/],
            [build({ body_text: derived }, { indexes: [{ fields: ['body_text'], unique: true }] }), /the field "body_text": a unique index cannot hold a derived field/],
            [build({ body: yjs({ protectedKeys: Array.from({ length: 33 }, (_, i) => `k${i}`) }) }), /the field "body": a yjs field has at most 32 protected keys/],
            [build({ body: yjs({ protectedKeys: [''] }) }), /the protected key "" must have 1 to 64 bytes/],
            [build({ body: yjs({ protectedKeys: ['é'.repeat(33)] }) }), /the protected key "é+" must have 1 to 64 bytes/],
            [build({ body: yjs({ protectedKeys: ['a', 'b', 'a'] }) }), /the field "body": the protected key "a" is given twice/],
            [build({ body: toText('map:'), body_text: derived }), /the root "" of the extractor must have 1 to 64 bytes/],
            [build({ body: toText(`text:${'r'.repeat(65)}`), body_text: derived }), /the root "r+" of the extractor must have 1 to 64 bytes/],
            [build({ body: toText('html:x'), body_text: derived }), /the extractor "html:x" is not text:<root>, xmlFragment:<root> or map:<root>/],
        ]
        for (const [run, message] of cases) {
            expect(run).toThrow(message)
        }
        // The twins: each limit at its edge, and a derived field in a plain index and in the search.
        const edge = yjs({ protectedKeys: Array.from({ length: 32 }, (_, i) => `${i}`.padStart(64, 'k')), text: { field: 'body_text', from: `map:${'r'.repeat(64)}` } })
        const twin = build({ title: text(), body: edge, body_text: derived }, { indexes: [{ fields: ['body_text'] }], search: { fields: ['title', 'body_text'] } })
        expect(twin).not.toThrow()
        expect(() => defineSchema({ docs: docs() })).not.toThrow()
    })

    it('refuses an ordering operator on a yjs field; eq is the twin', () => {
        const build = (rule: (row: { body: FieldRef<'ordered'> }) => ReturnType<typeof eq>) => () =>
            defineSchema({ docs: collection({ fields: { body: yjs() }, rules: { read: rule as never } }) })
        expect(build((row) => lt(row.body, 'x'))).toThrow(/compares the yjs field "body" with "lt"/)
        expect(build((row) => eq(row.body, 'x'))).not.toThrow()
    })
})

describe('extendUsers', () => {
    const nickname = () => extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: () => and() } } })

    it('compiles only the extra fields of users, with no rule, index or search', () => {
        const result = nickname()
        expect(Object.keys(result.compiled.collections)).toEqual(['users'])
        expect(result.compiled).toEqual({
            formatVersion: 7,
            collections: {
                users: {
                    fields: { nickname: { type: 'text', required: false, read: {} } },
                    indexes: [],
                    rules: { read: null, create: null, update: null, delete: null },
                },
            },
        })
        expect(Object.isFrozen(result)).toBe(true)
    })

    it('compiles a read rule of userOrManager as the built-in private fields have it', () => {
        const result = extendUsers({ fields: { level: int({ default: 0 }) }, fieldRules: { level: { read: userOrManager } } })
        expect(result.compiled.collections.users?.fields.level?.read).toEqual(PRIVATE)
    })

    it('is a users extension and not a schema', () => {
        const result = nickname()
        expect(isUsersExtension(result)).toBe(true)
        expect(isUsersExtension(defineSchema({}))).toBe(false)
        expect(isUsersExtension({ ...result })).toBe(false)
        expect(isSchema(result)).toBe(false)
    })

    it('gives a handle of users with the built-in fields and the extra fields', () => {
        const result = nickname()
        expect(result.users.name).toBe('users')
        const fields = result.users.compiled.fields
        expect(new Set(Object.keys(fields))).toEqual(new Set([...Object.keys(ferrobaseSchema.users.compiled.fields), 'nickname']))
        expect(fields.nickname).toEqual({ type: 'text', required: false, read: {} })
        expect(result.users.compiled.rules).toEqual(ferrobaseSchema.users.compiled.rules)
    })

    it('refuses each extension that the server refuses, naming the field', () => {
        const read = { read: () => and() }
        const cases: [string, () => unknown][] = [
            ['nickname', () => extendUsers({ fields: { nickname: text() }, fieldRules: {} })],
            ['nickname', () => extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: { read: undefined } } })],
            ['email', () => extendUsers({ fields: { email: text() }, fieldRules: { email: read } })],
            ['role', () => extendUsers({ fields: { role: text() }, fieldRules: { role: read } })],
            ['id', () => extendUsers({ fields: { id: text() }, fieldRules: { id: read } })],
            ['friend', () => extendUsers({ fields: { friend: relation('users') }, fieldRules: { friend: read } })],
            ['code', () => extendUsers({ fields: { code: text({ unique: true }) }, fieldRules: { code: read } })],
            ['level', () => extendUsers({ fields: { level: int({ required: true }) }, fieldRules: { level: read } })],
            ['photo', () => extendUsers({ fields: { photo: file({ required: true }) }, fieldRules: { photo: read } })],
            ['ghost', () => extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: read, ghost: read } as never })],
            ['nickname', () => extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: read }, search: { fields: ['nickname'] } } as never)],
        ]
        for (const [field, make] of cases) {
            expect(make, field).toThrow(new RegExp(`"${field}"`))
        }
        expect(() => extendUsers({ fields: {}, fieldRules: {} })).toThrow(/no field/)
        // A search with no fields names no field.
        for (const search of [{}, { fields: [] }, null]) {
            const make = () => extendUsers({ fields: { nickname: text() }, fieldRules: { nickname: read }, search } as never)
            expect(make).toThrow(/users has no search index; remove the option search/)
            expect(make).not.toThrow(/undefined/)
        }
    })
})
