import { describe, expect, it, vi } from 'vitest'
import {
    and,
    bool,
    collection,
    date,
    defineSchema,
    enumOf,
    eq,
    type FieldRef,
    gt,
    gte,
    int,
    json,
    lt,
    lte,
    ne,
    not,
    or,
    real,
    relation,
    text,
    user,
} from '../src/schema.ts'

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
            formatVersion: 1,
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
                            or: [
                                { eq: [{ field: 'private' }, { value: false }] },
                                { eq: [{ field: 'owner' }, { user: 'id' }] },
                            ],
                        },
                        create: { eq: [{ field: 'owner' }, { user: 'id' }] },
                        update: { eq: [{ field: 'owner' }, { user: 'id' }] },
                        delete: { eq: [{ field: 'owner' }, { user: 'id' }] },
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
        const rule = vi.fn((row: Record<'id' | 'title', FieldRef>) => eq(row.id, row.title))
        const { compiled } = defineSchema({ n: collection({ fields: { title: text() }, rules: { read: rule } }) })
        expect(rule).toHaveBeenCalledTimes(1)
        expect(compiled.collections.n?.rules.read).toEqual({ eq: [{ field: 'id' }, { field: 'title' }] })
    })

    it('lets a row own the id: eq(row.id, user.id)', () => {
        const { compiled } = defineSchema({
            users2: collection({ fields: {}, rules: { read: (row) => eq(row.id, user.id) } }),
        })
        expect(compiled.collections.users2?.rules.read).toEqual({ eq: [{ field: 'id' }, { user: 'id' }] })
    })

    it('builds every operator and wraps literals', () => {
        expect(eq('a', 1)).toEqual({ eq: [{ value: 'a' }, { value: 1 }] })
        expect(ne(null, true)).toEqual({ ne: [{ value: null }, { value: true }] })
        expect(lt(1, 2)).toEqual({ lt: [{ value: 1 }, { value: 2 }] })
        expect(lte(1, 2)).toEqual({ lte: [{ value: 1 }, { value: 2 }] })
        expect(gt(1, 2)).toEqual({ gt: [{ value: 1 }, { value: 2 }] })
        expect(gte(1, 2)).toEqual({ gte: [{ value: 1 }, { value: 2 }] })
        expect(and(eq(1, 1), not(eq(1, 2)))).toEqual({
            and: [{ eq: [{ value: 1 }, { value: 1 }] }, { not: { eq: [{ value: 1 }, { value: 2 }] } }],
        })
        expect(user.id).toEqual({ user: 'id' })
    })

    it('throws, naming the collection and the field, when a rule reads a field that does not exist', () => {
        expect(() =>
            defineSchema({
                notes: collection({
                    fields: { title: text() },
                    rules: { read: (row) => eq((row as unknown as { missing: FieldRef }).missing, 1) },
                }),
            })
        ).toThrow(/notes.*read.*missing|notes.*missing/s)
    })
})

describe('defineSchema', () => {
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
})
