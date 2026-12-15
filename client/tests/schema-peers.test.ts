import { describe, expect, it } from 'vitest'
import { and, collection, defineSchema, eq, exists, peerCollection, relation, text } from '../src/schema.ts'

const deals = () =>
    defineSchema({
        deals: collection({
            fields: { note: relation('notes/notes') },
            rules: { read: (d) => exists(peerCollection('notes/notes', ['private']), (n) => and(eq(n.id, d.note), eq(n.private, false))) },
        }),
    })

describe('peerCollection', () => {
    it('compiles an exists on a collection of a required peer, and a relation to it, with the address', () => {
        const compiled = deals().compiled.collections.deals
        expect(compiled?.fields.note).toMatchObject({ type: 'relation', target: 'notes/notes' })
        expect(compiled?.rules.read).toEqual({ _exists: { _collection: 'notes/notes', _on: { id: { _field: 'note' }, private: false } } })
    })

    it('is not a collection of the schema', () => {
        expect(() => defineSchema({ x: peerCollection('notes/notes', []) })).toThrow(/peerCollection.*notes\/notes.*not a collection of this schema/)
    })

    it('refuses a condition on a field that it does not name', () => {
        const make = () =>
            defineSchema({
                deals: collection({
                    fields: { note: relation('notes/notes') },
                    rules: { read: (d) => exists(peerCollection('notes/notes', ['private']), (n) => eq((n as unknown as { other: never }).other, d.note)) },
                }),
            })
        expect(make).toThrow(/the field "other"/)
    })

    it('refuses an address or a field name that is not valid', () => {
        expect(() => peerCollection('notes' as never, [])).toThrow(/address/)
        expect(() => peerCollection('Notes/notes', [])).toThrow(/address/)
        expect(() => peerCollection('notes/notes/more', [])).toThrow(/address/)
        expect(() => peerCollection('notes/notes', ['Bad'])).toThrow(/field/)
        expect(() => peerCollection('notes/notes', ['id'])).toThrow(/field/)
    })

    it('keeps a collection of its own as before: the twin of the refusals', () => {
        const schema = defineSchema({ notes: collection({ fields: { title: text() }, rules: { read: () => and() } }) })
        expect(schema.compiled.collections.notes?.fields.title).toMatchObject({ type: 'text' })
    })
})
