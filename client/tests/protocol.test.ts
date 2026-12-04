import { describe, expect, it } from 'vitest'
import { checkWriteOps, FerrobaseError, parseServerMessage, PROTOCOL_VERSION, type WriteOp } from '../src/protocol.ts'
import { testId } from './helpers.ts'

function insert(row: Record<string, unknown>): WriteOp[] {
    return [{ op: 'insert', collection: 'app/items', row } as WriteOp]
}

function update(set: Record<string, unknown>): WriteOp[] {
    return [{ op: 'update', collection: 'app/items', id: testId('i1'), set } as WriteOp]
}

const noJson: ReadonlySet<string> = new Set()
const jsonData: ReadonlySet<string> = new Set(['data'])

describe('checkWriteOps', () => {
    it('accepts scalars for any field', () => {
        expect(checkWriteOps(insert({ id: testId('i1'), title: 't', count: 2, done: false, note: null }), noJson)).toBeNull()
    })

    it('refuses an object or an array for a field that is not a json field, and names the field', () => {
        for (const value of [{ a: 1 }, [1, 2]]) {
            for (const ops of [insert({ id: testId('i1'), data: value }), update({ data: value })]) {
                const error = checkWriteOps(ops, noJson)
                expect(error).toBeInstanceOf(FerrobaseError)
                expect(error?.code).toBe('invalid_row')
                expect(error?.message).toContain('"data"')
            }
        }
    })

    it('accepts an object, an array and any plain value for a json field', () => {
        for (const value of [{ a: [1, { b: null }] }, [1, 'two'], 'text', 3.5, true, null]) {
            expect(checkWriteOps(insert({ id: testId('i1'), data: value }), jsonData)).toBeNull()
            expect(checkWriteOps(update({ data: value }), jsonData)).toBeNull()
        }
    })

    it('refuses a json value that JSON cannot carry', () => {
        const cyclic: Record<string, unknown> = {}
        cyclic.self = cyclic
        for (const value of [{ a: Number.NaN }, [Infinity], { a: undefined }, { f: () => 1 }, cyclic, new Date(0), { a: 1n }]) {
            const error = checkWriteOps(insert({ id: testId('i1'), data: value }), jsonData)
            expect(error?.code).toBe('invalid_row')
            expect(error?.message).toContain('"data"')
        }
    })

    it('still refuses an object for another field when the json set has other names', () => {
        expect(checkWriteOps(insert({ id: testId('i1'), title: { a: 1 } }), jsonData)?.code).toBe('invalid_row')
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
        expect(checkWriteOps(insert({ id: testId('i1'), data: nested(64) }), jsonData)).toBeNull()
        const error = checkWriteOps(insert({ id: testId('i1'), data: nested(65) }), jsonData)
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
            const error = checkWriteOps(insert({ id: testId('i1'), data: value }), jsonData)
            expect(error?.code).toBe('invalid_row')
            expect(error?.message).toMatch(/field "data" must be a JSON value .*numbers/)
        }
    })

    it('accepts a safe integer, a fraction and a number that JavaScript writes with an exponent', () => {
        for (const value of [Number.MAX_SAFE_INTEGER, -Number.MAX_SAFE_INTEGER, { a: [1.5, -0.25] }, 1e21, -1.5e300, 5e-324]) {
            expect(checkWriteOps(insert({ id: testId('i1'), data: value }), jsonData)).toBeNull()
        }
    })
})

describe('parseServerMessage', () => {
    const limits = {
        maxFrameBytes: 1_048_576,
        maxLimit: 1000,
        maxSnapshotRows: 10_000,
        maxSubscriptions: 100,
        writeKeyRetentionSeconds: 604_800,
        ratePerSecond: 50,
        rateBurst: 200,
    }
    const fullReady = { t: 'ready', protocol: 1, seq: 57, schemaVersion: 'a'.repeat(32), session: 'b'.repeat(32), resumed: true, limits }

    it('reads a ready with every field', () => {
        expect(parseServerMessage(JSON.stringify(fullReady))).toEqual(fullReady)
    })

    it('refuses a ready that lacks a field or has a field of the wrong type', () => {
        for (const key of ['protocol', 'seq', 'schemaVersion', 'session', 'resumed', 'limits']) {
            const { [key]: _removed, ...without } = fullReady as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        expect(parseServerMessage(JSON.stringify({ ...fullReady, resumed: 'yes' }))).toBeNull()
        expect(parseServerMessage(JSON.stringify({ ...fullReady, session: 1 }))).toBeNull()
    })

    it('refuses a ready whose limits lack a number or have a wrong one', () => {
        for (const key of Object.keys(limits)) {
            const { [key]: _removed, ...without } = limits as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: without })), key).toBeNull()
            expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, [key]: '1' } })), key).toBeNull()
        }
        expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: null }))).toBeNull()
    })

    it('reads a pong', () => {
        expect(parseServerMessage('{"t":"pong"}')).toEqual({ t: 'pong' })
    })

    it('reads the supported range of an error, and refuses one that is not a range', () => {
        const error = { t: 'error', code: 'unsupported_protocol', message: 'm', supported: { min: 1, max: 1 } }
        expect(parseServerMessage(JSON.stringify(error))).toEqual(error)
        expect(parseServerMessage(JSON.stringify({ ...error, supported: { min: 1 } }))).toBeNull()
        expect(parseServerMessage(JSON.stringify({ ...error, supported: 'x' }))).toBeNull()
        expect(parseServerMessage(JSON.stringify({ t: 'error', code: 'c', message: 'm', id: 's1' }))).toEqual({ t: 'error', code: 'c', message: 'm', id: 's1' })
    })

    it('reads the until of a snapshot (a null end too), and refuses one that is not {value: scalar}', () => {
        const snapshot = { t: 'snapshot', sub: 's1', rows: [{ id: testId('n1') }], seq: 3 }
        expect(parseServerMessage(JSON.stringify(snapshot))).toEqual(snapshot)
        for (const value of ['e', 4, false, null]) {
            expect(parseServerMessage(JSON.stringify({ ...snapshot, until: { value } }))).toEqual({ ...snapshot, until: { value } })
        }
        for (const until of [{}, 'e', null, { value: [1] }, { value: { a: 1 } }]) {
            expect(parseServerMessage(JSON.stringify({ ...snapshot, until })), JSON.stringify(until)).toBeNull()
        }
    })

    it('reads a delta (the JSON of spec section 5), and refuses one that lacks a field or has a field of the wrong type', () => {
        const [n4, bob, n2, n8] = ['n4', 'bob', 'n2', 'n8'].map(testId)
        const text = `{"t":"delta","sub":"s9","since":57,"seq":63,"rows":[{"id":"${n4}","title":"c","private":false,"owner":"${bob}","_version":2}],"deletes":["${n2}","${n8}"]}`
        expect(parseServerMessage(text)).toEqual({ t: 'delta', sub: 's9', since: 57, seq: 63, rows: [{ id: n4, title: 'c', private: false, owner: bob, _version: 2 }], deletes: [n2, n8] })
        const delta = { t: 'delta', sub: 's9', since: 57, seq: 63, rows: [], deletes: [] }
        expect(parseServerMessage(JSON.stringify(delta))).toEqual(delta)
        for (const key of ['sub', 'since', 'seq', 'rows', 'deletes'] as const) {
            const { [key]: _left, ...without } = delta
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        for (const wrong of [{ since: '57' }, { seq: null }, { rows: [1] }, { deletes: [3] }, { deletes: testId('n2') }, { sub: 9 }]) {
            expect(parseServerMessage(JSON.stringify({ ...delta, ...wrong })), JSON.stringify(wrong)).toBeNull()
        }
    })
})

describe('aggregate frames (protocol 2)', () => {
    const group = { key: [testId('alice')], values: { notes: 3, last: 'c', none: null, flag: true } }

    it('speaks protocol 2', () => {
        expect(PROTOCOL_VERSION).toBe(2)
    })

    it('reads an aggSnapshot and an aggChange, with a key of any scalar kind and an empty key', () => {
        const snapshot = { t: 'aggSnapshot', agg: 'a1', seq: 57, groups: [group, { key: [], values: { all: 5 } }, { key: [null, 1, 'x', false], values: {} }] }
        expect(parseServerMessage(JSON.stringify(snapshot))).toEqual(snapshot)
        const change = { t: 'aggChange', agg: 'a1', seq: 63, upserts: [group], deletes: [[testId('bob')], [], [null, 2]] }
        expect(parseServerMessage(JSON.stringify(change))).toEqual(change)
    })

    it('refuses an aggSnapshot or an aggChange with a missing or wrong field', () => {
        const snapshot = { t: 'aggSnapshot', agg: 'a1', seq: 57, groups: [group] }
        const change = { t: 'aggChange', agg: 'a1', seq: 63, upserts: [group], deletes: [[testId('bob')]] }
        for (const key of ['agg', 'seq', 'groups']) {
            const { [key]: _removed, ...without } = snapshot as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        for (const key of ['agg', 'seq', 'upserts', 'deletes']) {
            const { [key]: _removed, ...without } = change as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        const bad: unknown[] = [
            { ...snapshot, groups: 'x' },
            { ...snapshot, groups: [{ key: testId('alice'), values: {} }] },
            { ...snapshot, groups: [{ key: [['nested']], values: {} }] },
            { ...snapshot, groups: [{ key: [], values: { a: [1] } }] },
            { ...snapshot, groups: [{ key: [], values: null }] },
            { ...snapshot, groups: [{ values: {} }] },
            { ...change, deletes: [testId('bob')] },
            { ...change, deletes: [[{ a: 1 }]] },
            { ...change, upserts: [{ key: [], values: { a: {} } }] },
            { ...change, agg: 1 },
        ]
        for (const frame of bad) {
            expect(parseServerMessage(JSON.stringify(frame)), JSON.stringify(frame)).toBeNull()
        }
    })
})
