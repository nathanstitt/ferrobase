import { describe, expectTypeOf, it } from 'vitest'
import {
    bool,
    collection,
    date,
    defineSchema,
    enumOf,
    eq,
    type InferInsert,
    type InferRow,
    int,
    json,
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
