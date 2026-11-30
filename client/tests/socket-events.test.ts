import { afterEach, describe, expect, it } from 'vitest'
import { type Connection, connect, FerrobaseError } from '../src/index.ts'
import { fakeSockets } from './fake-socket.ts'
import { note } from './helpers.ts'

describe('connection events on a fake socket', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    function openFake() {
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', userId: 'alice', webSocketFactory: fakes.factory })
        connections.push(connection)
        return { connection, sockets: fakes.sockets }
    }

    it('an error frame with the id of a pending write rejects that write', async () => {
        const { connection, sockets } = openFake()
        const socket = sockets[0]
        if (!socket) throw new Error('no socket')
        socket.fireOpen()
        socket.receive({ t: 'ready', seq: 0 })
        const result = connection.write([{ op: 'insert', collection: 'notes', row: note('n1', 'alice') }])
        const sent = socket.frames().find((frame) => frame.t === 'write')
        socket.receive({ t: 'error', code: 'invalid_message', message: 'bad write', id: sent?.id })
        await expect(result).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_message' && error.message === 'bad write'
        )
    })
})
