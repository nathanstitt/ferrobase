import { describe, expect, it } from 'vitest'
import { checkWriteOps, FerrobaseError, type WriteOp } from '../src/protocol.ts'

function insert(row: Record<string, unknown>): WriteOp[] {
    return [{ op: 'insert', collection: 'app/items', row } as WriteOp]
}

function update(set: Record<string, unknown>): WriteOp[] {
    return [{ op: 'update', collection: 'app/items', id: 'i1', set } as WriteOp]
}

const noJson: ReadonlySet<string> = new Set()
const jsonData: ReadonlySet<string> = new Set(['data'])

describe('checkWriteOps', () => {
    it('accepts scalars for any field', () => {
        expect(checkWriteOps(insert({ id: 'i1', title: 't', count: 2, done: false, note: null }), noJson)).toBeNull()
    })

    it('refuses an object or an array for a field that is not a json field, and names the field', () => {
        for (const value of [{ a: 1 }, [1, 2]]) {
            for (const ops of [insert({ id: 'i1', data: value }), update({ data: value })]) {
                const error = checkWriteOps(ops, noJson)
                expect(error).toBeInstanceOf(FerrobaseError)
                expect(error?.code).toBe('invalid_row')
                expect(error?.message).toContain('"data"')
            }
        }
    })

    it('accepts an object, an array and any plain value for a json field', () => {
        for (const value of [{ a: [1, { b: null }] }, [1, 'two'], 'text', 3.5, true, null]) {
            expect(checkWriteOps(insert({ id: 'i1', data: value }), jsonData)).toBeNull()
            expect(checkWriteOps(update({ data: value }), jsonData)).toBeNull()
        }
    })

    it('refuses a json value that JSON cannot carry', () => {
        const cyclic: Record<string, unknown> = {}
        cyclic.self = cyclic
        for (const value of [{ a: Number.NaN }, [Infinity], { a: undefined }, { f: () => 1 }, cyclic, new Date(0), { a: 1n }]) {
            const error = checkWriteOps(insert({ id: 'i1', data: value }), jsonData)
            expect(error?.code).toBe('invalid_row')
            expect(error?.message).toContain('"data"')
        }
    })

    it('still refuses an object for another field when the json set has other names', () => {
        expect(checkWriteOps(insert({ id: 'i1', title: { a: 1 } }), jsonData)?.code).toBe('invalid_row')
    })
})
