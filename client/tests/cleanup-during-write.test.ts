// G44: a cleanup of a collection while one of its writes has no answer. TanStack DB holds the sync commit of a row
// with an optimistic change until the change settles; `cleanup()` then rejects that commit with
// `SyncTransactionAbortedError`. Every store receipt that no code awaits must not become an unhandled rejection (a
// sign-out during a save did that). Runs on a fake socket, so that the order of the frames is exact.

import { createLiveQueryCollection } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { type Connection, connect, createFerrobaseCollection, type Row } from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'
import { testId } from './helpers.ts'

const NOTES = 'expand/notes'

const note = (name: string, version = 1): Row => ({ id: testId(name), title: `Note ${name}`, author: null, parent: null, _version: version })

// Every microtask of this turn and the next macrotask have run: Node reports an unhandled rejection by then.
const turn = () => new Promise<void>((resolve) => setImmediate(resolve))

describe('a cleanup while a write has no answer (G44)', () => {
    const connections: Connection[] = []
    const unhandled: unknown[] = []
    const onUnhandled = (reason: unknown) => unhandled.push(reason)

    beforeEach(() => {
        unhandled.length = 0
        process.on('unhandledRejection', onUnhandled)
    })

    afterEach(() => {
        process.off('unhandledRejection', onUnhandled)
        for (const connection of connections.splice(0)) connection.close()
    })

    function setup() {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, random: () => 0.5 })
        connections.push(connection)
        const socket = (): FakeSocket => {
            const found = fakes.sockets.at(-1)
            if (!found) throw new Error('no socket')
            return found
        }
        socket().fireOpen()
        socket().receive(ready())
        const notes = createFerrobaseCollection({ connection, package: 'expand', collection: schema.notes })
        return { connection, socket, notes }
    }

    it('insert, the change frame comes while the answer is held, close, cleanup with dependents: no unhandled rejection', async () => {
        const s = setup()
        const view = createLiveQueryCollection((q) => q.from({ note: s.notes }))
        const loaded = view.preload()
        const sub = await s.socket().sentFrame((frame) => frame.t === 'sub' && frame.collection === NOTES)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 1 })
        await loaded

        const transaction = s.notes.insert(note('n1') as never)
        const persisted = transaction.when('settled').catch((error: unknown) => error)
        await s.socket().sentFrame((frame) => frame.t === 'write')
        // The server's change of the row comes before the answer of the write: TanStack DB holds its sync commit.
        s.socket().receive({ t: 'change', sub: sub.id, seq: 2, event: 'insert', row: note('n1') })
        await turn()

        s.connection.close()
        // The close event of the socket ends the sent write with `unknown_outcome`.
        s.socket().fireClose(1000)
        await s.notes.cleanup({ dependents: true })
        expect(await persisted).toMatchObject({ code: 'unknown_outcome' })
        await turn()
        expect(unhandled).toEqual([])
    })

    it('the ghost delete of a sweep (a receipt that nobody awaits) held by a write with no answer, then cleanup: no unhandled rejection', async () => {
        const s = setup()
        const view = createLiveQueryCollection((q) => q.from({ note: s.notes }))
        const loaded = view.preload()
        const sub = await s.socket().sentFrame((frame) => frame.t === 'sub' && frame.collection === NOTES)
        s.socket().receive({ t: 'snapshot', sub: sub.id, rows: [note('n0')], seq: 1 })
        await loaded

        const transaction = s.notes.insert(note('n1') as never)
        const persisted = transaction.when('settled').catch((error: unknown) => error)
        await s.socket().sentFrame((frame) => frame.t === 'write')
        // A new sync run keeps n0; its snapshot no longer has it, so the sweep deletes it while the write persists.
        const from = s.socket().sent.length
        const reloaded = s.notes.reload()
        const again = await s.socket().sentFrame((frame) => frame.t === 'sub' && frame.collection === NOTES, from)
        s.socket().receive({ t: 'snapshot', sub: again.id, rows: [], seq: 2 })
        await reloaded
        await turn()

        s.connection.close()
        s.socket().fireClose(1000)
        await s.notes.cleanup({ dependents: true })
        expect(await persisted).toMatchObject({ code: 'unknown_outcome' })
        await turn()
        expect(unhandled).toEqual([])
    })
})
