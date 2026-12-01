import { and, createCollection, createLiveQueryCollection, eq, gt, gte, lt, lte, not, or, upper } from '@tanstack/db'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { type Connection, connect, type Expr, ferrobaseCollection, FerrobaseError } from '../src/index.ts'
import { waitFor } from './helpers.ts'
import { Gate } from './sockets.ts'
import { startServer, type TestServer } from './server.ts'

interface Note {
    id: string
    title: string
    private: boolean
    owner: string
}

describe('ferrobaseCollection', () => {
    let server: TestServer
    const connections: Connection[] = []
    const subscribed: { collection: string; where: Expr | null }[] = []

    function notesFor(userId: string, gate?: Gate) {
        const real = connect({ url: server.wsUrl, userId, webSocketFactory: gate?.factory })
        connections.push(real)
        const connection: Connection = {
            ...real,
            subscribe(collection, where, handlers) {
                subscribed.push({ collection, where })
                return real.subscribe(collection, where, handlers)
            },
            write: (ops) => real.write(ops),
            status: () => real.status(),
            close: () => real.close(),
        }
        return createCollection(ferrobaseCollection<Note>({ connection, collection: 'notes/notes' }))
    }

    function everything(notes: ReturnType<typeof notesFor>) {
        return createLiveQueryCollection((q) => q.from({ note: notes }))
    }

    function newNote(id: string, owner: string, title = `Note ${id}`): Note {
        return { id, title, private: false, owner }
    }

    beforeEach(async () => {
        subscribed.length = 0
        server = await startServer()
    })

    afterEach(async () => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        await server.stop()
    })

    it('a live query shows rows and updates when another user writes', async () => {
        const alice = notesFor('alice')
        const bob = notesFor('bob')
        const bobsView = everything(bob)
        const alicesView = everything(alice)
        await bobsView.preload()
        await alicesView.preload()
        expect(bobsView.toArray).toEqual([])

        await alice.insert(newNote('n1', 'alice')).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see the note')
        expect(bobsView.toArray[0]).toMatchObject({ id: 'n1', owner: 'alice' })

        await alice.update('n1', (draft) => {
            draft.title = 'Renamed'
        }).isPersisted.promise
        await waitFor(() => bobsView.toArray[0]?.title === 'Renamed', 'bob to see the new title')

        await alice.delete('n1').isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 0, 'bob to see the delete')
    })

    it('an optimistic insert shows at once and stays after the server confirms it', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert(newNote('n1', 'alice'))
        expect(view.toArray.map((row) => row.id)).toEqual(['n1'])

        await transaction.isPersisted.promise
        expect(view.toArray).toHaveLength(1)
        expect(view.toArray[0]).toMatchObject({ id: 'n1', title: 'Note n1' })
        // The row now comes from the server, so it carries the server's version.
        expect(view.toArray[0]).toHaveProperty('_version')
    })

    it('an insert that the hook rejects leaves the collection', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert(newNote('n1', 'alice', '   '))
        expect(view.toArray).toHaveLength(1)
        await expect(transaction.isPersisted.promise).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'hook_rejected'
        )
        expect(view.toArray).toHaveLength(0)
    })

    it('an insert with a value that is not a scalar rejects with invalid_row and leaves the collection', async () => {
        const alice = notesFor('alice')
        const view = everything(alice)
        await view.preload()

        const transaction = alice.insert({ ...newNote('n1', 'alice'), title: [] as unknown as string })
        expect(view.toArray).toHaveLength(1)
        await expect(transaction.isPersisted.promise).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'invalid_row'
        )
        expect(view.toArray).toHaveLength(0)
    })

    it('a where filter reaches the server', async () => {
        const alice = notesFor('alice')
        const view = createLiveQueryCollection((q) =>
            q.from({ note: alice }).where(({ note }) => eq(note.private, false))
        )
        await view.preload()
        expect(subscribed).toEqual([{ collection: 'notes/notes', where: { eq: [{ field: 'private' }, { value: false }] } }])
    })

    it('an operator that cannot be translated fails with its name', async () => {
        const alice = notesFor('alice')
        const view = createLiveQueryCollection((q) =>
            q.from({ note: alice }).where(({ note }) => eq(upper(note.title), 'X'))
        )
        await expect(view.preload()).rejects.toThrow(/"upper"/)
        expect(subscribed).toEqual([])
    })

    it('and, or, not and every comparison reach the server as one tree', async () => {
        const alice = notesFor('alice')
        const view = createLiveQueryCollection((q) =>
            q.from({ note: alice }).where(({ note }) =>
                and(
                    or(gt(note.title, 'a'), gte(note.title, 'b')),
                    not(lt(note.title, 'c')),
                    lte(note.title, 'd'),
                    eq(note.owner, 'alice')
                )
            )
        )
        await view.preload()
        expect(subscribed.map((s) => s.where)).toEqual([
            {
                and: [
                    { or: [{ gt: [{ field: 'title' }, { value: 'a' }] }, { gte: [{ field: 'title' }, { value: 'b' }] }] },
                    { not: { lt: [{ field: 'title' }, { value: 'c' }] } },
                    { lte: [{ field: 'title' }, { value: 'd' }] },
                    { eq: [{ field: 'owner' }, { value: 'alice' }] },
                ],
            },
        ])
    })

    it('a filtered view drops a row that leaves the filter while an unfiltered view keeps it', async () => {
        const alice = notesFor('alice')
        const bob = notesFor('bob')
        const alicesView = everything(alice)
        await alicesView.preload()
        const everyNote = everything(bob)
        const kept = createLiveQueryCollection((q) =>
            q.from({ note: bob }).where(({ note }) => eq(note.title, 'Keep'))
        )
        await everyNote.preload()
        await kept.preload()

        await alice.insert(newNote('n1', 'alice', 'Keep')).isPersisted.promise
        await alice.insert(newNote('n2', 'alice', 'Other')).isPersisted.promise
        await waitFor(() => everyNote.toArray.length === 2, 'both notes in the unfiltered view')
        expect(kept.toArray.map((row) => row.id)).toEqual(['n1'])

        await alice.update('n1', (draft) => {
            draft.title = 'Gone'
        }).isPersisted.promise
        await waitFor(() => kept.toArray.length === 0, 'the note to leave the filtered view')
        expect(everyNote.toArray.map((row) => row.title).sort()).toEqual(['Gone', 'Other'])
    })

    it('after a server restart a view gets the writes that follow', async () => {
        const alice = notesFor('alice')
        const bob = notesFor('bob')
        const alicesView = everything(alice)
        const bobsView = everything(bob)
        await alicesView.preload()
        await bobsView.preload()
        await alice.insert(newNote('n1', 'alice')).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 1, 'bob to see n1')

        await server.restart()
        await waitFor(() => alice.status === 'ready' && connections.every((c) => c.status() === 'open'), 'both to be open again')
        await alice.insert(newNote('n2', 'alice')).isPersisted.promise
        await waitFor(() => bobsView.toArray.length === 2, 'bob to see n2 after the restart')
        expect(bobsView.toArray.map((row) => row.id).sort()).toEqual(['n1', 'n2'])
    })

    it('a snapshot after a reconnect removes a row that was deleted while the client was offline', async () => {
        const gate = new Gate()
        const alice = notesFor('alice', gate)
        const bob = notesFor('bob')
        const alicesView = everything(alice)
        await alicesView.preload()
        const bobsView = everything(bob)
        await bobsView.preload()
        await bob.insert(newNote('A', 'bob')).isPersisted.promise
        await bob.insert(newNote('B', 'bob')).isPersisted.promise
        await waitFor(() => alicesView.toArray.length === 2, 'alice to see A and B')

        gate.offline = true
        gate.current?.close()
        await waitFor(() => connections[0]?.status() === 'closed', 'alice to be closed')
        await bob.delete('B').isPersisted.promise
        await bob.insert(newNote('C', 'bob')).isPersisted.promise
        expect(alicesView.toArray.map((row) => row.id).sort()).toEqual(['A', 'B'])

        gate.offline = false
        await waitFor(
            () => alicesView.toArray.map((row) => row.id).sort().join() === 'A,C',
            'alice to hold exactly A and C after the reconnect'
        )
    })
})
