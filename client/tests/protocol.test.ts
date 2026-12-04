import { describe, expect, it } from 'vitest'
import { checkWriteOps, FerrobaseError, parseServerMessage, PROTOCOL_VERSION, type WriteOp } from '../src/protocol.ts'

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
        const snapshot = { t: 'snapshot', sub: 's1', rows: [{ id: 'n1' }], seq: 3 }
        expect(parseServerMessage(JSON.stringify(snapshot))).toEqual(snapshot)
        for (const value of ['e', 4, false, null]) {
            expect(parseServerMessage(JSON.stringify({ ...snapshot, until: { value } }))).toEqual({ ...snapshot, until: { value } })
        }
        for (const until of [{}, 'e', null, { value: [1] }, { value: { a: 1 } }]) {
            expect(parseServerMessage(JSON.stringify({ ...snapshot, until })), JSON.stringify(until)).toBeNull()
        }
    })

    it('reads a delta (the JSON of spec section 5), and refuses one that lacks a field or has a field of the wrong type', () => {
        const text = '{"t":"delta","sub":"s9","since":57,"seq":63,"rows":[{"id":"n4","title":"c","private":false,"owner":"bob","_version":2}],"deletes":["n2","n8"]}'
        expect(parseServerMessage(text)).toEqual({ t: 'delta', sub: 's9', since: 57, seq: 63, rows: [{ id: 'n4', title: 'c', private: false, owner: 'bob', _version: 2 }], deletes: ['n2', 'n8'] })
        const delta = { t: 'delta', sub: 's9', since: 57, seq: 63, rows: [], deletes: [] }
        expect(parseServerMessage(JSON.stringify(delta))).toEqual(delta)
        for (const key of ['sub', 'since', 'seq', 'rows', 'deletes'] as const) {
            const { [key]: _left, ...without } = delta
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        for (const wrong of [{ since: '57' }, { seq: null }, { rows: [1] }, { deletes: [3] }, { deletes: 'n2' }, { sub: 9 }]) {
            expect(parseServerMessage(JSON.stringify({ ...delta, ...wrong })), JSON.stringify(wrong)).toBeNull()
        }
    })
})

describe('aggregate frames (protocol 2)', () => {
    const group = { key: ['alice'], values: { notes: 3, last: 'c', none: null, flag: true } }

    it('reads an aggSnapshot and an aggChange, with a key of any scalar kind and an empty key', () => {
        const snapshot = { t: 'aggSnapshot', agg: 'a1', seq: 57, groups: [group, { key: [], values: { all: 5 } }, { key: [null, 1, 'x', false], values: {} }] }
        expect(parseServerMessage(JSON.stringify(snapshot))).toEqual(snapshot)
        const change = { t: 'aggChange', agg: 'a1', seq: 63, upserts: [group], deletes: [['bob'], [], [null, 2]] }
        expect(parseServerMessage(JSON.stringify(change))).toEqual(change)
    })

    it('refuses an aggSnapshot or an aggChange with a missing or wrong field', () => {
        const snapshot = { t: 'aggSnapshot', agg: 'a1', seq: 57, groups: [group] }
        const change = { t: 'aggChange', agg: 'a1', seq: 63, upserts: [group], deletes: [['bob']] }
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
            { ...snapshot, groups: [{ key: 'alice', values: {} }] },
            { ...snapshot, groups: [{ key: [['nested']], values: {} }] },
            { ...snapshot, groups: [{ key: [], values: { a: [1] } }] },
            { ...snapshot, groups: [{ key: [], values: null }] },
            { ...snapshot, groups: [{ values: {} }] },
            { ...change, deletes: ['bob'] },
            { ...change, deletes: [[{ a: 1 }]] },
            { ...change, upserts: [{ key: [], values: { a: {} } }] },
            { ...change, agg: 1 },
        ]
        for (const frame of bad) {
            expect(parseServerMessage(JSON.stringify(frame)), JSON.stringify(frame)).toBeNull()
        }
    })
})

describe('expand frames (protocol 3)', () => {
    const author = { id: 'alice', name: 'Alice', _version: 3 }

    it('speaks protocol 3', () => {
        expect(PROTOCOL_VERSION).toBe(3)
    })

    it('reads a snapshot with expanded nodes, a back node with its capped parents, and a node with no rows', () => {
        const snapshot = {
            t: 'snapshot',
            sub: 's4',
            rows: [{ id: 'n1', author: 'alice', _version: 1 }],
            seq: 57,
            expanded: [
                { path: 'author', collection: 'notes/authors', rows: [author] },
                { path: 'comments_via_note', collection: 'notes/comments', rows: [], capped: ['n1'] },
                { path: 'comments_via_note.author', collection: 'notes/authors', rows: [] },
            ],
        }
        expect(parseServerMessage(JSON.stringify(snapshot))).toEqual(snapshot)
        const window = { ...snapshot, until: { value: 'x' } }
        expect(parseServerMessage(JSON.stringify(window))).toEqual(window)
    })

    it('refuses a snapshot whose expanded is not a list of nodes', () => {
        const node = { path: 'author', collection: 'notes/authors', rows: [author] }
        const base = { t: 'snapshot', sub: 's4', rows: [], seq: 57 }
        const bad: unknown[] = [
            { ...base, expanded: null },
            { ...base, expanded: node },
            { ...base, expanded: [{ ...node, path: 1 }] },
            { ...base, expanded: [{ collection: 'notes/authors', rows: [] }] },
            { ...base, expanded: [{ ...node, collection: null }] },
            { ...base, expanded: [{ path: 'author', collection: 'notes/authors' }] },
            { ...base, expanded: [{ ...node, rows: [1] }] },
            { ...base, expanded: [{ ...node, capped: 'n1' }] },
            { ...base, expanded: [{ ...node, capped: [1] }] },
            { ...base, expanded: [{ ...node, capped: null }] },
        ]
        for (const frame of bad) {
            expect(parseServerMessage(JSON.stringify(frame)), JSON.stringify(frame)).toBeNull()
        }
    })

    it('reads a change of a node row by its path, for each event', () => {
        const frames = [
            { t: 'change', sub: 's4', seq: 58, path: 'author', event: 'insert', row: author },
            { t: 'change', sub: 's4', seq: 58, path: 'author', event: 'update', row: author },
            { t: 'change', sub: 's4', seq: 59, path: 'comments_via_note', event: 'delete', id: 'c1' },
        ]
        for (const frame of frames) {
            expect(parseServerMessage(JSON.stringify(frame))).toEqual(frame)
        }
        expect(parseServerMessage(JSON.stringify({ t: 'change', sub: 's4', seq: 58, event: 'insert', row: author }))).not.toHaveProperty('path')
    })

    it('refuses a change whose path is not a string', () => {
        for (const path of [null, 1, ['author'], {}]) {
            const frame = { t: 'change', sub: 's4', seq: 58, path, event: 'insert', row: author }
            expect(parseServerMessage(JSON.stringify(frame)), JSON.stringify(path)).toBeNull()
        }
    })

    it('reads a cap frame and refuses one with a missing or wrong field', () => {
        const cap = { t: 'cap', sub: 's4', seq: 60, path: 'comments_via_note', parent: 'n1', capped: true }
        expect(parseServerMessage(JSON.stringify(cap))).toEqual(cap)
        expect(parseServerMessage(JSON.stringify({ ...cap, capped: false }))).toEqual({ ...cap, capped: false })
        for (const key of ['sub', 'seq', 'path', 'parent', 'capped']) {
            const { [key]: _removed, ...without } = cap as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        for (const wrong of [{ capped: 'true' }, { capped: null }, { parent: 1 }, { path: null }, { seq: '60' }, { sub: 4 }]) {
            expect(parseServerMessage(JSON.stringify({ ...cap, ...wrong })), JSON.stringify(wrong)).toBeNull()
        }
    })
})
