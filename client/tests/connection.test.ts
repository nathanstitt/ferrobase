import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { type Connection, connect, FerrobaseError, type Row } from '../src/index.ts'
import { note, waitFor } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

interface Collected {
    snapshots: Row[][]
    inserts: Row[]
    updates: Row[]
    deletes: string[]
}

function collector(): { handlers: Parameters<Connection['subscribe']>[2]; seen: Collected } {
    const seen: Collected = { snapshots: [], inserts: [], updates: [], deletes: [] }
    return {
        seen,
        handlers: {
            onSnapshot: (rows) => seen.snapshots.push(rows),
            onInsert: (row) => seen.inserts.push(row),
            onUpdate: (row) => seen.updates.push(row),
            onDelete: (id) => seen.deletes.push(id),
        },
    }
}

describe('connection', () => {
    let server: TestServer
    const connections: Connection[] = []

    function open(userId: string): Connection {
        const connection = connect({ url: server.wsUrl, userId })
        connections.push(connection)
        return connection
    }

    beforeEach(async () => {
        server = await startServer()
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    it('a subscription gets a snapshot and then inserts from another connection', async () => {
        const alice = open('alice')
        const bob = open('bob')
        const { handlers, seen } = collector()
        alice.subscribe('notes', null, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the snapshot')
        expect(seen.snapshots[0]).toEqual([])

        await bob.write([{ op: 'insert', collection: 'notes', row: note('n1', 'bob') }])
        await waitFor(() => seen.inserts.length === 1, 'the insert from bob')
        expect(seen.inserts[0]).toMatchObject({ id: 'n1', owner: 'bob', title: 'Note n1' })
    })

    it('write resolves only after the change is in the stream', async () => {
        const alice = open('alice')
        const { handlers, seen } = collector()
        alice.subscribe('notes', null, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the snapshot')

        await alice.write([{ op: 'insert', collection: 'notes', row: note('n1', 'alice') }])
        expect(seen.inserts.map((row) => row.id)).toEqual(['n1'])
    })

    it('a rejected write rejects with the server code', async () => {
        const alice = open('alice')
        const result = alice.write([{ op: 'insert', collection: 'notes', row: note('n1', 'alice', { title: '   ' }) }])
        await expect(result).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'hook_rejected' && error.message === 'A note needs a title'
        )
    })

    it('after a server restart the connection opens again and subscribes again', async () => {
        const alice = open('alice')
        const bob = open('bob')
        const { handlers, seen } = collector()
        alice.subscribe('notes', null, handlers)
        await waitFor(() => seen.snapshots.length === 1, 'the first snapshot')
        await waitFor(() => bob.status() === 'open', 'bob to be open')

        await server.restart()
        await waitFor(() => bob.status() === 'open', 'bob to be open again')
        await waitFor(() => seen.snapshots.length === 2, 'the snapshot after the restart')
        await bob.write([{ op: 'insert', collection: 'notes', row: note('n2', 'bob') }])

        await waitFor(() => seen.inserts.some((row) => row.id === 'n2'), 'the insert after the restart')
        expect(alice.status()).toBe('open')
    })

    it('a write while the connection is closed rejects with offline', async () => {
        const alice = open('alice')
        await waitFor(() => alice.status() === 'open', 'alice to be open')
        await server.stop()
        await waitFor(() => alice.status() === 'closed', 'alice to notice the close')

        const result = alice.write([{ op: 'insert', collection: 'notes', row: note('n1', 'alice') }])
        await expect(result).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'offline')
    })

    it('a subscription to an unknown collection reports the server error', async () => {
        const alice = open('alice')
        let reported: FerrobaseError | null = null
        alice.subscribe('nope', null, { ...collector().handlers, onError: (error) => (reported = error) })
        await waitFor(() => reported !== null, 'the error of the sub')
        expect((reported as FerrobaseError | null)?.code).toBe('unknown_collection')
    })
})
