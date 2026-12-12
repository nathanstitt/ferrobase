// Tests of the frame gate (tests/frame-gate.ts) on the real server.
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { type Connection, connect, type Row, type SubscriptionHandlers } from '../src/index.ts'
import { FrameGate } from './frame-gate.ts'
import { connectAs, note, testId } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

// The snapshots that reach a plain subscription, as lists of ids.
function snapshots(): { handlers: SubscriptionHandlers; seen: string[][] } {
    const seen: string[][] = []
    return {
        seen,
        handlers: {
            onSnapshot: (rows: Row[]) => seen.push(rows.map((row) => String(row.id))),
            onDelta: () => {},
            onInsert: () => {},
            onUpdate: () => {},
            onDelete: () => {},
        },
    }
}

const isType = (t: string) => (frame: Record<string, unknown>) => frame.t === t

describe('the frame gate', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeAll(async () => {
        server = await startServer()
    })

    afterAll(async () => {
        await server.stop()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    // A connection with no gate, to write the rows of a test.
    function direct(): Connection {
        const connection = connectAs(server, testId('alice'))
        connections.push(connection)
        return connection
    }

    function open(gate: FrameGate): Connection {
        const connection = connectAs(server, testId('alice'), { webSocketFactory: gate.factory })
        connections.push(connection)
        return connection
    }

    it('holds each server frame until it is released: the connection opens only when its ready is released', async () => {
        const gate = new FrameGate()
        const connection = open(gate)
        const ready = await gate.next(isType('ready'))
        expect(ready.socket).toBe(0)
        expect(connection.status()).toBe('connecting')
        expect(gate.held().map((held) => held.frame.t)).toEqual(['ready'])
        expect(gate.releaseNext().frame.t).toBe('ready')
        expect(connection.status()).toBe('open')
        expect(gate.held()).toEqual([])
    })

    // The first `write` of the key property test: Bob's write came before Alice's `hello`, so her `ready` held its
    // commit, no `commit` frame came to her socket, and the wait for it never ended. A connection whose token source
    // gives a promise opens its first socket when the token came (1c spec section 25); a drain before that has no socket.
    it('drain before the first socket of a connection whose token comes later waits for that socket and its hello', async () => {
        const gate = new FrameGate()
        let give: (token: string) => void = () => undefined
        const token = new Promise<string>((resolve) => {
            give = resolve
        })
        const connection = connect({ url: server.wsUrl, auth: () => token, webSocketFactory: gate.factory, pingAfterMs: 1e9 })
        connections.push(connection)
        const drained = gate.drain('notes/notes', { title: { _eq: '-barrier-' } })
        give(await server.tokenFor(testId('alice')))
        expect(await drained, 'the barrier went after the hello of the first socket and the server answered it').toBe(true)
        expect(gate.sent.map((held) => held.frame.t)).toEqual(['hello'])
    })

    it('inject gives the client a frame that the server never sent: the answer of a write that waits on the uplink', async () => {
        const gate = new FrameGate({ pass: () => true, holdWrites: true })
        const connection = open(gate)
        const written = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('gateinj', 'alice') }])
        const sent = await gate.nextSent(isType('write'))
        expect(gate.uplinkCount()).toBe(1)
        gate.inject({ t: 'writeResult', id: sent.frame.id, ok: false, error: { code: 'rule_denied', message: 'given by the test' } })
        await expect(written).rejects.toMatchObject({ code: 'rule_denied' })
        expect(gate.delivered.at(-1)?.frame).toMatchObject({ t: 'writeResult', ok: false })
        // The server never got the write: the frame still waits on the uplink.
        expect(gate.uplinkCount()).toBe(1)
    })

    it('inject refuses an answer that the server could not send: a seq that it never committed, or an id that is not the first write on the uplink', async () => {
        const gate = new FrameGate({ pass: () => true, holdWrites: true })
        const connection = open(gate)
        const first = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('gateinj2', 'alice') }])
        connection.write([{ op: 'insert', collection: 'notes/notes', row: note('gateinj3', 'alice') }]).catch(() => undefined)
        const sent = await gate.nextSent(isType('write'))
        const second = await gate.nextSent((frame) => frame.t === 'write' && frame.id !== sent.frame.id)
        const ready = gate.delivered.find((held) => held.frame.t === 'ready')
        const committed = Number(ready?.frame.seq)
        expect(() => gate.inject({ t: 'writeResult', id: sent.frame.id, ok: true, seq: committed + 1000 })).toThrow(/never committed/)
        expect(() => gate.inject({ t: 'writeResult', id: second.frame.id, ok: false, error: { code: 'storage', message: 'x' } })).toThrow(/first write/)
        // The positive control: the answer of the first write, at a number that the server has.
        gate.inject({ t: 'writeResult', id: sent.frame.id, ok: false, error: { code: 'rule_denied', message: 'given by the test' } })
        await expect(first).rejects.toMatchObject({ code: 'rule_denied' })
    })

    it('passes the frames of the client at once: a write reaches the server while its answer waits in the gate', async () => {
        const gate = new FrameGate()
        const connection = open(gate)
        await gate.next(isType('ready'))
        gate.releaseAll()
        let settled = false
        const written = connection.write([{ op: 'insert', collection: 'notes/notes', row: note('gate1', 'alice') }]).then(() => {
            settled = true
        })
        const result = await gate.next(isType('writeResult'))
        expect(result.frame.ok).toBe(true)
        const commit = await gate.next((frame) => frame.t === 'commit' && frame.seq === result.frame.seq)
        expect(settled).toBe(false)
        gate.releaseUntil((frame) => frame === commit.frame)
        await written
        expect(settled).toBe(true)
    })

    it('releases frames one at a time, by count, up to a predicate, or all, in their order of arrival', async () => {
        const gate = new FrameGate()
        const connection = open(gate)
        await gate.next(isType('ready'))
        gate.releaseNext()
        const subscriptions = [snapshots(), snapshots(), snapshots(), snapshots()]
        for (const subscription of subscriptions) {
            connection.subscribe('notes/notes', { where: null }, subscription.handlers)
        }
        // The four answers wait, in the order of the subs.
        await gate.heldAtLeast(4)
        const order = gate.held().map((held) => held.frame.sub)
        const counts = () => subscriptions.map((subscription) => subscription.seen.length)
        expect(gate.held().map((held) => held.frame.t)).toEqual(['snapshot', 'snapshot', 'snapshot', 'snapshot'])
        expect(gate.releaseNext().frame.sub).toBe(order[0])
        expect(counts()).toEqual([1, 0, 0, 0])
        expect(gate.release(1).map((held) => held.frame.sub)).toEqual([order[1]])
        expect(counts()).toEqual([1, 1, 0, 0])
        expect(gate.releaseUntil((frame) => frame.sub === order[2]).map((held) => held.frame.sub)).toEqual([order[2]])
        expect(counts()).toEqual([1, 1, 1, 0])
        expect(gate.releaseAll().map((held) => held.frame.sub)).toEqual([order[3]])
        expect(counts()).toEqual([1, 1, 1, 1])
        expect(gate.delivered.map((held) => held.frame.t)).toEqual(['ready', 'snapshot', 'snapshot', 'snapshot', 'snapshot'])
        expect(() => gate.releaseNext()).toThrow('the gate holds no frame')
        expect(() => gate.release(1)).toThrow('the gate holds 0 frames, not 1')
        expect(() => gate.releaseUntil(() => true)).toThrow('no held frame matches')
    })

    it('transform changes or strips a field of a frame as it is released, and null drops the frame', async () => {
        await direct().write([{ op: 'insert', collection: 'notes/notes', row: note('gate2', 'alice') }])
        const gate = new FrameGate()
        const connection = open(gate)
        await gate.next(isType('ready'))
        gate.releaseNext()
        const changed = snapshots()
        const dropped = snapshots()
        connection.subscribe('notes/notes', { where: null }, changed.handlers)
        await gate.heldAtLeast(1)
        connection.subscribe('notes/notes', { where: null }, dropped.handlers)
        await gate.heldAtLeast(2)
        const [first, second] = gate.held()
        gate.transform = (frame) => {
            if (frame.sub === second?.frame.sub) {
                return null
            }
            // Strips `rows` and puts an empty list in its place.
            const { rows: _rows, ...rest } = frame
            return { ...rest, rows: [] }
        }
        gate.releaseAll()
        expect(changed.seen).toEqual([[]])
        expect(dropped.seen).toEqual([])
        expect(gate.delivered.map((held) => held.frame.sub)).toEqual([undefined, first?.frame.sub])
        // The held frame stays as the server sent it.
        expect(first?.frame.rows).toContainEqual(expect.objectContaining({ id: testId('gate2') }))
    })

    it('a pass predicate lets a frame through at once only when nothing of its socket waits; drop closes the socket and the connection reconnects', async () => {
        const gate = new FrameGate({ pass: isType('ready') })
        const connection = open(gate)
        const subscription = snapshots()
        connection.subscribe('notes/notes', { where: null }, subscription.handlers)
        // The ready passed by itself, so the sub went out; its answer waits.
        await gate.next(isType('snapshot'))
        expect(connection.status()).toBe('open')
        expect(gate.held().map((held) => held.frame.t)).toEqual(['snapshot'])
        gate.releaseAll()
        gate.drop()
        // The next socket's ready passes too; the answer of the sub that goes again waits.
        await gate.next((frame, socket) => socket === 1 && (frame.t === 'snapshot' || frame.t === 'delta'))
        expect(gate.delivered.filter((held) => held.frame.t === 'ready').map((held) => held.socket)).toEqual([0, 1])
        expect(gate.held().map((held) => held.socket)).toEqual([1])
    })

    it('holds a close of the server in the same queue as the frames: it reaches the client after the frames before it', async () => {
        const gate = new FrameGate()
        const ws = gate.factory(server.wsUrl)
        const seen: string[] = []
        ws.addEventListener('message', (event) => seen.push(`message ${String(JSON.parse(String(event.data)).t)}`))
        ws.addEventListener('close', (event) => seen.push(`close ${event.code}`))
        ws.addEventListener('open', () => ws.send(JSON.stringify({ t: 'hello', protocol: 999, token: 'not read: the protocol is refused first' })))
        // The server refuses the protocol with an error, then closes with 4001.
        await gate.next((frame) => frame.t === 'close')
        expect(gate.held().map((held) => [held.frame.t, held.frame.code])).toEqual([
            ['error', 'unsupported_protocol'],
            ['close', 4001],
        ])
        expect(seen).toEqual([])
        gate.releaseNext()
        expect(seen).toEqual(['message error'])
        gate.releaseNext()
        expect(seen).toEqual(['message error', 'close 4001'])
    })
})
