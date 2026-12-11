import { describe, expect, it } from 'vitest'
import { collection, defineSchema, enumOf, eq, type FieldRef, int, relation, text, user } from '../src/schema.ts'

/** A schema of one collection `notes` with these extra options; the options are not type-checked here. */
function notesWith(search: unknown, extra: Record<string, unknown> = {}) {
    return defineSchema({
        notes: collection({
            fields: { title: text({ required: true }), body: text(), count: int(), state: enumOf(['a', 'b']), owner: relation('users'), secret: text() },
            fieldRules: { secret: { read: (row: { owner: FieldRef<'equality'> }) => eq(row.owner, user.id) } },
            ...extra,
            search,
        } as never),
    })
}

describe('search in the schema builder', () => {
    it('the_compiled_output_of_search', () => {
        const words = notesWith({ fields: ['title', 'body'], analyzer: 'words' }).compiled.collections.notes
        expect(words?.search).toEqual({ fields: ['title', 'body'], analyzer: 'words', prefixIndex: true })
        expect(Object.keys(words ?? {})).toEqual(['fields', 'indexes', 'rules', 'search'])
        expect(Object.keys(words?.search ?? {})).toEqual(['fields', 'analyzer', 'prefixIndex'])
        // The defaults: words, and the prefix index.
        expect(notesWith({ fields: ['body'] }).compiled.collections.notes?.search).toEqual({ fields: ['body'], analyzer: 'words', prefixIndex: true })
        expect(notesWith({ fields: ['title'], analyzer: 'english', prefixIndex: false }).compiled.collections.notes?.search).toEqual({
            fields: ['title'],
            analyzer: 'english',
            prefixIndex: false,
        })
        // trigram has no prefix index, also when it is asked for.
        expect(notesWith({ fields: ['title'], analyzer: 'trigram', prefixIndex: true }).compiled.collections.notes?.search).toEqual({
            fields: ['title'],
            analyzer: 'trigram',
            prefixIndex: false,
        })
        // The order of `fields` is the order of the declaration of search.
        expect(notesWith({ fields: ['body', 'title'] }).compiled.collections.notes?.search?.fields).toEqual(['body', 'title'])
        // A collection with no search has no key.
        const plain = defineSchema({ notes: collection({ fields: { title: text() } }) }).compiled.collections.notes
        expect(plain === undefined ? [] : Object.keys(plain)).toEqual(['fields', 'indexes', 'rules'])
    })

    const refused = (search: unknown, message: RegExp) => {
        expect(() => notesWith(search)).toThrow(message)
    }

    it('refuses a key that search does not have', () => {
        refused({ fields: ['title'], tokenize: 'porter' }, /^collection "notes": search: .*"tokenize".*$/)
    })

    it('refuses fields that are not a list, an empty list, and more than 8 names', () => {
        refused({ fields: 'title' }, /^collection "notes": search: fields .*1 to 8/)
        refused({ fields: [] }, /^collection "notes": search: fields .*1 to 8/)
        const nine = ['title', 'body', 'title', 'body', 'title', 'body', 'title', 'body', 'title']
        refused({ fields: nine }, /^collection "notes": search: fields .*1 to 8/)
        refused({}, /^collection "notes": search: fields .*1 to 8/)
    })

    it('refuses a name that is not a field', () => {
        refused({ fields: ['title', 'nope'] }, /^collection "notes": search: "nope" is not a field of the collection/)
        refused({ fields: ['id'] }, /^collection "notes": search: "id" is not a field of the collection/)
    })

    it('refuses a field that is not text', () => {
        refused({ fields: ['count'] }, /^collection "notes": search: the field "count" is int; a search index holds text fields only/)
        refused({ fields: ['state'] }, /^collection "notes": search: the field "state" is enum;/)
        refused({ fields: ['owner'] }, /^collection "notes": search: the field "owner" is relation;/)
    })

    it('refuses a field two times', () => {
        refused({ fields: ['title', 'body', 'title'] }, /^collection "notes": search: the field "title" is given more than once/)
    })

    it('refuses a field that has a read rule', () => {
        refused({ fields: ['title', 'secret'] }, /^collection "notes": search: the field "secret", which has a read rule; a search index cannot hold one$/)
    })

    it('refuses an unknown analyzer and a prefixIndex that is not a boolean', () => {
        refused({ fields: ['title'], analyzer: 'porter' }, /^collection "notes": search: the analyzer "porter" is not one of words, english, trigram/)
        refused({ fields: ['title'], prefixIndex: 'yes' }, /^collection "notes": search: prefixIndex must be a boolean/)
    })

    it('takes search: undefined as no search, and refuses search: null', () => {
        // The type `search?: SearchOptions` allows `undefined`, so the run-time check takes it too.
        const compiled = notesWith(undefined).compiled
        const plain = defineSchema({
            notes: collection({
                fields: { title: text({ required: true }), body: text(), count: int(), state: enumOf(['a', 'b']), owner: relation('users'), secret: text() },
                fieldRules: { secret: { read: (row: { owner: FieldRef<'equality'> }) => eq(row.owner, user.id) } },
            }),
        }).compiled
        expect(JSON.stringify(compiled)).toBe(JSON.stringify(plain))
        expect(Object.keys(compiled.collections.notes ?? {})).toEqual(['fields', 'indexes', 'rules'])
        refused(null, /^collection "notes": search: must be an object/)
    })

    it('the_same_schema_gives_the_same_bytes_two_times', () => {
        const make = () => JSON.stringify(notesWith({ fields: ['title', 'body'], analyzer: 'trigram' }).compiled)
        expect(make()).toBe(make())
    })
})
