// Protocol 7 on the client (4c plan, Task 9): the `hello` carries the schema version, the web build and the platform,
// and a close 4005 (`generation_changed`) stops the connection with the state `stale` and calls `onStale`. A fake
// socket, fake timers and fake globals: the test fires each event itself.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect } from '../src/index.ts'
import { PROTOCOL_VERSION } from '../src/protocol.ts'
import { type FakeSocket, fakeSockets, fakeToken, readyFor } from './fake-socket.ts'
import { testId } from './helpers.ts'

const SCHEMA = 's'.repeat(32)
const INFLIGHT_KEY = 'ferrobase:inflight-writes'
const RELOADED_KEY = 'ferrobase:reloaded-for'

/** A `sessionStorage` that keeps its items in a map. */
function memoryStorage() {
    const items = new Map<string, string>()
    return {
        items,
        getItem: (key: string) => items.get(key) ?? null,
        setItem: (key: string, value: string) => {
            items.set(key, value)
        },
        removeItem: (key: string) => {
            items.delete(key)
        },
    }
}

/** A `document` that has the meta tag of the build (or none when `content` is null). */
function documentWith(content: string | null) {
    return {
        querySelector: (selector: string) =>
            selector === 'meta[name="ferrobase-build"]' && content !== null ? { getAttribute: (name: string) => (name === 'content' ? content : null) } : null,
    }
}

const insertOps = [{ op: 'insert' as const, collection: 'notes/notes', row: { id: testId('n1') } }]

describe('protocol 7: generation', () => {
    const connections: Connection[] = []

    beforeEach(() => {
        vi.useFakeTimers()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
        vi.unstubAllGlobals()
    })

    function open(options: { onStale?: () => void; ready?: boolean } = {}) {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            onProtocolError: () => {},
            ...(options.onStale === undefined ? {} : { onStale: options.onStale }),
        })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        // The token source answers in a microtask: the socket exists after it.
        return { connection, socket, count: () => fakes.sockets.length, fakes }
    }

    async function openedSocket(options: { onStale?: () => void } = {}) {
        const made = open(options)
        await vi.advanceTimersByTimeAsync(0)
        made.socket(0).fireOpen()
        return made
    }

    it('G1c the_hello_carries_the_generation', async () => {
        vi.stubGlobal('__FERROBASE_SCHEMA_VERSION__', SCHEMA)
        vi.stubGlobal('document', documentWith('build-1'))
        const { socket } = await openedSocket()
        expect(socket(0).frames()[0]).toEqual({
            t: 'hello',
            protocol: 7,
            token: fakeToken('alice'),
            schemaVersion: SCHEMA,
            build: 'build-1',
            platform: 'web',
        })
        expect(PROTOCOL_VERSION).toBe(7)
    })

    it('G3c no_define_sends_null', async () => {
        const { socket } = await openedSocket()
        expect(socket(0).frames()[0]).toMatchObject({ t: 'hello', schemaVersion: null, build: null })
    })

    it('G4 the_meta_tag_is_read', async () => {
        vi.stubGlobal('document', documentWith('from-the-tag'))
        const { socket } = await openedSocket()
        expect(socket(0).frames()[0]).toMatchObject({ build: 'from-the-tag' })
    })

    it('G2c 4005_stops_and_calls_on_stale', async () => {
        const stale = vi.fn()
        const { connection, socket, count } = await openedSocket({ onStale: stale })
        socket(0).fireClose(4005)
        await vi.advanceTimersByTimeAsync(3_600_000)
        expect(connection.status()).toBe('stale')
        expect(stale).toHaveBeenCalledTimes(1)
        expect(count()).toBe(1)
    })

    it('G2c twin: a close 1012 opens a new socket', async () => {
        const stale = vi.fn()
        const { connection, socket, count } = await openedSocket({ onStale: stale })
        socket(0).fireClose(1012)
        await vi.advanceTimersByTimeAsync(3_600_000)
        expect(count()).toBe(2)
        expect(stale).not.toHaveBeenCalled()
        expect(connection.status()).not.toBe('stale')
    })

    it('G5c one_reload_for_each_build', async () => {
        const reload = vi.fn()
        const storage = memoryStorage()
        vi.stubGlobal('location', { reload })
        vi.stubGlobal('sessionStorage', storage)

        vi.stubGlobal('document', documentWith('b1'))
        const first = await openedSocket()
        first.socket(0).fireClose(4005)
        expect(reload).toHaveBeenCalledTimes(1)
        expect(storage.items.get(RELOADED_KEY)).toBe('b1')

        // A cached page: the same build again. No second reload, and the state is `stale`.
        const second = await openedSocket()
        second.socket(0).fireClose(4005)
        expect(reload).toHaveBeenCalledTimes(1)
        expect(second.connection.status()).toBe('stale')

        vi.stubGlobal('document', documentWith('b2'))
        const third = await openedSocket()
        third.socket(0).fireClose(4005)
        expect(reload).toHaveBeenCalledTimes(2)
        expect(storage.items.get(RELOADED_KEY)).toBe('b2')
    })

    it('G6c a write with no queue that 4005 cut keeps its key across the reload', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        const first = await openedSocket({ onStale: () => {} })
        first.socket(0).receive(readyFor(first.socket(0)))
        const result = first.connection.write(insertOps).then(
            () => 'resolved',
            (error: { code: string }) => error.code
        )
        const sent = await first.socket(0).sentFrame((frame) => frame.t === 'write')
        first.socket(0).fireClose(4005)
        expect(await result).toBe('unknown_outcome')
        const stored = JSON.parse(storage.items.get(INFLIGHT_KEY) ?? 'null') as { writes: { key: string; ops: unknown }[] } | null
        expect(stored?.writes.map((write) => write.key)).toEqual([sent.key])

        // The reloaded page: a new connection of the same user sends the write again, with the same key.
        const second = await openedSocket({ onStale: () => {} })
        second.socket(0).receive(readyFor(second.socket(0)))
        const again = await second.socket(0).sentFrame((frame) => frame.t === 'write')
        expect(again.key).toBe(sent.key)
        expect(again.ops).toEqual(sent.ops)

        // The answer ends the entry: the storage forgets it.
        second.socket(0).receive({ t: 'writeResult', id: again.id, ok: true, seq: 1 })
        second.socket(0).receive({ t: 'commit', seq: 1 })
        await vi.advanceTimersByTimeAsync(0)
        expect(JSON.parse(storage.items.get(INFLIGHT_KEY) ?? '{"writes":[]}').writes).toEqual([])
    })

    it('G6c twin: the write of another user is not sent again', async () => {
        const storage = memoryStorage()
        vi.stubGlobal('sessionStorage', storage)
        const first = await openedSocket({ onStale: () => {} })
        first.socket(0).receive(readyFor(first.socket(0)))
        const result = first.connection.write(insertOps).catch(() => {})
        await first.socket(0).sentFrame((frame) => frame.t === 'write')
        first.socket(0).fireClose(4005)
        await result

        const fakes = fakeSockets()
        const other = connect({ url: 'ws://fake/ws', auth: () => fakeToken('bob'), webSocketFactory: fakes.factory, onProtocolError: () => {}, onStale: () => {} })
        connections.push(other)
        await vi.advanceTimersByTimeAsync(0)
        const socket = fakes.sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive(readyFor(socket))
        expect(socket.frames().filter((frame) => frame.t === 'write')).toEqual([])
    })
})
