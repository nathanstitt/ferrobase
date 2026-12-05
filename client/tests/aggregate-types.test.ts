// The row types of `ferrobaseAggregate` and what its options refuse at compile time. `expectTypeOf` does
// nothing at run time: `tsc` and the vitest type check read this file. A line with `@ts-expect-error` must
// be a compile error, so that a type that stops refusing it fails the check.

import { createCollection } from '@tanstack/db'
import { describe, expectTypeOf, it } from 'vitest'
import notes from '../../example/packages/notes/schema.ts'
import { type AggregateRow, type CollectionHandle, type Connection, ferrobaseAggregate, type GroupField, type MeasureOf } from '../src/index.ts'
import { bool, collection, date, defineSchema, enumOf, eq, int, json, real, relation, text, user } from '../src/schema.ts'
import kinds from './fixtures/kinds/schema.ts'

// A collection with a field of every kind, one of them with a read rule.
const schema = defineSchema({
    things: collection({
        fields: {
            title: text({ required: true }),
            nick: text(),
            count: int({ default: 0 }),
            score: real(),
            done: bool({ default: false }),
            due: date(),
            state: enumOf(['draft', 'done'], { default: 'draft' }),
            data: json<{ a: number }>(),
            owner: relation('users', { required: true }),
            secret: text(),
        },
        fieldRules: { secret: { read: (thing) => eq(thing.owner, user.id) } },
    }),
    // A field named `key` (the server's schema refuses it: it is a SQLite keyword; the client's types do not know that).
    keyed: collection({ fields: { key: text(), size: int() } }),
})

// The types are what these tests check. A connection that is never called is enough: no sync starts.
const connection = {} as Connection

/** Code that only the type check reads: it is not run (a `where` that names an unknown field would throw). */
function typeOnly(_code: () => void): void {}

/** The row type of the options that `ferrobaseAggregate` returns (TanStack DB adds its virtual properties to the rows of a collection). */
type RowOf<T> = T extends { getKey: (row: infer R) => unknown } ? R : never
type Things = typeof schema.things
type Notes = typeof notes.notes

describe('AggregateRow', () => {
    it('count is a number; max of title is string | null; a group field has the type of the field', () => {
        expectTypeOf<
            AggregateRow<
                Notes,
                readonly ['owner'],
                readonly [{ readonly fn: 'count'; readonly as: 'notes' }, { readonly fn: 'max'; readonly field: 'title'; readonly as: 'last' }]
            >
        >().toEqualTypeOf<{ key: string; owner: string; notes: number; last: string | null }>()
    })

    it('count alone with no group field: key and the measure', () => {
        expectTypeOf<AggregateRow<Notes, readonly [], readonly [{ readonly fn: 'count'; readonly as: 'all' }]>>().toEqualTypeOf<{ key: string; all: number }>()
    })

    it('one and two group fields keep their types, a nullable field includes null', () => {
        expectTypeOf<AggregateRow<Things, readonly ['state'], readonly [{ readonly fn: 'count'; readonly as: 'n' }]>>().toEqualTypeOf<{ key: string; state: 'draft' | 'done'; n: number }>()
        expectTypeOf<AggregateRow<Things, readonly ['owner', 'nick'], readonly [{ readonly fn: 'count'; readonly as: 'n' }]>>().toEqualTypeOf<{
            key: string
            owner: string
            nick: string | null
            n: number
        }>()
        expectTypeOf<AggregateRow<Things, readonly ['done', 'due'], readonly [{ readonly fn: 'count'; readonly as: 'n' }]>>().toEqualTypeOf<{
            key: string
            done: boolean
            due: number | null
            n: number
        }>()
    })

    it('each function: count is number; sum and avg are number | null; min and max are the field type | null', () => {
        type R = AggregateRow<
            Things,
            readonly [],
            readonly [
                { readonly fn: 'count'; readonly as: 'c' },
                { readonly fn: 'count'; readonly field: 'nick'; readonly as: 'cn' },
                { readonly fn: 'sum'; readonly field: 'count'; readonly as: 's' },
                { readonly fn: 'avg'; readonly field: 'score'; readonly as: 'a' },
                { readonly fn: 'min'; readonly field: 'due'; readonly as: 'lo' },
                { readonly fn: 'max'; readonly field: 'state'; readonly as: 'hi' },
                { readonly fn: 'min'; readonly field: 'done'; readonly as: 'flag' },
                { readonly fn: 'max'; readonly field: 'nick'; readonly as: 'nickMax' },
                { readonly fn: 'max'; readonly field: 'id'; readonly as: 'idMax' },
            ]
        >
        expectTypeOf<R>().toEqualTypeOf<{
            key: string
            c: number
            cn: number
            s: number | null
            a: number | null
            lo: number | null
            hi: 'draft' | 'done' | null
            flag: boolean | null
            nickMax: string | null
            idMax: string | null
        }>()
    })
})

describe('ferrobaseAggregate infers the row of its options', () => {
    it('the example: count, a group field, and a max of a text field', () => {
        const byOwner = (
            ferrobaseAggregate({
                connection,
                package: 'notes',
                collection: notes.notes,
                where: (note) => eq(note.private, false),
                groupBy: ['owner'],
                measures: [
                    { fn: 'count', as: 'notes' },
                    { fn: 'max', field: 'title', as: 'last' },
                ],
            })
        )
        expectTypeOf<RowOf<typeof byOwner>>().toEqualTypeOf<{ key: string; owner: string; notes: number; last: string | null }>()
    })

    it('count alone, with no groupBy', () => {
        const total = ferrobaseAggregate({ connection, package: 'notes', collection: notes.notes, measures: [{ fn: 'count', as: 'all' }] })
        expectTypeOf<RowOf<typeof total>>().toEqualTypeOf<{ key: string; all: number }>()
        // The collection's rows carry TanStack DB's virtual properties too.
        expectTypeOf(createCollection(total).get('[]')?.all).toEqualTypeOf<number | undefined>()
    })

    it('two group fields and every function', () => {
        const wide = (
            ferrobaseAggregate({
                connection,
                package: 'kinds',
                collection: kinds.things,
                groupBy: ['state', 'done'],
                measures: [
                    { fn: 'count', as: 'n' },
                    { fn: 'sum', field: 'count', as: 'total' },
                    { fn: 'avg', field: 'score', as: 'mean' },
                    { fn: 'min', field: 'due', as: 'first' },
                    { fn: 'max', field: 'title', as: 'last' },
                ],
            })
        )
        expectTypeOf<RowOf<typeof wide>>().toEqualTypeOf<{
            key: string
            state: 'draft' | 'done'
            done: boolean
            n: number
            total: number | null
            mean: number | null
            first: number | null
            last: string | null
        }>()
    })

    it('the key of the collection is a string', () => {
        const total = createCollection(ferrobaseAggregate({ connection, package: 'notes', collection: notes.notes, measures: [{ fn: 'count', as: 'all' }] }))
        expectTypeOf(total.get).parameter(0).toEqualTypeOf<string>()
    })
})

describe('what the types refuse', () => {
    it('a measure on a field that does not exist', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: notes.notes,
                // @ts-expect-error: the notes have no field "nope"
                measures: [{ fn: 'max', field: 'nope', as: 'x' }],
            })
            ferrobaseAggregate({
                connection,
                collection: notes.notes,
                // @ts-expect-error: the notes have no field "nope"
                measures: [{ fn: 'count', field: 'nope', as: 'x' }],
            })
        })
    })

    it('a group field that does not exist', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: notes.notes,
                // @ts-expect-error: the notes have no field "nope"
                groupBy: ['nope'],
                measures: [{ fn: 'count', as: 'n' }],
            })
        })
    })

    it('a groupBy of three fields', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: kinds.things,
                // @ts-expect-error: a groupBy has at most 2 fields
                groupBy: ['state', 'done', 'owner'],
                measures: [{ fn: 'count', as: 'n' }],
            })
            // Two are the most that the type takes.
            ferrobaseAggregate({ connection, collection: kinds.things, groupBy: ['state', 'done'], measures: [{ fn: 'count', as: 'n' }] })
        })
    })

    it('a sum or an avg of a field that is not a number (text, bool, enum, relation, json)', () => {
        typeOnly(() => {
            for (const field of ['title', 'done', 'state', 'owner', 'data'] as const) {
                expectTypeOf<MeasureOf<typeof kinds.things>>().not.toMatchTypeOf<{ fn: 'sum'; field: typeof field; as: string }>()
                expectTypeOf<MeasureOf<typeof kinds.things>>().not.toMatchTypeOf<{ fn: 'avg'; field: typeof field; as: string }>()
            }
            ferrobaseAggregate({
                connection,
                collection: kinds.things,
                // @ts-expect-error: a sum needs a number field
                measures: [{ fn: 'sum', field: 'title', as: 'x' }],
            })
            ferrobaseAggregate({
                connection,
                collection: kinds.things,
                // @ts-expect-error: an avg needs a number field
                measures: [{ fn: 'avg', field: 'done', as: 'x' }],
            })
            ferrobaseAggregate({ connection, collection: kinds.things, measures: [{ fn: 'sum', field: 'count', as: 'x' }, { fn: 'avg', field: 'score', as: 'y' }] })
        })
    })

    it('a sum or an avg with no field, and a min or a max with no field', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: kinds.things,
                // @ts-expect-error: a sum needs a field
                measures: [{ fn: 'sum', as: 'x' }],
            })
            ferrobaseAggregate({
                connection,
                collection: kinds.things,
                // @ts-expect-error: a max needs a field
                measures: [{ fn: 'max', as: 'x' }],
            })
        })
    })

    it('a json field: not a group field, not a measure field', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: kinds.things,
                // @ts-expect-error: a json field cannot be grouped
                groupBy: ['data'],
                measures: [{ fn: 'count', as: 'n' }],
            })
            ferrobaseAggregate({
                connection,
                collection: kinds.things,
                // @ts-expect-error: a json field cannot have a min
                measures: [{ fn: 'min', field: 'data', as: 'x' }],
            })
        })
    })

    it('a field with a read rule: not a group field, not a measure field (the server refuses it for every user)', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: schema.things,
                // @ts-expect-error: "secret" has a read rule
                groupBy: ['secret'],
                measures: [{ fn: 'count', as: 'n' }],
            })
            ferrobaseAggregate({
                connection,
                collection: schema.things,
                // @ts-expect-error: "secret" has a read rule
                measures: [{ fn: 'max', field: 'secret', as: 'x' }],
            })
            ferrobaseAggregate({
                connection,
                collection: schema.things,
                // @ts-expect-error: "secret" has a read rule
                measures: [{ fn: 'count', field: 'secret', as: 'x' }],
            })
            ferrobaseAggregate({
                connection,
                collection: kinds.cards,
                // @ts-expect-error: "note" has a read rule
                groupBy: ['note'],
                measures: [{ fn: 'count', as: 'n' }],
            })
            // A filter on that field is allowed: the server reads a hidden value as null.
            ferrobaseAggregate({ connection, collection: schema.things, where: (thing) => eq(thing.secret, 'x'), measures: [{ fn: 'count', as: 'n' }] })
        })
    })

    it('a group field named key, and a measure named key: a row has a key of its own', () => {
        typeOnly(() => {
            expectTypeOf<GroupField<typeof schema.keyed>>().toEqualTypeOf<'id' | 'size'>()
            ferrobaseAggregate({
                connection,
                collection: schema.keyed,
                // @ts-expect-error: a group field cannot be named key
                groupBy: ['key'],
                measures: [{ fn: 'count', as: 'n' }],
            })
            ferrobaseAggregate({
                connection,
                collection: notes.notes,
                // @ts-expect-error: a measure cannot be named key
                measures: [{ fn: 'count', as: 'key' }],
            })
            // The field named key can be a measure's field.
            ferrobaseAggregate({ connection, collection: schema.keyed, measures: [{ fn: 'max', field: 'key', as: 'last' }] })
        })
    })

    it('no measure: measures is an empty list', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: notes.notes,
                // @ts-expect-error: an aggregate has at least one measure
                measures: [],
            })
        })
    })

    it('a measure with an unknown function', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: notes.notes,
                // @ts-expect-error: there is no "median"
                measures: [{ fn: 'median', field: 'title', as: 'x' }],
            })
        })
    })

    it('a where that names a field that the collection does not have', () => {
        typeOnly(() => {
            ferrobaseAggregate({
                connection,
                collection: notes.notes,
                // @ts-expect-error: the notes have no field "nope"
                where: (note) => eq(note.nope, 1),
                measures: [{ fn: 'count', as: 'n' }],
            })
        })
    })
})

describe('what the types cannot see: the server refuses it with invalid_aggregate', () => {
    it('a sum of a date and a group by a real field have the type of a number field', () => {
        typeOnly(() => {
            // A date and an int are both `number`, a real and an int too: the types keep no difference, the server checks the kind.
            ferrobaseAggregate({ connection, collection: kinds.things, measures: [{ fn: 'sum', field: 'due', as: 'x' }] })
            ferrobaseAggregate({ connection, collection: kinds.things, groupBy: ['score'], measures: [{ fn: 'count', as: 'n' }] })
        })
    })

    it('exports the helper types', () => {
        typeOnly(() => {
            expectTypeOf<GroupField<Notes>>().toEqualTypeOf<'id' | 'title' | 'private' | 'owner' | 'author'>()
            expectTypeOf<Notes>().toExtend<CollectionHandle>()
        })
    })
})
