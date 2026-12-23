import { describe, expectTypeOf, it } from 'vitest'
import {
    and,
    bool,
    collection,
    date,
    defineSchema,
    type CollectionDefinition,
    enumOf,
    eq,
    exists,
    extendUsers,
    ferrobaseSchema,
    type FieldRulesMap,
    type FieldSpec,
    gt,
    gte,
    type InferInsert,
    type InferRow,
    inList,
    int,
    isNull,
    json,
    lt,
    lte,
    ne,
    or,
    relation,
    type RelationSpec,
    type RuleExpr,
    type FilterExpr,
    type SessionExpr,
    compileFilter,
    not,
    session,
    text,
    user,
} from '../src/schema.ts'
import big from './fixtures/schema-50.ts'

const schema = defineSchema({
    notes: collection({
        fields: {
            title: text({ required: true }),
            private: bool({ default: false }),
            state: enumOf(['draft', 'done'], { default: 'draft' }),
            due: date(),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
        },
        rules: { read: (note) => eq(note.owner, user.id) },
    }),
    blobs: collection({
        fields: {
            data: json<{ a: number }>(),
            must: json<{ a: number }>({ required: true }),
            free: json(),
            count: int({ default: 0 }),
            name: text(),
        },
    }),
})

describe('InferRow', () => {
    it('infers the example collection', () => {
        expectTypeOf<InferRow<typeof schema.notes>>().toEqualTypeOf<{
            id: string
            title: string
            private: boolean
            state: 'draft' | 'done'
            due: number | null
            owner: string
        }>()
    })

    it('infers json, int and optional fields', () => {
        expectTypeOf<InferRow<typeof schema.blobs>>().toEqualTypeOf<{
            id: string
            data: { a: number } | null
            must: { a: number }
            free: unknown
            count: number
            name: string | null
        }>()
    })

    it('reads the same type from the handle in collections', () => {
        expectTypeOf<InferRow<(typeof schema.collections)['notes']>>().toEqualTypeOf<InferRow<typeof schema.notes>>()
    })
})

describe('InferInsert', () => {
    it('makes a field with a default, and a field that is not required, optional; id stays required', () => {
        expectTypeOf<InferInsert<typeof schema.notes>>().toEqualTypeOf<{
            id: string
            title: string
            owner: string
            private?: boolean
            state?: 'draft' | 'done'
            due?: number | null
        }>()
    })
})

describe('a schema of 50 collections', () => {
    it('type-checks and keeps each row type', () => {
        expectTypeOf<InferRow<typeof big.c49>>().toEqualTypeOf<{
            id: string
            title: string
            n: number | null
            state: 'a' | 'b'
        }>()
        expectTypeOf(big.c0.name).toEqualTypeOf<string>()
    })
})

describe('InferRow and InferInsert of more fields', () => {
    const more = defineSchema({
        m: collection({
            fields: {
                pick: enumOf(['a', 'b']),
                blob: json<{ a: number }>(),
                both: text({ required: true, default: 'x' }),
                must: relation('users', { required: true }),
                may: relation('users'),
            },
        }),
    })

    it('infers an enum with no default as a nullable union', () => {
        expectTypeOf<InferRow<typeof more.m>['pick']>().toEqualTypeOf<'a' | 'b' | null>()
    })

    it('infers the insert of json, required with default, and relations', () => {
        expectTypeOf<InferInsert<typeof more.m>>().toEqualTypeOf<{
            id: string
            must: string
            pick?: 'a' | 'b' | null
            blob?: { a: number } | null
            both?: string
            may?: string | null
        }>()
    })
})

describe('relation', () => {
    it('keeps its target as a literal type; the row type of the field stays string', () => {
        expectTypeOf(relation('authors')).toExtend<RelationSpec<'authors'>>()
        expectTypeOf(relation('authors')).not.toExtend<RelationSpec<'notes'>>()
        expectTypeOf<InferRow<typeof schema.notes>['owner']>().toEqualTypeOf<string>()
    })
})

describe('what must not type-check', () => {
    it('refuses a default of the wrong type, a bad onDelete, an unknown collection, field or user property', () => {
        const unused = () => {
            // @ts-expect-error a number is not a text default
            text({ default: 1 })
            // @ts-expect-error a string is not an int default
            int({ default: 'x' })
            // @ts-expect-error a number is not a bool default
            bool({ default: 0 })
            // @ts-expect-error 'c' is not one of the values
            enumOf(['a', 'b'], { default: 'c' })
            // @ts-expect-error 'drop' is not an onDelete action
            relation('users', { onDelete: 'drop' })
            // @ts-expect-error offboard is only for a relation to users
            relation('notes', { offboard: 'reassign' })
            // @ts-expect-error a text field has no offboard
            text({ offboard: 'reassign' })
            relation('users', { offboard: 'reassign' })
            relation('ferrobase/users', { offboard: 'reassign' })
            // @ts-expect-error the schema has no collection nope
            void schema.nope
            // @ts-expect-error user has no name
            void user.name
            defineSchema({
                // @ts-expect-error the collection has no field missing
                n: collection({ fields: { title: text() }, rules: { read: (note) => eq(note.missing, 1) } }),
            })
        }
        void unused
    })

    it('refuses an ordering operator on a bool, enum or relation field, a null literal in an ordering, and a json field anywhere', () => {
        const unused = () => {
            const fields = {
                title: text(),
                private: bool(),
                state: enumOf(['a', 'b']),
                owner: relation('users'),
                due: date(),
                data: json(),
            }
            defineSchema({
                // @ts-expect-error a bool field has eq and ne only
                a: collection({ fields, rules: { read: (note) => lt(note.private, true) } }),
                // @ts-expect-error an enum field has eq and ne only
                b: collection({ fields, rules: { read: (note) => gte('a', note.state) } }),
                // @ts-expect-error a relation field has eq and ne only
                c: collection({ fields, rules: { read: (note) => gt(note.owner, 'x') } }),
                // @ts-expect-error null cannot be ordered
                d: collection({ fields, rules: { read: (note) => lte(note.due, null) } }),
                // @ts-expect-error a json field cannot be compared
                e: collection({ fields, rules: { read: (note) => eq(note.data, 1) } }),
                // @ts-expect-error a json field cannot be compared
                f: collection({ fields, rules: { read: (note) => ne(1, note.data) } }),
            })
        }
        void unused
    })

    it('accepts eq and ne on every field type but json, isNull, and ordering on text, number, date and id', () => {
        const ok = defineSchema({
            n: collection({
                fields: { title: text(), private: bool(), state: enumOf(['a', 'b']), owner: relation('users'), due: date(), n: int() },
                rules: {
                    read: (note) =>
                        and(
                            eq(note.private, true),
                            ne(note.state, 'a'),
                            eq(note.owner, user.id),
                            isNull(note.due),
                            lt(note.title, 'm'),
                            gte(note.n, 1),
                            gt(note.due, 0),
                            lte(note.id, user.id)
                        ),
                },
            }),
        })
        void ok
    })
})

describe('part 1b: field rules, inList and exists', () => {
    const admin = () => eq(user.role, 'admin')
    const members = collection({
        fields: { project: relation('projects', { required: true }), user: relation('users', { required: true }), meta: json() },
    })
    const people = defineSchema({
        people: collection({
            fields: {
                name: text({ required: true }),
                salary: int(),
                level: int({ required: true }),
                grade: int(),
                state: enumOf(['draft', 'done'], { default: 'draft' }),
                notes: json<{ a: number }>(),
            },
            fieldRules: {
                salary: { read: admin, write: admin },
                level: { read: admin },
                grade: { write: admin },
                state: { read: admin },
                notes: { read: admin },
            },
        }),
        plain: collection({ fields: { name: text(), n: int({ required: true }) } }),
    })

    it('makes a field with a read rule optional in InferRow; a write rule changes nothing', () => {
        expectTypeOf<InferRow<typeof people.people>>().toEqualTypeOf<{
            id: string
            name: string
            salary?: number | null
            level?: number
            grade: number | null
            state?: 'draft' | 'done'
            notes?: { a: number } | null
        }>()
    })

    it('reads the read keys from fieldRules whose rules use the row', () => {
        const typed = defineSchema({
            t: collection({
                fields: { owner: relation('users', { required: true }), salary: int(), grade: int() },
                fieldRules: {
                    salary: { read: (row) => eq(row.owner, user.id), write: (row) => eq(row.owner, user.id) },
                    grade: { write: (row) => eq(row.owner, user.id) },
                },
            }),
        })
        expectTypeOf<InferRow<typeof typed.t>>().toEqualTypeOf<{ id: string; owner: string; salary?: number | null; grade: number | null }>()
    })

    it('makes a field optional when its read rule may be present, and not when the entry has only write', () => {
        const fields = { owner: relation('users', { required: true }), salary: int(), grade: int({ required: true }) }
        const shared: FieldRulesMap<typeof fields> = { salary: { write: admin } }
        const typed = defineSchema({
            annotated: collection({ fields, fieldRules: shared }),
            writeOnly: collection({ fields, fieldRules: { grade: { write: admin } } }),
        })
        expectTypeOf<InferRow<typeof typed.annotated>>().toEqualTypeOf<{ id: string; owner?: string; salary?: number | null; grade?: number }>()
        expectTypeOf<InferRow<typeof typed.writeOnly>>().toEqualTypeOf<{ id: string; owner: string; salary: number | null; grade: number }>()
    })

    it('keeps the read keys of a collection declared as a constant, with and without fieldRules', () => {
        const members = collection({ fields: { user: relation('users', { required: true }) } })
        const secret = collection({
            fields: { owner: relation('users', { required: true }), salary: int() },
            fieldRules: { salary: { read: (row) => eq(row.owner, user.id) } },
            rules: { read: (row) => exists(members, (m) => eq(m.user, row.owner)) },
        })
        const typed = defineSchema({ members, secret })
        expectTypeOf<InferRow<typeof typed.secret>>().toEqualTypeOf<{ id: string; owner: string; salary?: number | null }>()
        expectTypeOf<InferRow<typeof typed.members>>().toEqualTypeOf<{ id: string; user: string }>()
    })

    it('makes nothing optional when there are no fieldRules', () => {
        expectTypeOf<InferRow<typeof people.plain>>().toEqualTypeOf<{ id: string; name: string | null; n: number }>()
    })

    it('leaves InferInsert unchanged by a read rule', () => {
        expectTypeOf<InferInsert<typeof people.people>>().toEqualTypeOf<{
            id: string
            name: string
            level: number
            salary?: number | null
            grade?: number | null
            state?: 'draft' | 'done'
            notes?: { a: number } | null
        }>()
    })

    it('gives a field rule the typed row proxy of its collection, and refuses a key that is not a field', () => {
        const unused = () => {
            const fields = { owner: relation('users'), flag: bool(), secret: text() }
            defineSchema({
                a: collection({ fields, fieldRules: { secret: { read: (row) => or(eq(row.id, user.id), eq(row.owner, user.id)) } } }),
                // @ts-expect-error the collection has no field missing
                b: collection({ fields, fieldRules: { secret: { read: (row) => eq(row.missing, 1) } } }),
                // @ts-expect-error a bool field has eq and ne only
                c: collection({ fields, fieldRules: { secret: { write: (row) => lt(row.flag, true) } } }),
                // @ts-expect-error fieldRules has no key nope
                d: collection({ fields, fieldRules: { nope: { read: () => eq(1, 1) } } }),
                // @ts-expect-error id has no field rules
                e: collection({ fields, fieldRules: { id: { read: () => eq(1, 1) } } }),
            })
        }
        void unused
    })

    it('types the list of inList by the field, and refuses a json field', () => {
        const unused = () => {
            const fields = { state: enumOf(['draft', 'done']), n: int(), data: json() }
            defineSchema({
                a: collection({ fields, rules: { read: (note) => inList(note.state, ['draft', 'done']) } }),
                b: collection({ fields, rules: { read: (note) => inList(note.n, [1, 2]) } }),
                t: collection({ fields: { title: text(), flag: bool() }, rules: { read: (row) => and(inList(row.title, ['a']), inList(row.flag, [true])) } }),
                // @ts-expect-error a list of inList cannot hold null
                w: collection({ fields: { title: text() }, rules: { read: (row) => inList(row.title, ['a', null]) } }),
                // @ts-expect-error a number is not a text value
                u: collection({ fields: { title: text() }, rules: { read: (row) => inList(row.title, [1]) } }),
                // @ts-expect-error a string is not a bool value
                v: collection({ fields: { flag: bool() }, rules: { read: (row) => inList(row.flag, ['true']) } }),
                // @ts-expect-error 'x' is not a value of the enum
                c: collection({ fields, rules: { read: (note) => inList(note.state, ['draft', 'x']) } }),
                // @ts-expect-error a json field cannot be in inList
                d: collection({ fields, rules: { read: (note) => inList(note.data, [1]) } }),
                // @ts-expect-error a string is not an int
                e: collection({ fields, rules: { read: (note) => inList(note.n, ['1']) } }),
                // A user value is text: its list holds text.
                f: collection({ fields, rules: { read: () => inList(user.role, ['owner', 'admin']) } }),
                // @ts-expect-error a number is not a text value of the user
                g: collection({ fields, rules: { read: () => inList(user.role, [1]) } }),
            })
        }
        void unused
    })

    it('types the core users row: id, name and deleted for each user, the private fields optional', () => {
        expectTypeOf<InferRow<typeof ferrobaseSchema.users>>().toEqualTypeOf<{
            id: string
            name: string
            role?: string
            email?: string | null
            username?: string | null
            email_verified?: boolean
            disabled?: boolean
            superuser?: boolean
            deleted: boolean
            demo_package?: string | null
        }>()
    })

    it('types the users row of users.ts: the built-in fields, then each extra field, optional as it has a read rule', () => {
        const ext = extendUsers({
            fields: { nickname: text(), metadata: json() },
            fieldRules: { nickname: { read: () => and() }, metadata: { read: (row) => eq(row.id, user.id) } },
        })
        expectTypeOf<InferRow<typeof ext.users>>().toEqualTypeOf<{
            id: string
            name: string
            role?: string
            email?: string | null
            username?: string | null
            email_verified?: boolean
            disabled?: boolean
            superuser?: boolean
            deleted: boolean
            demo_package?: string | null
            nickname?: string | null
            metadata?: unknown
        }>()
    })

    it('gives the exists callback a proxy with the fields of the other collection', () => {
        const unused = () => {
            defineSchema({
                members,
                notes: collection({
                    fields: { project: relation('projects') },
                    rules: {
                        read: (note) =>
                            exists(members, (m) => {
                                expectTypeOf(m.project).toEqualTypeOf<(typeof m)['user']>()
                                return and(eq(m.project, note.project), eq(m.user, user.id), eq(m.id, user.id))
                            }),
                        // @ts-expect-error members has no field nope
                        update: () => exists(members, (m) => eq(m.nope, 1)),
                        // @ts-expect-error a json field cannot be compared
                        delete: () => exists(members, (m) => eq(m.meta, 1)),
                    },
                }),
            })
        }
        void unused
    })

    it('has no rule option for id', () => {
        const unused = () => {
            defineSchema({
                n: collection({
                    fields: { owner: relation('users') },
                    // @ts-expect-error a collection has no rule for the field id
                    rules: { id: () => eq(1, 1) },
                }),
            })
        }
        void unused
    })

    it('compiles a self-reference and a two-collection cycle when the rules state their return type', () => {
        const unused = () => {
            const tree: CollectionDefinition<{ parent: FieldSpec<string, false, false, 'equality'> }, never> = collection({
                fields: { parent: relation('tree') },
                rules: { read: (row): RuleExpr => exists(tree, (other) => eq(other.id, row.parent)) },
            })
            const a = collection({
                fields: { key: text() },
                rules: { read: (row): RuleExpr => exists(b, (other) => eq(other.key, row.key)) },
            })
            const b = collection({
                fields: { key: text() },
                rules: { read: (row): RuleExpr => exists(a, (other) => eq(other.key, row.key)) },
            })
            void defineSchema({ tree, a, b })
        }
        void unused
    })
})

describe('session values (spec 1c, section 22a)', () => {
    it('types session.mfa as a bool and session.kind as one of the four kinds, in a rule', () => {
        const unused = () => {
            const typed = defineSchema({
                docs: collection({
                    fields: { owner: relation('users'), kind: text() },
                    rules: {
                        read: (doc) => and(eq(doc.owner, user.id), eq(session.mfa, true)),
                        update: () => or(eq(session.kind, 'api_token'), not(isNull(session.kind)), inList(session.kind, ['user', 'server'])),
                    },
                    fieldRules: { kind: { read: () => eq(session.kind, 'impersonation') } },
                }),
            })
            // @ts-expect-error session.mfa is a bool
            void eq(session.mfa, 'yes')
            // @ts-expect-error session.kind is one of the four kinds
            void eq(session.kind, 'admin')
            // @ts-expect-error session.kind is one of the four kinds
            void inList(session.kind, ['robot'])
            // @ts-expect-error session has no other value
            void session.verified
            void typed
        }
        void unused
    })

    it('refuses session in a filter builder at compile time; a field of the row is the positive control', () => {
        const unused = () => {
            void compileFilter(schema.notes, (n) => eq(n.title, 'x'))
            void compileFilter(schema.notes, (n) => and(eq(n.title, 'x'), not(eq(n.private, true))))
            // @ts-expect-error a filter cannot read a session value
            void compileFilter(schema.notes, () => eq(session.mfa, true))
            // @ts-expect-error a filter cannot read a session value, also inside and
            void compileFilter(schema.notes, (n) => and(eq(n.title, 'x'), eq(session.kind, 'user')))
            // @ts-expect-error a filter cannot read a session value, also inside not and or
            void compileFilter(schema.notes, (n) => or(eq(n.title, 'x'), not(inList(session.kind, ['user']))))
            // @ts-expect-error a filter cannot read a session value as the operand of a field
            void compileFilter(schema.notes, (n) => eq(n.title, session.kind))
        }
        void unused
    })

    it('keeps the session mark when a value is widened (review 30, item 3)', () => {
        const unused = () => {
            // @ts-expect-error a session expression is not a RuleExpr: the mark cannot be lost by a widening
            const wide: RuleExpr = eq(session.mfa, true)
            void compileFilter(schema.notes, () => wide)
            // @ts-expect-error a session expression is not a RuleExpr, also in an array
            const parts: RuleExpr[] = [eq(session.kind, 'user')]
            void compileFilter(schema.notes, () => and(...parts))
            // @ts-expect-error a session expression is not a FilterExpr
            const filter: FilterExpr = eq(session.kind, 'user')
            void filter
            // @ts-expect-error no ordering on a session value
            void lt(session.kind, 'z')
            // @ts-expect-error no ordering on session.package
            void lt(session.package, 'z')
            // @ts-expect-error no ordering on session.reason
            void lt(session.reason, 'z')
            // @ts-expect-error session.package is a text, not a number
            void eq(session.package, 1)
            // @ts-expect-error eq(session.package, null): isNull tests for null
            void eq(session.package, null)
            // @ts-expect-error ne(null, session.reason): isNull tests for null
            void ne(null, session.reason)
            // The positive controls: a text, and `package` as a kind.
            void eq(session.package, 'demo')
            void ne(session.reason, 'support')
            void eq(session.kind, 'package')
            // The positive controls: a rule part holds either; a plain expression is a RuleExpr and a FilterExpr.
            const part: RuleExpr | SessionExpr = eq(session.mfa, true)
            const plain: FilterExpr = eq(user.id, 'x')
            void and(part, plain)
        }
        void unused
    })
})
