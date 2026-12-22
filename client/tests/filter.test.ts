import { describe, expect, it } from 'vitest'
import { and, eq, type Filter, fieldRefs, filterAddress, inList, isNull, ne, not, type OtherRef, or, toFilterJson } from '../src/filter.ts'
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
    it('F7 refuses each part that a filter of server code cannot hold, at any depth', () => {
        const { user, exists, ferrobaseTables } = schema
        let other: OtherRef<'ordered'> | undefined
        const inExists = exists(ferrobaseTables.users, (row) => {
            other = row.id
            return eq(row.id, user.id)
        })
        if (other === undefined) {
            throw new Error('exists did not call its condition')
        }
        // A made expression is not frozen: a test can put a part into it that no builder function puts there.
        const withUserInList = inList(note.title, ['a']) as unknown as { in: unknown[] }
        withUserInList.in[0] = user.id
        const withNullInList = inList(note.title, ['a']) as unknown as { in: [unknown, unknown[]] }
        withNullInList.in[1].push({ value: null })
        const withHandMade = and(eq(note.title, 'a')) as unknown as { and: unknown[] }
        withHandMade.and.push({ eq: [{ field: 'title' }, { value: 'b' }] })
        const withHandMadeField = eq(note.title, 'a') as unknown as { eq: unknown[] }
        withHandMadeField.eq[0] = { field: 'title' }
        const userValue = /uses a value of the user, which is for rules only/
        const nullHint = /use isNull\(x\), or not\(isNull\(x\)\)$/
        const cases: [string, Filter, RegExp][] = [
            ['user.id on the left', eq(user.id, note.title), userValue],
            ['user.id on the right', eq(note.title, user.id), userValue],
            ['user.role on the left', ne(user.role, note.title), userValue],
            ['user.role on the right', ne(note.title, user.role), userValue],
            ['user.id in isNull', isNull(user.id), userValue],
            ['user.id in place of the field of inList', withUserInList as unknown as Filter, userValue],
            ['a field of the other collection of exists', eq(other, 'x'), /a field of the other collection of an exists, which is for rules only/],
            ['exists', inExists, /uses exists, which is for rules only/],
            ['a nested null', and(not(eq(note.title, null))), nullHint],
            ['a null on the left', eq(null, note.title), nullHint],
            ['a null in a list', withNullInList as unknown as Filter, nullHint],
            ['a nested object that the module did not make', withHandMade as unknown as Filter, /did not make/],
            ['a field object that the module did not make', withHandMadeField as unknown as Filter, /eq has an operand that is an object that this module did not make/],
        ]
        for (const [name, filter, message] of cases) {
            expect(() => toFilterJson(filter), name).toThrow(message)
        }
    })
    it('F8 gives isNull of a literal a true message', () => {
        expect(() => toFilterJson(isNull('x'))).toThrow(/isNull takes a field of the collection, not a literal/)
        expect(() => toFilterJson(isNull(null))).toThrow(/^toFilterJson: isNull takes a field of the collection, not null; use isNull\(x\), or not\(isNull\(x\)\)$/)
    })
    it('F9 exports only the public names', async () => {
        const module = await import('../src/filter.ts')
        expect(Object.keys(module).sort()).toEqual(
            ['and', 'eq', 'fieldRefs', 'filterAddress', 'gt', 'gte', 'inList', 'isFilter', 'isNull', 'lt', 'lte', 'ne', 'not', 'or', 'toFilterJson'].sort()
        )
    })
    it('F10 a filter carries its JSON writer under Symbol.for(ferrobase.filter)', () => {
        const key = Symbol.for('ferrobase.filter')
        const filter = and(eq(note.owner, 'u1'), not(isNull(note.title)))
        const descriptor = Object.getOwnPropertyDescriptor(filter, key)
        expect(descriptor?.enumerable).toBe(false)
        expect(descriptor?.writable).toBe(false)
        expect(Object.isFrozen(descriptor?.value)).toBe(true)
        const write = descriptor?.value as () => { json: unknown; address: string | undefined }
        expect(write.call(filter)).toEqual({ json: toFilterJson(filter), address: 'notes/notes' })
        expect(Object.keys(filter)).toEqual(['and'])
        const nullish = eq(note.title, null as never)
        expect(() => (Object.getOwnPropertyDescriptor(nullish, key)?.value as () => unknown).call(nullish)).toThrow(
            /use isNull\(x\), or not\(isNull\(x\)\)$/
        )
    })
})
