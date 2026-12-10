// The types of `ferrobaseSearch` (1d spec section 11.2). The checks are made by `tsc`; vitest runs the file.

import { createCollection } from '@tanstack/db'
import { describe, expectTypeOf, it } from 'vitest'
import { type Connection, type FerrobaseRow, ferrobaseSearch, type SearchRow } from '../src/index.ts'
import { collection, defineSchema, eq, type FieldRef, json, relation, text, user } from '../src/schema.ts'

const fields = { title: text({ required: true }), body: text(), data: json(), owner: relation('users'), secret: text() }

const schema = defineSchema({
    notes: collection({
        fields,
        fieldRules: { secret: { read: (row: { owner: FieldRef<'equality'> }) => eq(row.owner, user.id) } },
        search: { fields: ['title', 'body'] },
    }),
    plain: collection({ fields: { title: text({ required: true }) } }),
})

// Only the types are checked: no function below is called with a real connection.
declare const connection: Connection

/** The row type of the collection that `ferrobaseSearch` makes from `config`. */
type RowOf<Config> = Config extends { getKey: (row: infer R) => string } ? R : never

describe('the types of ferrobaseSearch', () => {
    it('refuses a collection with no search, a field that is not a search field, and an order on a json field', () => {
        const refused = () => {
            // @ts-expect-error the collection declares no search.
            ferrobaseSearch({ connection, collection: schema.plain, text: 'fox' })
            // @ts-expect-error `owner` is not a field of the search index.
            ferrobaseSearch({ connection, collection: schema.notes, text: 'fox', fields: ['owner'] })
            // @ts-expect-error a json field cannot order a search.
            ferrobaseSearch({ connection, collection: schema.notes, text: 'fox', orderBy: [{ field: 'data', direction: 'asc' }] })
            ferrobaseSearch({
                connection,
                collection: schema.notes,
                text: 'fox',
                fields: ['body'],
                orderBy: [
                    { field: 'title', direction: 'asc' },
                    { field: 'id', direction: 'desc', nulls: 'first' },
                ],
            })
        }
        expectTypeOf(refused).toBeFunction()
    })

    it('gives a row with _snippets of the asked fields, and none with no snippets', () => {
        type WithSnippet = RowOf<ReturnType<typeof ferrobaseSearch<typeof schema.notes, 'title'>>>
        expectTypeOf<WithSnippet['_snippets']>().toEqualTypeOf<{ readonly title?: readonly string[] } | undefined>()
        const options = () => ferrobaseSearch({ connection, collection: schema.notes, text: 'fox', snippets: [{ field: 'title', tokens: 8 }] })
        expectTypeOf<RowOf<ReturnType<typeof options>>>().toEqualTypeOf<WithSnippet>()
        type Plain = RowOf<ReturnType<typeof ferrobaseSearch<typeof schema.notes>>>
        expectTypeOf<keyof NonNullable<Plain['_snippets']>>().toEqualTypeOf<never>()
    })

    it('has utils.search and utils.ignored, and the fields of FerrobaseRow, a field with a read rule optional', () => {
        const make = () => createCollection(ferrobaseSearch({ connection, collection: schema.notes, text: 'fox' }))
        type Hits = ReturnType<typeof make>
        expectTypeOf<Hits['utils']['search']>().toEqualTypeOf<(text: string) => Promise<void>>()
        expectTypeOf<Hits['utils']['ignored']>().toEqualTypeOf<() => readonly string[]>()
        type Hit = SearchRow<typeof schema.notes>
        expectTypeOf<Hit>().toExtend<FerrobaseRow<typeof schema.notes>>()
        expectTypeOf<Hit['title']>().toEqualTypeOf<string>()
        expectTypeOf<Hit['_version']>().toEqualTypeOf<number>()
        expectTypeOf<undefined>().toExtend<Hit['secret']>()
        expectTypeOf<Hit>().not.toHaveProperty('nope')
    })
})
