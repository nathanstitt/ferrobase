// The facts of the overlay (facts file, O1 to O11; 2c spec section 9), with TanStack DB alone. The mutation function
// of a write resolves when the entry is stored, and the change stays visible through an overlay: a transaction that
// is never committed (state `pending`; client/src/restore.ts, through tests/overlay-kit.ts). The tests prove: no event at the hand-over and no old
// value at the answer; the sync is free while the entry waits; a refusal; insert and delete; a row that the store does
// not hold; two entries on one row; live queries; the scope of the overlay; the garbage collection.
//
// No server and no adapter: the test drives the sync of each collection by hand (tests/overlay-kit.ts). No test waits
// on time; O10 and O11 use fake timers (the garbage collection of TanStack DB).

import { createLiveQueryCollection, createTransaction, eq, type Transaction } from '@tanstack/db'
import { afterEach, describe, expect, it, vi } from 'vitest'
import {
    deferred,
    distinct,
    dropOverlay,
    type Handler,
    item,
    overlayOf,
    pendingWrite,
    probeCollection,
    record,
    refuseOverlay,
    showOverlay,
    stored,
    testOverlay,
} from './overlay-kit.ts'

/**
 * A handler as the queue's: it makes the overlay in the same tick, and resolves when the test says "stored". The overlay
 * is the queue's (`showOverlay`), or with `probe` the first probe (`testOverlay`, which can be of the default scope: O5).
 */
function queueHandler(scope: 'own' | 'default' = 'own', probe = false) {
    const overlays: Transaction[] = []
    const storedSteps: Array<ReturnType<typeof deferred>> = []
    const handler: Handler = ({ transaction }) => {
        const mutations = stored(transaction.mutations)
        overlays.push(probe ? testOverlay(mutations, scope === 'own' ? { of: transaction } : { scope: 'default' }) : showOverlay(mutations, { of: transaction }))
        const step = deferred()
        storedSteps.push(step)
        return step.promise
    }
    /** The overlay of the write number `index`; the test fails when the handler did not run for it. */
    const overlay = (index: number): Transaction => {
        const found = overlays[index]
        if (found === undefined) {
            throw new Error(`the handler made no overlay number ${index}`)
        }
        return found
    }
    /** Stores every entry, and waits until each transaction of the app settled. */
    // Any transaction of the app: a collection write gives a `Transaction` of its row type, `createTransaction` one of `object`.
    const storeAll = async (transactions: ReadonlyArray<{ when(state: 'settled'): Promise<unknown> }>) => {
        for (const step of storedSteps) {
            step.resolve()
        }
        await Promise.all(transactions.map((transaction) => transaction.when('settled')))
    }
    return { handler, overlay, storedSteps, storeAll }
}

const FAKED = ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date', 'performance'] as const

afterEach(() => {
    vi.useRealTimers()
})

describe('facts: an overlay keeps a queued change visible and holds nothing (TanStack DB alone)', () => {
    it('O1 update: no event at the hand-over, the sync is free, no old value at the answer', async () => {
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        a.sync([item('r1', 'server'), item('r5', 'r5', 5)])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        expect(transaction.state).toBe('persisting')
        expect(seen).toEqual(['insert:server', 'update:local'])
        queue.storedSteps[0]?.resolve()
        await transaction.when('settled')
        expect(transaction.state).toBe('completed')
        expect(queue.overlay(0).state).toBe('pending')
        expect(seen).toEqual(['insert:server', 'update:local'])
        expect(a.collection.get('r1')?.title).toBe('local')
        // The sync is not held: a row of another user shows at once.
        expect(a.sync([item('r2')])).toBe(true)
        expect(a.collection.has('r2')).toBe(true)
        // The answer: the stream brings the server's row (applied under the overlay), then the overlay goes.
        expect(a.sync([{ ...item('r1', 'local'), _version: 2 }])).toBe(true)
        expect(pendingWrite(a.collection, 'r1')).toBe(true)
        dropOverlay(queue.overlay(0))
        expect(a.collection.get('r1')).toMatchObject({ title: 'local', _version: 2 })
        expect(distinct(seen)).toEqual(['insert:server', 'update:local'])
        expect(pendingWrite(a.collection, 'r1')).toBe(false)
    })

    it('O2 a refused entry: its overlay goes and the server row shows; a later overlay on the row stays', async () => {
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        a.sync([item('r1', 'server')])
        const first = a.collection.update('r1', (row) => {
            row.title = 'first'
        })
        const second = a.collection.update('r1', (row) => {
            row.rank = 7
        })
        await queue.storeAll([first, second])
        expect(a.collection.get('r1')).toMatchObject({ title: 'first', rank: 7 })
        // The server refuses the first entry.
        refuseOverlay(queue.overlay(0))
        expect(queue.overlay(0).state).toBe('failed')
        expect(queue.overlay(1).state).toBe('pending')
        // A limit (the same with `persisting`): the second snapshot is a whole row, so it still shows `first`.
        expect(a.collection.get('r1')).toMatchObject({ title: 'first', rank: 7 })
        // The server accepts the second: its row comes, the overlay goes.
        a.sync([{ ...item('r1', 'server', 7), _version: 2 }])
        dropOverlay(queue.overlay(1))
        expect(a.collection.get('r1')).toMatchObject({ title: 'server', rank: 7, _version: 2 })
    })

    it('O3 insert, delete, and a row that the store does not hold', async () => {
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        a.sync([item('gone')])
        const seenNew = record(a.collection, 'new')
        await queue.storeAll([a.collection.insert(item('new', 'made offline')), a.collection.delete('gone')])
        expect(a.collection.has('new')).toBe(true)
        expect(a.collection.has('gone')).toBe(false)
        // The app changes the row that only the overlay holds (as S1.8).
        const edit = a.collection.update('new', (row) => {
            row.title = 'edited'
        })
        queue.storedSteps[2]?.resolve()
        await edit.when('settled')
        expect(a.collection.get('new')?.title).toBe('edited')
        // A restored update of a row that the store does not hold (after a restart: no synced row).
        const restored = overlayOf(a.collection, { type: 'update', modified: item('far', 'restored'), original: item('far'), changes: { title: 'restored' } })
        expect(a.collection.get('far')?.title).toBe('restored')
        // The snapshot comes later and is not held: it is applied under the overlay.
        expect(a.sync([item('far', 'server'), item('other')])).toBe(true)
        expect(a.collection.get('far')?.title).toBe('restored')
        expect(a.collection.has('other')).toBe(true)
        // The delete is refused: the row shows again.
        refuseOverlay(queue.overlay(1))
        expect(a.collection.has('gone')).toBe(true)
        // The insert is accepted: the row never left the screen.
        a.sync([{ ...item('new', 'made offline'), _version: 1 }])
        dropOverlay(queue.overlay(0))
        expect(a.collection.get('new')?.title).toBe('edited')
        expect(seenNew.some((entry) => entry.startsWith('delete'))).toBe(false)
        refuseOverlay(restored)
        expect(a.collection.get('far')?.title).toBe('server')
    })

    it('O4 a server change of the same row while the entry waits is applied below, and hidden by the whole-row snapshot', async () => {
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        a.sync([item('r1', 'server', 1)])
        await queue.storeAll([
            a.collection.update('r1', (row) => {
                row.title = 'local'
            }),
        ])
        // Another user changes `rank`.
        expect(a.sync([{ ...item('r1', 'server', 9), _version: 2 }])).toBe(true)
        expect(a.collection.base.get('r1')?.rank).toBe(9)
        // A limit: the row shows the old rank until the entry is answered.
        expect(a.collection.get('r1')).toMatchObject({ title: 'local', rank: 1 })
        // The server applies the entry on top: the merged row.
        a.sync([{ ...item('r1', 'local', 9), _version: 3 }])
        dropOverlay(queue.overlay(0))
        expect(a.collection.get('r1')).toMatchObject({ title: 'local', rank: 9, _version: 3 })
    })

    it('O5 a failed transaction of the app on the same row: an overlay of the default scope is rolled back, an overlay of its own scope stays', async () => {
        const results: string[] = []
        for (const scope of ['default', 'own'] as const) {
            const queue = queueHandler(scope, true)
            const a = probeCollection('a', { handler: queue.handler })
            a.sync([item('r1', 'server')])
            await queue.storeAll([
                a.collection.update('r1', (row) => {
                    row.title = 'queued'
                }),
            ])
            // The next write of the app is refused at once (`queue_full`): the queue ends its overlay, then the handler rejects.
            const failing = a.collection.update('r1', (row) => {
                row.title = 'too much'
            })
            refuseOverlay(queue.overlay(1))
            queue.storedSteps[1]?.reject(new Error('queue_full'))
            await expect(failing.when('settled')).rejects.toThrow('queue_full')
            results.push(`${scope}:${queue.overlay(0).state}:${a.collection.get('r1')?.title}`)
        }
        expect(results).toEqual(['default:failed:server', 'own:pending:queued'])
    })

    it('O6 two entries on one row keep their order when the storage steps settle out of order, and at each answer', async () => {
        // Each transaction gets its own time: with an equal `createdAt`, DB compares the sequence numbers of two scopes
        // (the app's and the overlays'), and the result would depend on the tests that ran before.
        vi.useFakeTimers({ toFake: ['Date'] })
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        vi.setSystemTime(1000)
        const one = a.collection.update('r1', (row) => {
            row.title = 'one'
        })
        vi.setSystemTime(2000)
        const two = a.collection.update('r1', (row) => {
            row.title = 'two'
        })
        vi.setSystemTime(3000)
        // The second entry is stored first.
        queue.storedSteps[1]?.resolve()
        await two.when('settled')
        expect(one.state).toBe('persisting')
        expect(a.collection.get('r1')?.title).toBe('two')
        queue.storedSteps[0]?.resolve()
        await one.when('settled')
        expect(a.collection.get('r1')?.title).toBe('two')
        // The answers, in order.
        a.sync([{ ...item('r1', 'one'), _version: 2 }])
        dropOverlay(queue.overlay(0))
        expect(a.collection.get('r1')?.title).toBe('two')
        a.sync([{ ...item('r1', 'two'), _version: 3 }])
        dropOverlay(queue.overlay(1))
        expect(a.collection.get('r1')).toMatchObject({ title: 'two', _version: 3 })
        expect(distinct(seen)).toEqual(['insert:server', 'update:one', 'update:two'])
    })

    it('O7 live queries: a join, and orderBy with limit, show the overlay and the free sync', async () => {
        const queue = queueHandler()
        const notes = probeCollection('notes', { handler: queue.handler })
        const authors = probeCollection('authors', { handler: queue.handler })
        notes.sync([
            { ...item('n1', 'n1', 1), owner: 'u1' },
            { ...item('n3', 'n3', 3), owner: 'u1' },
        ])
        authors.sync([item('u1', 'Ann')])
        const joined = createLiveQueryCollection({
            startSync: true,
            query: (q) =>
                q
                    .from({ note: notes.collection })
                    .join({ author: authors.collection }, ({ note, author }) => eq(note.owner, author.id), 'inner')
                    .select(({ note, author }) => ({ id: note.id, title: note.title, author: author.title })),
        })
        const top2 = createLiveQueryCollection({
            startSync: true,
            query: (q) =>
                q
                    .from({ note: notes.collection })
                    .orderBy(({ note }) => note.rank, 'asc')
                    .limit(2),
        })
        await Promise.all([joined.preload(), top2.preload()])
        await queue.storeAll([
            notes.collection.insert({ ...item('n2', 'offline', 2), owner: 'u1' }),
            authors.collection.update('u1', (row) => {
                row.title = 'Anna'
            }),
        ])
        expect(top2.toArray.map((row) => row.id)).toEqual(['n1', 'n2'])
        expect(joined.toArray.map((row) => `${row.id}:${row.author}`).sort()).toEqual(['n1:Anna', 'n2:Anna', 'n3:Anna'])
        // A row of another user comes while both entries wait: it shows at once, in order.
        expect(notes.sync([{ ...item('n0', 'n0', 0), owner: 'u1' }])).toBe(true)
        expect(top2.toArray.map((row) => row.id)).toEqual(['n0', 'n1'])
        // A new live query is ready while the entries wait (with a `persisting` transaction its preload waits:
        // https://github.com/TanStack/db/issues/2184).
        const late = createLiveQueryCollection({ startSync: true, query: (q) => q.from({ note: notes.collection }).where(({ note }) => eq(note.id, 'n2')) })
        await late.preload()
        expect(late.toArray.map((row) => row.title)).toEqual(['offline'])
    })

    it('O8 one transaction over two collections: one overlay, both collections free', async () => {
        const queue = queueHandler()
        const a = probeCollection('a')
        const b = probeCollection('b')
        const transaction = createTransaction({ mutationFn: queue.handler })
        transaction.mutate(() => {
            a.collection.insert(item('a1'))
            b.collection.insert(item('b1'))
        })
        queue.storedSteps[0]?.resolve()
        await transaction.when('settled')
        expect(queue.overlay(0).mutations).toHaveLength(2)
        expect(a.sync([item('a9')])).toBe(true)
        expect(b.sync([item('b9')])).toBe(true)
        expect([a.collection.has('a1'), b.collection.has('b1')]).toEqual([true, true])
        refuseOverlay(queue.overlay(0))
        expect([a.collection.has('a1'), b.collection.has('b1')]).toEqual([false, false])
    })

    it('O9 the row tells the app that it is not saved: $hasPendingWrites is true while the overlay lives', async () => {
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        a.sync([item('r1', 'server')])
        await queue.storeAll([
            a.collection.update('r1', (row) => {
                row.title = 'local'
            }),
        ])
        const live = createLiveQueryCollection({ startSync: true, query: (q) => q.from({ row: a.collection }) })
        await live.preload()
        expect(live.toArray.map((row) => row.$hasPendingWrites)).toEqual([true])
        a.sync([{ ...item('r1', 'local'), _version: 2 }])
        dropOverlay(queue.overlay(0))
        expect(live.toArray.map((row) => row.$hasPendingWrites)).toEqual([false])
    })

    it('O13 a transaction of the app committed after a later transaction on the same row: the overlays sort by creation, the queue by commit', async () => {
        vi.useFakeTimers({ toFake: ['Date'] })
        const queue = queueHandler()
        const a = probeCollection('a')
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        vi.setSystemTime(1000)
        const first = createTransaction({ autoCommit: false, mutationFn: queue.handler })
        first.mutate(() => {
            a.collection.update('r1', (row) => {
                row.title = 'first'
            })
        })
        vi.setSystemTime(2000)
        const second = createTransaction({ autoCommit: false, mutationFn: queue.handler })
        second.mutate(() => {
            a.collection.update('r1', (row) => {
                row.title = 'second'
            })
        })
        // The app commits the later transaction first. The queue stores and sends its entries in the order of the
        // handler calls: `second`, then `first`. So the server's last value is `first`.
        vi.setSystemTime(3000)
        second.commit()
        vi.setSystemTime(4000)
        first.commit()
        await queue.storeAll([first, second])
        expect([queue.overlay(0).mutations[0]?.modified, queue.overlay(1).mutations[0]?.modified]).toMatchObject([{ title: 'second' }, { title: 'first' }])
        // The overlays take the places of the app's transactions (`of`): created 1000 and 2000. So `second` is on top,
        // as DB shows two `persisting` transactions. Overlays that sorted by the time they were made (3000, 4000)
        // would show `first`.
        expect(a.collection.get('r1')?.title).toBe('second')
        // The answers in the order of the queue: `second`, then `first`. The row shows `first` again at the second
        // answer: the screen showed `second` while the server's last value was `first`.
        a.sync([{ ...item('r1', 'second'), _version: 2 }])
        dropOverlay(queue.overlay(0))
        expect(a.collection.get('r1')?.title).toBe('first')
        a.sync([{ ...item('r1', 'first'), _version: 3 }])
        dropOverlay(queue.overlay(1))
        expect(a.collection.get('r1')).toMatchObject({ title: 'first', _version: 3 })
        expect(distinct(seen)).toEqual(['insert:server', 'update:first', 'update:second', 'update:first'])
    })

    it('O14 a restored or adopted entry that shows after a live write on the same row sorts below the live write', async () => {
        vi.useFakeTimers({ toFake: ['Date'] })
        vi.setSystemTime(5000)
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        a.sync([item('r1', 'server')])
        const live = a.collection.update('r1', (row) => {
            row.title = 'live, newer'
        })
        await queue.storeAll([live])
        // The collection registers late (or another tab's entry is adopted): the older entry shows after the live one.
        vi.setSystemTime(6000)
        const older = overlayOf(a.collection, { type: 'update', modified: item('r1', 'restored, older'), original: item('r1', 'server'), changes: { title: 'restored, older' } }, { order: 1 })
        expect(a.collection.get('r1')?.title).toBe('live, newer')
        // Its answer comes first (the queue sends in order); the live overlay stays on top.
        dropOverlay(older)
        expect(a.collection.get('r1')?.title).toBe('live, newer')
        dropOverlay(queue.overlay(0))
    })

    it('O15 the server deletes a row that has a queued update: the row shows with the queued value until the refusal', async () => {
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        await queue.storeAll([
            a.collection.update('r1', (row) => {
                row.title = 'local'
            }),
        ])
        // Another user deletes the row. The delete is applied to the synced rows; the overlay still shows the row.
        expect(a.sync([{ delete: 'r1' }])).toBe(true)
        expect(a.collection.base.has('r1')).toBe(false)
        expect(a.collection.get('r1')?.title).toBe('local')
        expect(pendingWrite(a.collection, 'r1')).toBe(true)
        // Nothing else ends it: only the answer of the entry (`not_found`) does.
        refuseOverlay(queue.overlay(0))
        expect(a.collection.has('r1')).toBe(false)
        expect(distinct(seen)).toEqual(['insert:server', 'update:local', 'delete:local'])
    })

    it('O16 a queued insert whose id the server holds hides the server row until the refusal', async () => {
        const queue = queueHandler()
        const a = probeCollection('a', { handler: queue.handler })
        const seen = record(a.collection, 'x')
        await queue.storeAll([a.collection.insert(item('x', 'mine'))])
        // The server has a row with the same id (another device made it): it is applied to the synced rows, and hidden.
        expect(a.sync([item('x', 'theirs')])).toBe(true)
        expect(a.collection.base.get('x')?.title).toBe('theirs')
        expect(a.collection.get('x')?.title).toBe('mine')
        // The `conflict` refusal ends the overlay: the server's row shows.
        refuseOverlay(queue.overlay(0))
        expect(a.collection.get('x')?.title).toBe('theirs')
        expect(distinct(seen)).toEqual(['insert:mine', 'update:theirs'])
    })

    it('O12 the transaction that a handler gets is the object that the write call returned', async () => {
        const got: object[] = []
        const handler: Handler = ({ transaction }) => {
            got.push(transaction)
            return Promise.resolve()
        }
        const a = probeCollection('a', { handler })
        const insert = a.collection.insert(item('r1'))
        await insert.when('settled')
        const manual = createTransaction({ mutationFn: handler })
        manual.mutate(() => {
            a.collection.insert(item('r2'))
        })
        await manual.when('settled')
        expect(got).toHaveLength(2)
        expect(got[0]).toBe(insert)
        expect(got[1]).toBe(manual)
    })

    it('O10 a collection with an overlay and no subscriber is cleaned up, and the overlay is lost', async () => {
        vi.useFakeTimers({ toFake: [...FAKED] })
        const a = probeCollection('a', { gcTime: 1000 })
        a.sync([item('r1', 'server')])
        const screen = a.collection.subscribeChanges(() => {})
        // The first probe: the queue's overlay holds a subscription of its collection (O11), so it cannot show this fact.
        const waiting = overlayOf(a.collection, { type: 'update', modified: item('r1', 'queued'), original: item('r1', 'server'), changes: { title: 'queued' } }, undefined, true)
        expect(a.collection.get('r1')?.title).toBe('queued')
        screen.unsubscribe()
        await vi.advanceTimersByTimeAsync(60_000)
        expect(a.collection.status).toBe('cleaned-up')
        expect(waiting.state).toBe('pending')
        // The collection starts again: the row shows as the sync gives it, without the overlay.
        const again = a.collection.subscribeChanges(() => {})
        a.sync([item('r1', 'server')])
        expect(a.collection.get('r1')?.title).toBe('server')
        again.unsubscribe()
    })

    it('O11 a subscription of the queue keeps the collection, and the overlay, while an entry waits', async () => {
        vi.useFakeTimers({ toFake: [...FAKED] })
        const a = probeCollection('a', { gcTime: 1000 })
        a.sync([item('r1', 'server')])
        const screen = a.collection.subscribeChanges(() => {})
        const waiting = overlayOf(a.collection, { type: 'update', modified: item('r1', 'queued'), original: item('r1', 'server'), changes: { title: 'queued' } })
        const hold = a.collection.subscribeChanges(() => {})
        screen.unsubscribe()
        await vi.advanceTimersByTimeAsync(60_000)
        expect(a.collection.status).toBe('ready')
        expect(a.collection.get('r1')?.title).toBe('queued')
        dropOverlay(waiting)
        hold.unsubscribe()
        await vi.advanceTimersByTimeAsync(60_000)
        expect(a.collection.status).toBe('cleaned-up')
    })
})
