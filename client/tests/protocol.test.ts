import { and, createCollection, createLiveQueryCollection, eq, inArray, isNull, isUndefined, not, or } from '@tanstack/db'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { compileFilter, type Connection, connect, ferrobaseAggregate, ferrobaseCollection, type RowRefs } from '../src/index.ts'
import {
    checkWriteOps,
    type ClientMessage,
    type Expr,
    FerrobaseError,
    parseServerMessage,
    PROTOCOL_VERSION,
    type ServerErrorCode,
    type WriteOp,
} from '../src/protocol.ts'
import { bool, collection, defineSchema, and as ruleAnd, eq as ruleEq, isNull as ruleIsNull, lt as ruleLt, not as ruleNot, or as ruleOr, inList, type RuleExpr, text } from '../src/schema.ts'
import { type FakeSocket, fakeSockets, fakeToken, READY_TIME, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

function insert(row: Record<string, unknown>): WriteOp[] {
    return [{ op: 'insert', collection: 'demo/items', row } as WriteOp]
}

function update(set: Record<string, unknown>): WriteOp[] {
    return [{ op: 'update', collection: 'demo/items', id: testId('i1'), set } as WriteOp]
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
        callLimitMs: 10_000,
        maxCallsInFlight: 16,
        maxChannels: 64,
        maxChannelBytes: 16_384,
        maxDocuments: 32,
        maxUpdateBytes: 262_144,
        chunkBytes: 262_144,
        chunkWindow: 8,
        maxTransferBytes: 67_108_864,
        yjsRatePerSecond: 100,
        yjsRateBurst: 400,
    }
    const yjsLimitKeys = ['maxDocuments', 'maxUpdateBytes', 'chunkBytes', 'chunkWindow', 'maxTransferBytes', 'yjsRatePerSecond', 'yjsRateBurst']
    const user = { id: testId('alice'), role: 'member' }
    const auth = { kind: 'user', mfa: false, scopes: null, package: null, reason: null }
    const fullReady = { t: 'ready', protocol: 1, seq: 57, schemaVersion: 'a'.repeat(32), session: 'b'.repeat(32), resumed: true, time: READY_TIME, user, auth, limits }

    it('reads a ready with every field', () => {
        expect(parseServerMessage(JSON.stringify(fullReady))).toEqual(fullReady)
        const token = { ...fullReady, auth: { kind: 'api_token', mfa: false, scopes: ['read', 'write'], package: null, reason: null } }
        expect(parseServerMessage(JSON.stringify(token))).toEqual(token)
        // A session that a package route started: its kind, its package and its reason.
        const started = { ...fullReady, auth: { kind: 'package', mfa: false, scopes: null, package: 'demo', reason: 'demo visit' } }
        expect(parseServerMessage(JSON.stringify(started))).toEqual(started)
    })

    it('refuses a ready that lacks a field or has a field of the wrong type', () => {
        for (const key of ['protocol', 'seq', 'schemaVersion', 'session', 'resumed', 'time', 'user', 'auth', 'limits']) {
            const { [key]: _removed, ...without } = fullReady as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        expect(parseServerMessage(JSON.stringify({ ...fullReady, resumed: 'yes' }))).toBeNull()
        expect(parseServerMessage(JSON.stringify({ ...fullReady, session: 1 }))).toBeNull()
        // 1c spec section 9.2: `user` is {id, role}; `auth` is {kind, mfa, scopes} with a known kind.
        for (const wrong of [
            { user: { id: 1, role: 'member' } },
            { user: { id: testId('alice') } },
            { auth: { ...auth, kind: 'root' } },
            { auth: { ...auth, mfa: 'no' } },
            { auth: { kind: 'user', mfa: false } },
            { auth: { ...auth, scopes: ['read', 3] } },
            { auth: { ...auth, package: 1 } },
            { auth: { ...auth, reason: false } },
            { auth: { kind: 'user', mfa: false, scopes: null } },
        ]) {
            expect(parseServerMessage(JSON.stringify({ ...fullReady, ...wrong })), JSON.stringify(wrong)).toBeNull()
        }
    })

    it('reads the ready of a share connection, with no user, and refuses a null user of any other kind (2d spec section 14.5)', () => {
        const share = { ...fullReady, resumed: false, user: null, auth: { kind: 'share', mfa: false, scopes: null, package: null, reason: null } }
        expect(parseServerMessage(JSON.stringify(share))).toEqual(share)
        expect(parseServerMessage(JSON.stringify({ ...fullReady, user: null })), 'a user session with no user').toBeNull()
        expect(parseServerMessage(JSON.stringify({ ...share, user })), 'a share with a user').toBeNull()
        const { user: _removed, ...noUser } = share
        expect(parseServerMessage(JSON.stringify(noUser)), 'a share with no user field').toBeNull()
    })

    it('reads a token frame (1c spec section 9.2), and refuses one that lacks a field', () => {
        const frame = { t: 'token', id: 't1', token: 'eyJ.a.b', expiresAt: 1_765_400_000_000 }
        expect(parseServerMessage(JSON.stringify(frame))).toEqual(frame)
        for (const key of ['id', 'token', 'expiresAt'] as const) {
            const { [key]: _left, ...without } = frame
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        const request: ClientMessage = { t: 'token', id: 't1' }
        const hello: ClientMessage = { t: 'hello', protocol: PROTOCOL_VERSION, token: 'eyJ.a.b', schemaVersion: null, build: null, platform: null }
        const codes: ServerErrorCode[] = ['invalid_token', 'token_expired', 'session_ended', 'user_disabled', 'not_allowed', 'insufficient_scope']
        expect([request.t, hello.t, codes.length]).toEqual(['token', 'hello', 6])
    })

    it('reads the optional key limits of a ready (keyValues, keySetBytes, connectionKeyValues), and takes a ready with unknown fields', () => {
        const keyLimits = { keyValues: 10_000, keySetBytes: 1_048_576, connectionKeyValues: 100_000 }
        expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, ...keyLimits, later: 1 } }))).toEqual({ ...fullReady, limits: { ...limits, ...keyLimits } })
        expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, keyValues: 5 } }))).toEqual({ ...fullReady, limits: { ...limits, keyValues: 5 } })
        // An optional limit that is not a positive safe integer is left out (fix pass 2, F8).
        for (const bad of ['5', 0, -3, 2.5, Number.MAX_SAFE_INTEGER + 2, null]) {
            expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, keyValues: bad, keySetBytes: bad, connectionKeyValues: bad } })), String(bad)).toEqual(fullReady)
        }
    })

    it('refuses a ready whose limits lack a number or have a wrong one', () => {
        for (const key of Object.keys(limits)) {
            const { [key]: _removed, ...without } = limits as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: without })), key).toBeNull()
            // `ratePerSecond` may be 0 (a burst, then no refill); each other required limit is at least 1 on the server.
            const bads = key === 'ratePerSecond' ? ['1', -1, 2.5, null] : ['1', 0, -1, 2.5, null]
            for (const bad of bads) {
                expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, [key]: bad } })), `${key} ${String(bad)}`).toBeNull()
            }
        }
        expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: null }))).toBeNull()
    })

    it('takes a ready with a rate of 0, and refuses one with a burst of 0', () => {
        const zeroRate = parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, ratePerSecond: 0 } }))
        expect(zeroRate?.t === 'ready' ? zeroRate.limits.ratePerSecond : null).toBe(0)
        expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, rateBurst: 0 } }))).toBeNull()
    })

    it('reads the seven Yjs limits of a ready, and refuses a ready that lacks one (plan 2d-3 Task 8, X12)', () => {
        const parsed = parseServerMessage(JSON.stringify(fullReady))
        const read = parsed?.t === 'ready' ? yjsLimitKeys.map((key) => (parsed.limits as unknown as Record<string, unknown>)[key]) : []
        expect(read).toEqual([32, 262_144, 262_144, 8, 67_108_864, 100, 400])
        for (const key of yjsLimitKeys) {
            const { [key]: _removed, ...without } = limits as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: without })), key).toBeNull()
            for (const bad of ['1', 0, -1, 2.5, null]) {
                expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, [key]: bad } })), `${key} ${String(bad)}`).toBeNull()
            }
        }
    })

    it('types a hello with exactly one of token and share (plan 2d-3 Task 8)', () => {
        const share: ClientMessage = { t: 'hello', protocol: PROTOCOL_VERSION, share: 's1', schemaVersion: null, build: null, platform: null }
        // @ts-expect-error a hello with both credentials is not a ClientMessage (tsc --noEmit checks this line)
        const both: ClientMessage = { t: 'hello', protocol: PROTOCOL_VERSION, token: 'a', share: 'b', schemaVersion: null, build: null, platform: null }
        // @ts-expect-error a hello with neither credential is not a ClientMessage
        const neither: ClientMessage = { t: 'hello', protocol: PROTOCOL_VERSION, schemaVersion: null, build: null, platform: null }
        expect([share, both, neither].map((message) => message.t)).toEqual(['hello', 'hello', 'hello'])
    })

    it('reads a callResult in both forms, and refuses one that lacks a field', () => {
        const withSeq = { t: 'callResult', id: 'c7', ok: true, value: { merged: 3 }, seq: 4182 }
        expect(parseServerMessage(JSON.stringify(withSeq))).toEqual(withSeq)
        const noSeq = { t: 'callResult', id: 'c7', ok: true, value: null }
        expect(parseServerMessage(JSON.stringify(noSeq))).toEqual(noSeq)
        const failed = { t: 'callResult', id: 'c8', ok: false, error: { code: 'rejected', message: 'the contact is locked', reason: 'locked', seq: 4182 } }
        expect(parseServerMessage(JSON.stringify(failed))).toEqual(failed)
        const plain = { t: 'callResult', id: 'c8', ok: false, error: { code: 'unknown_function', message: 'no such function' } }
        expect(parseServerMessage(JSON.stringify(plain))).toEqual(plain)
        for (const wrong of [
            { t: 'callResult', ok: true, value: 1 },
            { t: 'callResult', id: 'c7', ok: true },
            { t: 'callResult', id: 'c7', ok: true, value: 1, seq: '4' },
            { t: 'callResult', id: 'c8', ok: false },
            { t: 'callResult', id: 'c8', ok: false, error: { code: 'x', message: 'y', seq: 'z' } },
            { t: 'callResult', id: 'c8', ok: 'no', value: 1 },
        ]) {
            expect(parseServerMessage(JSON.stringify(wrong)), JSON.stringify(wrong)).toBeNull()
        }
    })

    it('reads the four channel frames, and refuses one that lacks a field or has a wrong type', () => {
        const frames = [
            { t: 'chready', id: 'h1' },
            { t: 'chmsg', id: 'h1', data: { x: 120, y: 44 }, from: '01JF8YZ0A1B2C3D4E5F6G7H8J9', at: 1_797_465_600_000 },
            { t: 'chmsg', id: 'h1', data: null, from: null, at: 5 },
            { t: 'chgap', id: 'h1', dropped: 12 },
            { t: 'chclosed', id: 'h1', code: 'not_allowed', message: 'the user can no longer read the board' },
        ]
        for (const frame of frames) {
            expect(parseServerMessage(JSON.stringify(frame)), JSON.stringify(frame)).toEqual(frame)
        }
        for (const wrong of [
            { t: 'chready' },
            { t: 'chmsg', id: 'h1', from: null, at: 5 },
            { t: 'chmsg', id: 'h1', data: 1, at: 5 },
            { t: 'chmsg', id: 'h1', data: 1, from: 7, at: 5 },
            { t: 'chmsg', id: 'h1', data: 1, from: null, at: '5' },
            { t: 'chgap', id: 'h1' },
            { t: 'chgap', id: 'h1', dropped: '1' },
            { t: 'chclosed', id: 'h1', code: 'not_allowed' },
            { t: 'chclosed', id: 'h1', code: 1, message: 'm' },
        ]) {
            expect(parseServerMessage(JSON.stringify(wrong)), JSON.stringify(wrong)).toBeNull()
        }
    })

    it('reads the channel limits of a ready, and refuses a ready without them', () => {
        expect(parseServerMessage(JSON.stringify(fullReady))).toEqual(fullReady)
        for (const key of ['maxChannels', 'maxChannelBytes']) {
            const { [key]: _removed, ...without } = limits as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: without })), key).toBeNull()
            expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: { ...limits, [key]: '1' } })), key).toBeNull()
        }
    })

    it('reads the call limits of a ready, and refuses a ready without them', () => {
        expect(parseServerMessage(JSON.stringify(fullReady))).toEqual(fullReady)
        for (const key of ['callLimitMs', 'maxCallsInFlight']) {
            const { [key]: _removed, ...without } = limits as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify({ ...fullReady, limits: without })), key).toBeNull()
        }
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

    it('reads the limit of an error (answer, subscription, connection, set); an unknown or wrong limit is left out (fix pass 2, F1)', () => {
        const error = { t: 'error', code: 'too_many_rows', message: 'm', id: 'k1', n: 3 }
        for (const limit of ['answer', 'subscription', 'connection', 'set']) {
            expect(parseServerMessage(JSON.stringify({ ...error, limit }))).toEqual({ ...error, limit })
        }
        expect(parseServerMessage(JSON.stringify({ ...error, limit: 'later' }))).toEqual(error)
        expect(parseServerMessage(JSON.stringify({ ...error, limit: 3 }))).toEqual(error)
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

describe('the field and the reason of a failed write (protocol 6)', () => {
    const connections: Connection[] = []
    afterEach(() => {
        for (const connection of connections.splice(0)) connection.close()
        vi.useRealTimers()
    })

    it('reads field and reason of a writeResult error, and takes an error with neither', () => {
        const rejected = { t: 'writeResult', id: 'w1', ok: false, error: { code: 'rejected', message: 'A note needs a title', field: 'title', reason: 'title_required' } }
        expect(parseServerMessage(JSON.stringify(rejected))).toEqual(rejected)
        const plain = { t: 'writeResult', id: 'w1', ok: false, error: { code: 'server_error', message: 'the server could not do this write' } }
        expect(parseServerMessage(JSON.stringify(plain))).toEqual(plain)
        const wrong = { t: 'writeResult', id: 'w1', ok: false, error: { code: 'rejected', message: 'x', field: 5 } }
        expect(parseServerMessage(JSON.stringify(wrong))).toBeNull()
    })

    it('a rejected write gives a FerrobaseError with its field and reason', async () => {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory })
        connections.push(connection)
        const socket = fakes.sockets[0] as FakeSocket
        socket.fireOpen()
        socket.receive(ready())
        const pending = connection.write([{ op: 'insert', collection: 'notes/notes', row: { id: testId('n1'), title: ' ' } }])
        const sent = socket.frames().at(-1) as unknown as { id: string }
        socket.receive({ t: 'writeResult', id: sent.id, ok: false, error: { code: 'rejected', message: 'A note needs a title', field: 'title', reason: 'title_required' } })
        const error = await pending.then(
            () => null,
            (failure: unknown) => failure
        )
        expect(error).toBeInstanceOf(FerrobaseError)
        const { code, message, field, reason } = error as FerrobaseError
        expect({ code, message, field, reason }).toEqual({ code: 'rejected', message: 'A note needs a title', field: 'title', reason: 'title_required' })
    })
})

describe('ready (protocol 6)', () => {
    it('a ready with no time is not valid', () => {
        // JSON.stringify leaves out a key whose value is undefined.
        expect(parseServerMessage(JSON.stringify({ ...ready(), time: undefined }))).toBeNull()
    })

    it('a ready with a time that is not a number is not valid', () => {
        expect(parseServerMessage(JSON.stringify({ ...ready(), time: 'x' }))).toBeNull()
    })

    it('a ready with a time that is not finite is not valid', () => {
        // JSON.parse reads 1e400 as Infinity: a number, but no time.
        const text = JSON.stringify(ready()).replace(`"time":${READY_TIME}`, '"time":1e400')
        expect(text).toContain('"time":1e400')
        expect(parseServerMessage(text)).toBeNull()
    })

    it('a ready with a time is valid and keeps it', () => {
        expect(parseServerMessage(JSON.stringify(ready()))).toMatchObject({ t: 'ready', time: READY_TIME })
    })
})

describe('frames of protocol 6: search', () => {
    const snapshot = { t: 'snapshot', sub: 's7', rows: [{ id: testId('n1'), title: 'The quick fox', _version: 3 }], seq: 91 }

    it('speaks protocol 9', () => {
        expect(PROTOCOL_VERSION).toBe(9)
    })

    it('has a sub with search (the JSON of 1d spec section 8.1) and the code invalid_search', () => {
        const sub: ClientMessage = {
            t: 'sub',
            id: 's7',
            collection: 'notes/notes',
            where: null,
            search: { text: 'quick fo', prefix: true, fields: ['title'], snippets: [{ field: 'body', tokens: 16 }] },
            orderBy: [{ field: 'id', direction: 'desc', nulls: 'last' }],
            limit: 50,
        }
        const code: ServerErrorCode = 'invalid_search'
        expect([sub.t, code]).toEqual(['sub', 'invalid_search'])
    })

    it('reads a snapshot whose row has _snippets and keeps them', () => {
        const row = { ...snapshot.rows[0], _snippets: { body: ['Then the ', 'quick', ' brown ', 'fox', ' went …'] } }
        const withSnippets = { ...snapshot, until: { value: testId('n1') }, rows: [row] }
        expect(parseServerMessage(JSON.stringify(withSnippets))).toEqual(withSnippets)
    })

    it('reads the ignored terms of a snapshot and keeps them; refuses ignored that is not a list of strings', () => {
        const withIgnored = { ...snapshot, ignored: ['ox', 'zz'] }
        expect(parseServerMessage(JSON.stringify(withIgnored))).toEqual(withIgnored)
        expect(parseServerMessage(JSON.stringify(snapshot))).toEqual(snapshot)
        for (const ignored of [null, 'ox', [1], [['ox']]]) {
            expect(parseServerMessage(JSON.stringify({ ...snapshot, ignored })), JSON.stringify(ignored)).toBeNull()
        }
    })

    it('reads an error with invalid_search', () => {
        const error = { t: 'error', code: 'invalid_search', message: 'a sub with search has no until', id: 's7' }
        expect(parseServerMessage(JSON.stringify(error))).toEqual(error)
    })

    it('reads an error with too_many_rows and the limit search, and keeps the limit', () => {
        const error = { t: 'error', code: 'too_many_rows', message: 'the search reads too many rows; narrow the search', id: 's7', limit: 'search' }
        expect(parseServerMessage(JSON.stringify(error))).toEqual(error)
    })
})

describe('aggregate frames (protocol 2)', () => {
    const group = { key: [testId('alice')], values: { notes: 3, last: 'c', none: null, flag: true } }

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

describe('frames of protocol 4: expanded, keyed and the n of an error', () => {
    const author = { id: testId('alice'), name: 'Alice', _version: 3 }
    const node = { path: 'author', collection: 'notes/authors', rows: [author] }
    const back = { path: 'comments_via_note', collection: 'notes/comments', rows: [], capped: [testId('n1')] }
    // A field `expanded` that is not a list of nodes.
    const badExpanded: unknown[] = [
        null,
        node,
        [{ ...node, path: 1 }],
        [{ collection: 'notes/authors', rows: [] }],
        [{ ...node, collection: null }],
        [{ path: 'author', collection: 'notes/authors' }],
        [{ ...node, rows: [1] }],
        [{ ...node, capped: testId('n1') }],
        [{ ...node, capped: [1] }],
        [{ ...node, capped: null }],
    ]

    it('reads a snapshot with expanded nodes, a back node with its capped parents, and a node with no rows', () => {
        const snapshot = {
            t: 'snapshot',
            sub: 's4',
            rows: [{ id: testId('n1'), author: testId('alice'), _version: 1 }],
            seq: 57,
            expanded: [node, back, { path: 'comments_via_note.author', collection: 'notes/authors', rows: [] }],
        }
        expect(parseServerMessage(JSON.stringify(snapshot))).toEqual(snapshot)
        const window = { ...snapshot, until: { value: 'x' } }
        expect(parseServerMessage(JSON.stringify(window))).toEqual(window)
    })

    it('reads expanded on a delta, on an insert and an update, and on a keyed; refuses one that is not a list of nodes', () => {
        const frames = [
            { t: 'snapshot', sub: 's4', rows: [], seq: 57 },
            { t: 'delta', sub: 's4', since: 50, seq: 57, rows: [], deletes: [] },
            { t: 'change', sub: 's4', seq: 58, event: 'insert', row: author },
            { t: 'change', sub: 's4', seq: 58, event: 'update', row: author },
            { t: 'keyed', sub: 'k1', n: 1, seq: 58, values: [testId('alice')], rows: [author], full: true },
        ]
        for (const frame of frames) {
            expect(parseServerMessage(JSON.stringify(frame)), frame.t).toEqual(frame)
            const expanded = { ...frame, expanded: [node, back] }
            expect(parseServerMessage(JSON.stringify(expanded)), frame.t).toEqual(expanded)
            for (const bad of badExpanded) {
                expect(parseServerMessage(JSON.stringify({ ...frame, expanded: bad })), `${frame.t} ${JSON.stringify(bad)}`).toBeNull()
            }
        }
    })

    it('reads the keyed of spec section 8: full with no deletes, and a delta (full false) with its deletes', () => {
        const text = `{"t":"keyed","sub":"k1","n":1,"seq":58,"values":["${testId('a2')}"],"rows":[],"deletes":[],"full":false}`
        expect(parseServerMessage(text)).toEqual({ t: 'keyed', sub: 'k1', n: 1, seq: 58, values: [testId('a2')], rows: [], deletes: [], full: false })
        const full = { t: 'keyed', sub: 'k1', n: 2, seq: 59, values: [], rows: [], full: true }
        expect(parseServerMessage(JSON.stringify(full))).toEqual(full)
    })

    it('refuses a keyed with a missing or wrong field, deletes with full, or no deletes with full false', () => {
        const keyed = { t: 'keyed', sub: 'k1', n: 1, seq: 58, values: [testId('a2')], rows: [author], full: true }
        for (const key of ['sub', 'n', 'seq', 'values', 'rows', 'full']) {
            const { [key]: _removed, ...without } = keyed as Record<string, unknown>
            expect(parseServerMessage(JSON.stringify(without)), key).toBeNull()
        }
        const wrong: object[] = [{ sub: 1 }, { n: '1' }, { seq: null }, { values: [1] }, { values: testId('a2') }, { rows: [1] }, { full: 'true' }, { full: true, deletes: [] }, { full: false }, { full: false, deletes: [1] }]
        for (const change of wrong) {
            expect(parseServerMessage(JSON.stringify({ ...keyed, ...change })), JSON.stringify(change)).toBeNull()
        }
    })

    it('reads the n of an error beside its id, and refuses an n that is not a number', () => {
        const error = { t: 'error', code: 'invalid_keys', message: 'a key subscription holds at most 3 values', id: 'k1', n: 4 }
        expect(parseServerMessage(JSON.stringify(error))).toEqual(error)
        for (const n of ['4', null, [4]]) {
            expect(parseServerMessage(JSON.stringify({ ...error, n })), JSON.stringify(n)).toBeNull()
        }
    })

    it('has no cap frame and no path on a change: a cap is not valid, and a path is not read', () => {
        expect(parseServerMessage(JSON.stringify({ t: 'cap', sub: 's4', seq: 60, path: 'comments_via_note', parent: testId('n1'), capped: true }))).toBeNull()
        const change = parseServerMessage(JSON.stringify({ t: 'change', sub: 's4', seq: 58, path: 'author', event: 'insert', row: author }))
        expect(change).toEqual({ t: 'change', sub: 's4', seq: 58, event: 'insert', row: author })
    })
})

// ---- The JSON form of a filter in the frames that leave the client (protocol 3, spec section 5) ----

// A collection of the fake app: the fake socket needs no server, so it can have the field `author`.
const fakeApp = defineSchema({
    notes: collection({
        fields: { title: text({ required: true }), private: bool({ required: true }), author: text() },
        rules: { read: () => ruleAnd() },
    }),
})

const FILTER_SESSION = 'f'.repeat(32)

interface SentFrame {
    t: string
    id: string
    where?: unknown
    since?: number
    until?: unknown
    limit?: number
    protocol?: number
}

describe('the filter of each frame that leaves the client', () => {
    const connections: Connection[] = []
    afterEach(() => {
        for (const connection of connections.splice(0)) connection.close()
        vi.useRealTimers()
    })

    function openFake() {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const reports: FerrobaseError[] = []
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, random: () => 0.5, onProtocolError: (error) => reports.push(error) })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        const frames = (index: number, t: string) => (socket(index).frames() as SentFrame[]).filter((frame) => frame.t === t)
        const notes = createCollection(ferrobaseCollection({ connection, package: 'demo', collection: fakeApp.notes }))
        return { connection, socket, frames, notes, reports }
    }

    const flush = () => vi.advanceTimersByTimeAsync(0)

    it('hello sends protocol 9', async () => {
        const { socket } = openFake()
        socket(0).fireOpen()
        await flush()
        expect(socket(0).frames()[0]).toMatchObject({ t: 'hello', protocol: 9 })
    })

    it('a live query sends its where in the JSON form: _and, _eq and _is_null', async () => {
        const { socket, frames, notes } = openFake()
        const view = createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => and(eq(note.private, false), isNull(note.author))))
        view.subscribeChanges(() => {}, { includeInitialState: true })
        socket(0).fireOpen()
        socket(0).receive(ready(0, FILTER_SESSION))
        await flush()
        expect(frames(0, 'sub').map((frame) => frame.where)).toEqual([{ _and: [{ private: { _eq: false } }, { author: { _is_null: true } }] }])
    })

    it('not(isNull) and not(isUndefined) send _is_null false; not(eq(.., null)) folds to _not of {}; inArray sends _in without null and not(inArray) _nin', async () => {
        const { connection, socket, frames, notes } = openFake()
        // A collection shares a sub among loads with the same tree, so each spelling of "is not null" gets its own collection.
        const own = () => createCollection(ferrobaseCollection({ connection, package: 'demo', collection: fakeApp.notes }))
        const [second, third] = [own(), own()]
        const views = [
            createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => not(isNull(note.author)))),
            createLiveQueryCollection((q) => q.from({ note: second }).where(({ note }) => not(isUndefined(note.author)))),
            createLiveQueryCollection((q) => q.from({ note: third }).where(({ note }) => not(eq(note.author, null)))),
            createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => inArray(note.author, ['ann', null]))),
            createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => not(inArray(note.author, ['ann', 'bea'])))),
        ]
        for (const view of views) view.subscribeChanges(() => {}, { includeInitialState: true })
        socket(0).fireOpen()
        socket(0).receive(ready(0, FILTER_SESSION))
        await flush()
        expect(frames(0, 'sub').map((frame) => frame.where)).toEqual([
            { author: { _is_null: false } },
            { author: { _is_null: false } },
            { _not: {} },
            { author: { _in: ['ann'] } },
            { author: { _nin: ['ann', 'bea'] } },
        ])
    })

    it('after a reconnect the sub (with since, and with the until of a window) and the agg send the JSON form again', async () => {
        const { connection, socket, frames, notes } = openFake()
        const filtered = createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => eq(note.private, false)))
        const window = createLiveQueryCollection((q) =>
            q
                .from({ note: notes })
                .where(({ note }) => not(isNull(note.author)))
                .orderBy(({ note }) => note.title)
                .limit(2)
        )
        filtered.subscribeChanges(() => {}, { includeInitialState: true })
        window.subscribeChanges(() => {}, { includeInitialState: true })
        const groups = createCollection(
            ferrobaseAggregate({ connection, package: 'demo', collection: fakeApp.notes, where: (n) => ruleNot(ruleIsNull(n.author)), measures: [{ fn: 'count', as: 'notes' }] })
        )
        groups.subscribeChanges(() => {}, { includeInitialState: true })
        socket(0).fireOpen()
        socket(0).receive(ready(0, FILTER_SESSION))
        await flush()
        const row = (name: string, title: string) => ({ _version: 1, id: testId(name), title, private: false, author: 'ann' })
        for (const sub of frames(0, 'sub')) {
            const rows = sub.limit === undefined ? [] : [row('n1', 'a'), row('n2', 'b')]
            socket(0).receive(sub.limit === undefined ? { t: 'snapshot', sub: sub.id, rows, seq: 3 } : { t: 'snapshot', sub: sub.id, rows, seq: 3, until: { value: 'b' } })
        }
        for (const agg of frames(0, 'agg')) socket(0).receive({ t: 'aggSnapshot', agg: agg.id, seq: 3, groups: [] })
        await flush()
        expect(frames(0, 'agg').map((frame) => frame.where)).toEqual([{ author: { _is_null: false } }])
        socket(0).fireClose(1006)
        await vi.advanceTimersByTimeAsync(1000)
        socket(1).fireOpen()
        socket(1).receive(ready(3, FILTER_SESSION, true))
        await flush()
        const again = frames(1, 'sub')
        expect(again.map((frame) => ({ where: frame.where, since: frame.since, until: frame.until }))).toEqual(
            expect.arrayContaining([
                { where: { private: { _eq: false } }, since: 3, until: undefined },
                { where: { author: { _is_null: false } }, since: 3, until: { value: 'b' } },
            ])
        )
        expect(frames(1, 'agg').map((frame) => frame.where)).toEqual([{ author: { _is_null: false } }])
    })

    it('a filter with no JSON form fails its own subscription or aggregate with unsupported_expression, sends nothing, and the connection stays open', async () => {
        const { connection, socket, frames } = openFake()
        socket(0).fireOpen()
        socket(0).receive(ready(0, FILTER_SESSION))
        await flush()
        const twoLiterals: Expr = { eq: [{ value: 1 }, { value: 1 }] }
        const errors: FerrobaseError[] = []
        const handlers = { onSnapshot: () => {}, onDelta: () => {}, onInsert: () => {}, onUpdate: () => {}, onDelete: () => {}, onError: (error: FerrobaseError) => errors.push(error) }
        connection.subscribe('demo/notes', { where: twoLiterals }, handlers)
        connection.aggregate('demo/notes', { where: twoLiterals, groupBy: [], measures: [{ fn: 'count', as: 'notes' }] }, { onSnapshot: () => {}, onChange: () => {}, onError: (error) => errors.push(error) })
        await flush()
        expect(errors.map((error) => error.code)).toEqual(['unsupported_expression', 'unsupported_expression'])
        expect(errors.every((error) => error instanceof FerrobaseError)).toBe(true)
        expect(frames(0, 'sub')).toEqual([])
        expect(frames(0, 'agg')).toEqual([])
        expect(connection.status()).toBe('open')
        connection.subscribe('demo/notes', { where: { eq: [{ field: 'private' }, { value: true }] } }, handlers)
        await flush()
        expect(frames(0, 'sub').map((frame) => frame.where)).toEqual([{ private: { _eq: true } }])
    })

    it('a live query folds a comparison of two literals: true is {}, false is { _or: [] }', async () => {
        const { connection, socket, frames, notes } = openFake()
        const isAdmin = true
        const other = createCollection(ferrobaseCollection({ connection, package: 'demo', collection: fakeApp.notes }))
        const third = createCollection(ferrobaseCollection({ connection, package: 'demo', collection: fakeApp.notes }))
        // TanStack DB evaluates a where that reads no field itself, and splits a top-level and: such a part never
        // reaches the adapter. Inside an `or` with a field, the comparison of two literals does.
        const views = [
            createLiveQueryCollection((q) => q.from({ note: notes }).where(({ note }) => or(eq(note.title, 'x'), eq(1, 1)))),
            createLiveQueryCollection((q) => q.from({ note: other }).where(({ note }) => or(eq(note.title, 'x'), eq(true, false)))),
            createLiveQueryCollection((q) => q.from({ note: third }).where(({ note }) => and(eq(note.private, false), eq(isAdmin, true)))),
        ]
        for (const view of views) view.subscribeChanges(() => {}, { includeInitialState: true })
        socket(0).fireOpen()
        socket(0).receive(ready(0, FILTER_SESSION))
        await flush()
        expect(frames(0, 'sub').map((frame) => frame.where)).toEqual([
            { _or: [{ title: { _eq: 'x' } }, {}] },
            { _or: [{ title: { _eq: 'x' } }, { _or: [] }] },
            { private: { _eq: false } },
        ])
        for (const sub of frames(0, 'sub')) socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 1 })
        await flush()
        expect(views.map((view) => view.status)).toEqual(['ready', 'ready', 'ready'])
    })

    it('an aggregate filter folds a comparison of two literals: and(eq(f, false), eq(true, true)) sends {} as its second part, eq(true, false) { _or: [] }', async () => {
        const { connection, socket, frames } = openFake()
        const wheres: ((n: RowRefs<typeof fakeApp.notes>) => RuleExpr)[] = [
            (n) => ruleAnd(ruleEq(n.private, false), ruleEq(true, true)),
            (n) => ruleAnd(ruleEq(n.private, false), ruleEq(true, false)),
        ]
        for (const where of wheres) {
            createCollection(ferrobaseAggregate({ connection, package: 'demo', collection: fakeApp.notes, where, measures: [{ fn: 'count', as: 'notes' }] })).subscribeChanges(() => {}, {
                includeInitialState: true,
            })
        }
        socket(0).fireOpen()
        socket(0).receive(ready(0, FILTER_SESSION))
        await flush()
        expect(frames(0, 'agg').map((frame) => frame.where)).toEqual([
            { _and: [{ private: { _eq: false } }, {}] },
            { _and: [{ private: { _eq: false } }, { _or: [] }] },
        ])
        // The tree of compileFilter holds the folded parts: an empty and is true, an empty or is false.
        expect(compileFilter(fakeApp.notes, () => ruleOr(ruleEq(1, 1), ruleLt('b', 'a')))).toEqual({ or: [{ and: [] }, { or: [] }] })
    })

    it('an aggregate filter sends _in, _nin, _not and _is_null', async () => {
        const { connection, socket, frames } = openFake()
        const wheres: ((n: RowRefs<typeof fakeApp.notes>) => RuleExpr)[] = [
            // The type refuses null in the list; a JavaScript caller can still give it, and the filter drops it.
            (n) => inList(n.author, ['ann', null] as never),
            (n) => ruleNot(inList(n.author, ['ann'])),
            (n) => ruleNot(ruleEq(n.title, 'x')),
            (n) => ruleIsNull(n.author),
        ]
        for (const where of wheres) {
            createCollection(ferrobaseAggregate({ connection, package: 'demo', collection: fakeApp.notes, where, measures: [{ fn: 'count', as: 'notes' }] })).subscribeChanges(() => {}, {
                includeInitialState: true,
            })
        }
        socket(0).fireOpen()
        socket(0).receive(ready(0, FILTER_SESSION))
        await flush()
        expect(frames(0, 'agg').map((frame) => frame.where)).toEqual([
            { author: { _in: ['ann'] } },
            { author: { _nin: ['ann'] } },
            { _not: { title: { _eq: 'x' } } },
            { author: { _is_null: true } },
        ])
    })
})
