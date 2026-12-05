// Key subscriptions of the connection against the real server, through the frame gate (tests/frame-gate.ts): the
// test releases each server frame, so every order here is exact. The rows are of the test package `expand`:
// comments with an indexed link `note` to notes (tests/fixtures/expand/schema.ts). Nothing here reads `expanded`:
// the server's `expanded` of `keyed` is not built yet, and the fake-socket tests (keys.test.ts) cover it.
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { type Connection, connect, type Row } from '../src/index.ts'
import { FrameGate, type FrameMatch } from './frame-gate.ts'
import { keyCaller } from './key-caller.ts'
import { testId } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

const COMMENTS = 'expand/comments'
const NOTES = 'expand/notes'
const tick = () => Promise.resolve()
const ids = (...names: string[]) => names.map(testId)
const isType = (t: string): FrameMatch => (frame) => frame.t === t
const rowIds = (rows: readonly Row[]) => rows.map((row) => String(row.id)).sort()

describe('key subscriptions on the real server', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeAll(async () => {
        server = await startServer()
        // Notes kn1 to kn3; comments kc1 and kc3 on kn1, kc2 on kn2.
        const writer = connect({ url: server.wsUrl, userId: testId('alice') })
        await writer.write([
            ...['kn1', 'kn2', 'kn3'].map((name) => ({ op: 'insert' as const, collection: NOTES, row: { id: testId(name), title: name } })),
            { op: 'insert', collection: COMMENTS, row: { id: testId('kc1'), note: testId('kn1'), body: 'one' } },
            { op: 'insert', collection: COMMENTS, row: { id: testId('kc2'), note: testId('kn2'), body: 'two' } },
            { op: 'insert', collection: COMMENTS, row: { id: testId('kc3'), note: testId('kn1'), body: 'three' } },
        ])
        writer.close()
    })

    afterAll(async () => {
        await server.stop()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    // A connection through a gate, open: the test released its first `ready`. The `ready` of a later socket passes at once.
    async function open() {
        const gate = new FrameGate({ pass: (frame, socket) => frame.t === 'ready' && socket > 0 })
        const connection = connect({ url: server.wsUrl, userId: testId('alice'), webSocketFactory: gate.factory })
        connections.push(connection)
        await releaseThrough(gate, isType('ready'))
        return { gate, connection }
    }

    function writer(): Connection {
        const connection = connect({ url: server.wsUrl, userId: testId('alice') })
        connections.push(connection)
        return connection
    }

    // Waits for a held frame that matches, then releases every frame up to it.
    async function releaseThrough(gate: FrameGate, match: FrameMatch) {
        const held = await gate.next(match)
        gate.releaseUntil((frame) => frame === held.frame)
        return held.frame
    }

    it('a sub with keys gets the rows of its values; a keys add gets keyed with the rows of the new value; after a remove the value gets no frame', async () => {
        const { gate, connection } = await open()
        const caller = keyCaller(connection, COMMENTS, { field: 'note' })
        caller.need(['kn1'])
        await tick()
        await releaseThrough(gate, isType('snapshot'))
        expect(caller.seen.rows.map((frame) => [frame.n, frame.values, rowIds(frame.rows), frame.full])).toEqual([[1, ids('kn1'), ids('kc1', 'kc3').sort(), true]])
        expect(caller.ledger.isLive(testId('kn1'))).toBe(true)
        caller.need(['kn2'])
        await tick()
        await releaseThrough(gate, isType('keyed'))
        expect(caller.seen.rows.at(-1)).toMatchObject({ n: 2, values: ids('kn2'), full: true })
        expect(rowIds(caller.seen.rows.at(-1)?.rows ?? [])).toEqual(ids('kc2'))
        expect(caller.ledger.isLive(testId('kn2'))).toBe(true)
        caller.release(['kn1'])
        await tick()
        // A change of a removed value's row gives nothing; one of a live value's row gives its update.
        await writer().write([
            { op: 'update', collection: COMMENTS, id: testId('kc1'), set: { body: 'one again' } },
            { op: 'update', collection: COMMENTS, id: testId('kc2'), set: { body: 'two again' } },
        ])
        await releaseThrough(gate, isType('commit'))
        expect(caller.seen.changes).toEqual([`update ${testId('kc2')}`])
        expect(caller.seen.keysErrors).toEqual([])
    })

    it('add, remove and add again before the first answer: both keyed come, the first is old and the ledger drops it, the last makes the value live', async () => {
        const { gate, connection } = await open()
        const caller = keyCaller(connection, COMMENTS, { field: 'note' })
        caller.need(['kn3'])
        await tick()
        await releaseThrough(gate, isType('snapshot'))
        caller.need(['kn1'])
        await tick()
        caller.release(['kn1'])
        await tick()
        caller.need(['kn1'])
        await tick()
        // Both answers wait in the gate; then they reach the client in their order.
        await gate.next((frame) => frame.t === 'keyed' && frame.n === 4)
        expect(gate.held().map((held) => [held.frame.t, held.frame.n])).toEqual([
            ['keyed', 2],
            ['keyed', 4],
        ])
        gate.releaseAll()
        expect(caller.seen.rows.slice(1).map((frame) => [frame.n, frame.values])).toEqual([
            [2, ids('kn1')],
            [4, ids('kn1')],
        ])
        expect(caller.seen.answered.slice(1)).toEqual([[], ids('kn1')])
        expect(caller.ledger.isLive(testId('kn1'))).toBe(true)
    })

    it('a keys frame sent before the answer of its sub is answered after it: the snapshot, then the keyed (the order rule)', async () => {
        const { gate, connection } = await open()
        const caller = keyCaller(connection, COMMENTS, { field: 'note' })
        caller.need(['kn1'])
        await tick()
        caller.need(['kn2'])
        await tick()
        await gate.next(isType('keyed'))
        expect(gate.held().map((held) => [held.frame.t, held.frame.n ?? null])).toEqual([
            ['snapshot', null],
            ['keyed', 2],
        ])
        gate.releaseAll()
        expect(caller.seen.rows.map((frame) => [frame.n, frame.values])).toEqual([
            [1, ids('kn1')],
            [2, ids('kn2')],
        ])
        expect([caller.ledger.isLive(testId('kn1')), caller.ledger.isLive(testId('kn2'))]).toEqual([true, true])
    })

    it('a sub whose key field is not allowed is refused with invalid_keys and no n: the key subscription ends with onError', async () => {
        const { gate, connection } = await open()
        const caller = keyCaller(connection, NOTES, { field: 'title' })
        caller.need(['kn1'])
        await tick()
        const error = await releaseThrough(gate, isType('error'))
        expect([error.code, error.n]).toEqual(['invalid_keys', undefined])
        expect(caller.seen.errors).toEqual(['invalid_keys'])
        expect(caller.seen.keysErrors).toEqual([])
    })

    it('a value that is not a ULID is refused by the client and never sent; an add that passes the server limit of the set is invalid_keys for that keys frame (with its n): onKeysError, and the subscription stays live', async () => {
        // The client's limit of a part is above the server's (10 000 values), so that the server refuses the add.
        const gate = new FrameGate({ pass: (frame, socket) => frame.t === 'ready' && socket > 0 })
        const connection = connect({ url: server.wsUrl, userId: testId('alice'), webSocketFactory: gate.factory, keyLimits: { values: 20_000 } })
        connections.push(connection)
        await releaseThrough(gate, isType('ready'))
        const caller = keyCaller(connection, COMMENTS, { field: 'note' })
        caller.need(['kn1'])
        await tick()
        await releaseThrough(gate, isType('snapshot'))
        caller.ledger.need('not-a-ulid')
        caller.sub.change(caller.ledger.flush())
        await tick()
        expect(caller.seen.keysErrors).toEqual([{ code: 'invalid_keys', values: ['not-a-ulid'] }])
        expect(caller.seen.sent).toHaveLength(1)
        // kn1 and 9 999 values (20 frames) reach the server's limit of 10 000 values; one more value passes it.
        caller.need(Array.from({ length: 9_999 }, (_, index) => `v${index}`))
        await tick()
        caller.need(['v9999'])
        await tick()
        const error = await releaseThrough(gate, isType('error'))
        // The server names the limit of the set (2b spec section 8), and the client keeps it on the error.
        expect([error.code, error.n, error.limit]).toEqual(['invalid_keys', 22, 'set'])
        expect(caller.seen.keysErrors.at(-1)).toEqual({ code: 'invalid_keys', limit: 'set', values: ids('v9999') })
        expect(caller.seen.rows.map((frame) => frame.n)).toEqual([1, ...Array.from({ length: 20 }, (_, index) => index + 2)])
        expect(caller.seen.errors).toEqual([])
        caller.release(['v0'])
        caller.need(['kn2'])
        await tick()
        const keyed = await releaseThrough(gate, isType('keyed'))
        expect([keyed.n, keyed.values]).toEqual([23, ids('kn2')])
        expect(rowIds(caller.seen.rows.at(-1)?.rows ?? [])).toEqual(ids('kc2'))
    })

    it('after a resumed reconnect the sub carries the live values with since and gets a delta with what changed; a value that was not live goes in a keys after it', async () => {
        const { gate, connection } = await open()
        const caller = keyCaller(connection, COMMENTS, { field: 'note' })
        caller.need(['kn2'])
        await tick()
        await releaseThrough(gate, isType('snapshot'))
        // A value whose keyed never reaches the client: it is not live when the socket goes.
        caller.need(['kn3'])
        await tick()
        await gate.next(isType('keyed'))
        // A change while the client cannot see it.
        await writer().write([{ op: 'insert', collection: COMMENTS, row: { id: testId('kc4'), note: testId('kn2'), body: 'four' } }])
        await gate.next((frame) => frame.t === 'change' && frame.row !== null && typeof frame.row === 'object' && 'id' in frame.row && frame.row.id === testId('kc4'))
        gate.drop()
        const delta = await releaseThrough(gate, (frame, socket) => socket === 1 && frame.t === 'delta')
        expect(caller.seen.resets).toEqual([true])
        expect(rowIds((delta.rows as Row[]) ?? [])).toEqual(ids('kc4'))
        expect(caller.seen.rows.at(-1)).toMatchObject({ values: ids('kn2'), full: false })
        const keyed = await releaseThrough(gate, (frame, socket) => socket === 1 && frame.t === 'keyed')
        expect(keyed.values).toEqual(ids('kn3'))
        expect([caller.ledger.isLive(testId('kn2')), caller.ledger.isLive(testId('kn3'))]).toEqual([true, true])
    })

    it('a live value released and needed again in one tick goes in the remove and the add of one keys frame: the server lists it as new, and it is live again with its rows', async () => {
        const { gate, connection } = await open()
        const caller = keyCaller(connection, COMMENTS, { field: 'note' })
        caller.need(['kn1'])
        await tick()
        await releaseThrough(gate, isType('snapshot'))
        expect(caller.ledger.isLive(testId('kn1'))).toBe(true)
        caller.release(['kn1'])
        caller.need(['kn1'])
        caller.need(['kn2'])
        await tick()
        const keyed = await releaseThrough(gate, isType('keyed'))
        expect([...(keyed.values as string[])].sort()).toEqual(ids('kn1', 'kn2').sort())
        // The rows of kn1 come back (an earlier test may have added rows of kn2).
        expect(rowIds(keyed.rows as Row[])).toEqual(expect.arrayContaining(ids('kc1', 'kc2', 'kc3')))
        expect([caller.ledger.isLive(testId('kn1')), caller.ledger.isLive(testId('kn2'))]).toEqual([true, true])
    })
})
