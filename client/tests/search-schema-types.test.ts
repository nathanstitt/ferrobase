import { describe, expectTypeOf, it } from 'vitest'
import { ferrobaseCollection } from '../src/collection.ts'
import type { Connection } from '../src/connection.ts'
import { ferrobaseSearch } from '../src/search.ts'
import {
    type CollectionDefinition,
    type CollectionHandle,
    collection,
    compileFilter,
    defineSchema,
    enumOf,
    eq,
    exists,
    type InferRow,
    int,
    relation,
    type SearchFieldsOf,
    text,
    user,
} from '../src/schema.ts'

const fields = { title: text({ required: true }), body: text(), count: int(), state: enumOf(['a', 'b']), owner: relation('users') }

const schema = defineSchema({
    notes: collection({ fields, search: { fields: ['title', 'body'], analyzer: 'words' } }),
    plain: collection({ fields }),
})

// Only the types are checked: no function is called with a real connection.
declare const connection: Connection

describe('the types of search in the schema builder', () => {
    it('gives the search fields of a definition and of a handle', () => {
        expectTypeOf<SearchFieldsOf<typeof schema.notes>>().toEqualTypeOf<'title' | 'body'>()
        const definition = collection({ fields, search: { fields: ['body'] } })
        expectTypeOf<SearchFieldsOf<typeof definition>>().toEqualTypeOf<'body'>()
    })

    it('gives never for a collection with no search', () => {
        expectTypeOf<SearchFieldsOf<typeof schema.plain>>().toEqualTypeOf<never>()
    })

    it('gives never for a definition with no search in every form, also one annotated with CollectionDefinition', () => {
        const annotated: CollectionDefinition<typeof fields> = collection({ fields })
        expectTypeOf<SearchFieldsOf<typeof annotated>>().toEqualTypeOf<never>()
        const both = defineSchema({ annotated })
        expectTypeOf<SearchFieldsOf<typeof both.annotated>>().toEqualTypeOf<never>()
        expectTypeOf<SearchFieldsOf<CollectionDefinition>>().toEqualTypeOf<never>()
        expectTypeOf<SearchFieldsOf<CollectionHandle>>().toEqualTypeOf<never>()
        // So `ferrobaseSearch` refuses the handle.
        const refused = () =>
            // @ts-expect-error the collection declares no search.
            ferrobaseSearch({ connection, collection: both.annotated, text: 'fox' })
        expectTypeOf(refused).toBeFunction()
    })

    it('does not change the row with search', () => {
        expectTypeOf<InferRow<typeof schema.notes>>().toEqualTypeOf<InferRow<typeof schema.plain>>()
    })

    it('lets a collection with search go where any collection goes', () => {
        // In defineSchema (above), as the other collection of an exists, to compileFilter and to ferrobaseCollection.
        const searched = collection({ fields, search: { fields: ['title'] } })
        const both = defineSchema({
            searched,
            other: collection({ fields: { note: text() }, rules: { read: () => exists(searched, (row) => eq(row.title, user.id)) } }),
        })
        expectTypeOf<SearchFieldsOf<typeof both.searched>>().toEqualTypeOf<'title'>()
        expectTypeOf(compileFilter(schema.notes, (row) => eq(row.title, 'x'))).not.toBeNever()
        expectTypeOf<ReturnType<typeof ferrobaseCollection<typeof schema.notes>>>().not.toBeNever()
        expectTypeOf(schema.notes).toExtend<CollectionHandle>()
        expectTypeOf(searched).toExtend<CollectionDefinition<typeof fields>>()
    })

    it('refuses a name that is not a field, and a field that is not text', () => {
        // @ts-expect-error 'nope' is not a field of the collection.
        collection({ fields, search: { fields: ['nope'] } })
        // @ts-expect-error an int field cannot be in a search index.
        collection({ fields, search: { fields: ['count'] } })
        // @ts-expect-error an enum field cannot be in a search index.
        collection({ fields, search: { fields: ['state'] } })
        // @ts-expect-error a relation field cannot be in a search index.
        collection({ fields, search: { fields: ['owner'] } })
        // @ts-expect-error a search index has at least one field.
        collection({ fields, search: { fields: [] } })
        // @ts-expect-error an analyzer of another name.
        collection({ fields, search: { fields: ['title'], analyzer: 'porter' } })
    })
})
