// A write that is answered only after a reconnect, with an ordered window and a full list on one
// collection (the example's "First five" and its list). The frames are those of the browser test
// "a resumed subscription that the server refuses" when the socket closed before the write's answer.
import { createCollection, createLiveQueryCollection } from '@tanstack/db'
import { afterEach, describe, expect, it, vi } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import { type Connection, connect, ferrobaseCollection } from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

const SESSION = 'd'.repeat(32)

interface SubFrame {
    t: string
    id: string
    limit?: number
    since?: number
}

// The note named `name` of the user named `owner`: its id is `testId(name)` and its owner `testId(owner)`.
const note = (name: string, title: string, owner = 'bob') => ({ _version: 1, id: testId(name), owner: testId(owner), private: false, title })

describe('a write answered after a reconnect, with a window and a full list', () => {
    const connections: Connection[] = []
    afterEach(() => {
        for (const connection of connections.splice(0)) connection.close()
        vi.useRealTimers()
    })

    /** Alice's collection with both live queries, her optimistic note "R5 kept", and a socket that closed before its answer. */
    async function start() {
        vi.useFakeTimers()
        const fakes = fakeSockets()
        const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakes.factory, random: () => 0.5 })
        connections.push(connection)
        const socket = (index: number) => fakes.sockets[index] as FakeSocket
        const subs = (index: number) => socket(index).frames().filter((frame) => frame.t === 'sub') as unknown as SubFrame[]
        const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
        const all = createLiveQueryCollection((q) => q.from({ note: notes }).orderBy(({ note }) => note.title))
        const firstFive = createLiveQueryCollection((q) =>
            q
                .from({ note: notes })
                .orderBy(({ note }) => note.title)
                .limit(5)
        )
        // Every length of the full list that a subscriber saw.
        const lengths: number[] = []
        all.subscribeChanges(() => lengths.push(all.size), { includeInitialState: true })
        firstFive.subscribeChanges(() => {}, { includeInitialState: true })
        socket(0).fireOpen()
        socket(0).receive(ready(0, SESSION, false))
        await vi.advanceTimersByTimeAsync(0)
        for (const sub of subs(0)) socket(0).receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 0 })
        await vi.advanceTimersByTimeAsync(0)
        notes.insert({ id: testId('r5'), title: 'R5 kept', private: false, owner: testId('alice') })
        await vi.advanceTimersByTimeAsync(0)
        const write = socket(0).frames().find((frame) => frame.t === 'write')
        socket(0).fireClose(1006)
        await vi.advanceTimersByTimeAsync(300)
        socket(1).fireOpen()
        socket(1).receive(ready(12, SESSION, true))
        await vi.advanceTimersByTimeAsync(0)
        const resumed = subs(1).filter((sub) => sub.since !== undefined)
        expect(resumed).toHaveLength(2)
        const titles = (view: typeof all) => view.toArray.map((row) => row.title)
        return { socket, subs, all, firstFive, lengths, write, resumed, titles }
    }

    it('both resumed subscriptions are refused: the row leaves when the write settles, and the new window load brings it back first', async () => {
        const { socket, subs, all, firstFive, write, resumed, titles } = await start()
        for (const sub of resumed) {
            socket(1).receive({ t: 'error', code: 'too_many_rows', message: 'the result has more than 10000 rows; a filter or a limit must narrow it', id: sub.id })
            await vi.advanceTimersByTimeAsync(10)
        }
        socket(1).receive({ t: 'writeResult', id: write?.id, ok: true, seq: 1 })
        await vi.advanceTimersByTimeAsync(10)
        // The write settled, and no subscription can bring the server's row: the optimistic row left.
        expect(titles(all)).toEqual([])
        const load = subs(1).filter((sub) => sub.since === undefined && sub.limit === 5)
        expect(load).toHaveLength(1)
        const rows = [note('r5', 'R5 kept', 'alice'), note('b0', 'zz 0'), note('b1', 'zz 1'), note('b2', 'zz 2'), note('b3', 'zz 3')]
        socket(1).receive({ t: 'snapshot', sub: load[0]?.id, rows, seq: 12, until: { value: 'zz 3' } })
        await vi.advanceTimersByTimeAsync(1000)
        const expected = ['R5 kept', 'zz 0', 'zz 1', 'zz 2', 'zz 3']
        expect(titles(all)).toEqual(expected)
        expect(titles(firstFive)).toEqual(expected)
    })

    // The server answers the resumed subs before the write that follows them; the other order is checked too.
    it.each([
        ['the deltas come first', false],
        ['the write answer comes first', true],
    ])('the resumed subscriptions take deltas (%s): the row never leaves the list', async (_name, answerFirst) => {
        const { socket, all, firstFive, lengths, write, resumed, titles } = await start()
        const row = note('r5', 'R5 kept', 'alice')
        const answer = async () => {
            socket(1).receive({ t: 'writeResult', id: write?.id, ok: true, seq: 1 })
            await vi.advanceTimersByTimeAsync(10)
        }
        if (answerFirst) await answer()
        for (const sub of resumed) {
            socket(1).receive({ t: 'delta', sub: sub.id, since: 0, seq: 12, rows: [row], deletes: [] })
            await vi.advanceTimersByTimeAsync(10)
        }
        if (!answerFirst) await answer()
        await vi.advanceTimersByTimeAsync(1000)
        expect(titles(all)).toEqual(['R5 kept'])
        expect(titles(firstFive)).toEqual(['R5 kept'])
        // From the optimistic insert on, the list never had 0 rows.
        expect(lengths.slice(lengths.indexOf(1))).not.toContain(0)
    })
})
