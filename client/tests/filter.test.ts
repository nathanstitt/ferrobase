import { describe, expect, it } from 'vitest'
import { and, eq, fieldRefs, filterAddress, inList, isNull, not, or, toFilterJson } from '../src/filter.ts'
import * as schema from '../src/schema.ts'

const note = fieldRefs('notes/notes', ['id', 'title', 'private', 'owner', 'author'])
const author = fieldRefs('notes/authors', ['id', 'name'])

describe('the filter module', () => {
    it('F1 writes the public filter JSON', () => {
        expect(toFilterJson(and(eq(note.owner, 'u1'), eq(note.private, false)))).toEqual({
            _and: [{ owner: { _eq: 'u1' } }, { private: { _eq: false } }],
        })
        expect(toFilterJson(or(isNull(note.author), not(inList(note.author, ['a', 'b']))))).toEqual({
            // The canonical form writes `not` of `in` as `_nin` (2b revised spec, section 5).
            _or: [{ author: { _is_null: true } }, { author: { _nin: ['a', 'b'] } }],
        })
    })
    it('F2 refuses a null literal in each comparison and in a list, with the hint', () => {
        const hint = /use isNull\(x\), or not\(isNull\(x\)\)$/
        for (const name of ['eq', 'ne', 'lt', 'lte', 'gt', 'gte'] as const) {
            const build = schema[name] as (a: unknown, b: unknown) => never
            expect(() => toFilterJson(build(note.title, null)), name).toThrow(hint)
        }
        expect(() => toFilterJson(inList(note.title, ['a', null as never]))).toThrow(hint)
    })
    it('F3 has one brand set for the schema module and the filter module', () => {
        expect(schema.eq).toBe(eq)
        expect(() => schema.and(eq(note.owner, 'u1'))).not.toThrow()
    })
    it('F4 knows the collection of a filter and refuses two collections', () => {
        expect(filterAddress(eq(note.owner, 'u1'))).toBe('notes/notes')
        expect(() => filterAddress(and(eq(note.owner, 'u1'), eq(author.name, 'x')))).toThrow(/notes\/notes.*notes\/authors|two collections/)
    })
    it('F5 refuses an object that the module did not make', () => {
        expect(() => toFilterJson({ eq: [{ field: 'owner' }, { value: 'u1' }] } as never)).toThrow(/did not make/)
    })
    it('F6 gives a json field no accessor', () => {
        expect(Object.keys(fieldRefs('a/b', ['id']))).toEqual(['id'])
    })
})
