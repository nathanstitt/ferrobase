import { describe, expect, it } from 'vitest'
import { checkWriteOps, FerrobaseError, parseServerMessage, type WriteOp } from '../src/protocol.ts'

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

describe('the depth of a json value', () => {
    function nested(depth: number): unknown {
        let value: unknown = 1
        for (let i = 0; i < depth; i++) {
            value = [value]
        }
        return value
    }

    it('may be 64 and no more: 65 rejects locally with invalid_row', () => {
        expect(checkWriteOps(insert({ id: 'i1', data: nested(64) }), jsonData)).toBeNull()
        const error = checkWriteOps(insert({ id: 'i1', data: nested(65) }), jsonData)
        expect(error?.code).toBe('invalid_row')
        expect(error?.message).toContain('"data"')
        expect(error?.message).toContain('64')
        let object: unknown = null
        for (let i = 0; i < 65; i++) {
            object = { k: object }
        }
        expect(checkWriteOps(update({ data: object }), jsonData)?.code).toBe('invalid_row')
    })
})

describe('the numbers of a json value', () => {
    it('refuses an integer that JavaScript cannot hold exactly, as the server does', () => {
        // A JavaScript client gets such a number only from a parsed literal beyond 2^53, which JSON.parse rounds.
        const parsed: unknown = JSON.parse('{"n": 9007199254740993}')
        for (const value of [parsed, [Number.MAX_SAFE_INTEGER + 1], { a: { b: -(2 ** 60) } }, 1.5e16, -1e20]) {
            const error = checkWriteOps(insert({ id: 'i1', data: value }), jsonData)
            expect(error?.code).toBe('invalid_row')
            expect(error?.message).toMatch(/field "data" must be a JSON value .*numbers/)
        }
    })

    it('accepts a safe integer, a fraction and a number that JavaScript writes with an exponent', () => {
        for (const value of [Number.MAX_SAFE_INTEGER, -Number.MAX_SAFE_INTEGER, { a: [1.5, -0.25] }, 1e21, -1.5e300, 5e-324]) {
            expect(checkWriteOps(insert({ id: 'i1', data: value }), jsonData)).toBeNull()
        }
    })
})

describe('parseServerMessage', () => {
    const fullReady = { t: 'ready', protocol: 1, seq: 57, schemaVersion: 'a'.repeat(32), session: 'b'.repeat(32), resumed: true }

    it('reads a ready with every field', () => {
        expect(parseServerMessage(JSON.stringify(fullReady))).toEqual(fullReady)
    })

    it('refuses a ready that lacks a field or has a field of the wrong type', () => {
        for (const key of ['protocol', 'seq', 'schemaVersion', 'session', 'resumed']) {
            const { [key]: _removed, ...without } = fullReady as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        expect(parseServerMessage(JSON.stringify({ ...fullReady, resumed: 'yes' }))).toBeNull()
        expect(parseServerMessage(JSON.stringify({ ...fullReady, session: 1 }))).toBeNull()
    })

    it('reads the supported range of an error, and refuses one that is not a range', () => {
        const error = { t: 'error', code: 'unsupported_protocol', message: 'm', supported: { min: 1, max: 1 } }
        expect(parseServerMessage(JSON.stringify(error))).toEqual(error)
        expect(parseServerMessage(JSON.stringify({ ...error, supported: { min: 1 } }))).toBeNull()
        expect(parseServerMessage(JSON.stringify({ ...error, supported: 'x' }))).toBeNull()
        expect(parseServerMessage(JSON.stringify({ t: 'error', code: 'c', message: 'm', id: 's1' }))).toEqual({ t: 'error', code: 'c', message: 'm', id: 's1' })
    })

    it('reads the until of a snapshot (a null end too), and refuses one that is not {value: scalar}', () => {
        const snapshot = { t: 'snapshot', sub: 's1', rows: [{ id: 'n1' }], seq: 3 }
        expect(parseServerMessage(JSON.stringify(snapshot))).toEqual(snapshot)
        for (const value of ['e', 4, false, null]) {
            expect(parseServerMessage(JSON.stringify({ ...snapshot, until: { value } }))).toEqual({ ...snapshot, until: { value } })
        }
        for (const until of [{}, 'e', null, { value: [1] }, { value: { a: 1 } }]) {
            expect(parseServerMessage(JSON.stringify({ ...snapshot, until })), JSON.stringify(until)).toBeNull()
        }
    })
})
