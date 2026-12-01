import { describe, expectTypeOf, it } from 'vitest'
import {
    and,
    bool,
    collection,
    date,
    defineSchema,
    enumOf,
    eq,
    gt,
    gte,
    type InferInsert,
    type InferRow,
    int,
    json,
    lt,
    lte,
    ne,
    relation,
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
            // @ts-expect-error the schema has no collection nope
            void schema.nope
            // @ts-expect-error user has no role
            void user.role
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

    it('accepts eq and ne on every field type but json, null with eq, and ordering on text, number, date and id', () => {
        const ok = defineSchema({
            n: collection({
                fields: { title: text(), private: bool(), state: enumOf(['a', 'b']), owner: relation('users'), due: date(), n: int() },
                rules: {
                    read: (note) =>
                        and(
                            eq(note.private, true),
                            ne(note.state, 'a'),
                            eq(note.owner, user.id),
                            eq(note.due, null),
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
