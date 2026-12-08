// The facts of the options that 2c did not take (facts file, "The options"), with TanStack DB alone. Each test name
// says the verdict of its option, and each test asserts what the option shows on the screen. They stay in the suite:
// a new version of TanStack DB that changes a verdict fails a test here.
//
// No server and no adapter: the test drives the sync of each collection by hand (tests/overlay-kit.ts). No test waits
// on time; the options with a limit use fake timers.

import { coalesce, createCollection, createLiveQueryCollection, eq, localOnlyCollectionOptions, type Transaction } from '@tanstack/db'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { deferred, distinct, type Handler, type Item, item, pendingWrite, type Probe, probeCollection, record, stored } from './overlay-kit.ts'
import { showOverlay } from './restore-probe.ts'

afterEach(() => {
    vi.useRealTimers()
})

describe('option: the transaction completes when the entry is stored, and nothing else keeps the change', () => {
    it('FAILS: the row shows the old server value from the hand-over until the answer', async () => {
        const a = probeCollection('a', { handler: 'resolves' })
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        await transaction.when('settled')
        // No sync data came, so there is nothing to apply the change again on: the optimistic state must stay all the time.
        expect(distinct(seen)).toEqual(['insert:server', 'update:local', 'update:server'])
    })
})

describe('option: the adapter writes the change as synced data (begin, write, commit)', () => {
    /** A collection whose handler writes the mutations as synced rows, and resolves. */
    function localWriter(): Probe {
        const made: { probe?: Probe } = {}
        const handler: Handler = ({ transaction }) => {
            // Held behind this transaction; it publishes together with the drop of the optimistic state.
            made.probe?.sync(transaction.mutations.map((mutation) => (mutation.type === 'delete' ? { delete: String(mutation.key) } : { ...item(String(mutation.key)), ...mutation.modified })))
            return Promise.resolve()
        }
        const probe = probeCollection('a', { handler })
        made.probe = probe
        return probe
    }

    it('WORKS for the hand-over: no old value, and the sync is free after it', async () => {
        const a = localWriter()
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        await transaction.when('settled')
        expect(distinct(seen)).toEqual(['insert:server', 'update:local'])
        expect(a.sync([item('r2')])).toBe(true)
    })

    it('FAILS without a second store of the server rows: the row says "saved", the server row is lost, and a change of another user shows the old value', async () => {
        const a = localWriter()
        a.sync([item('r1', 'server', 1)])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        await transaction.when('settled')
        expect(pendingWrite(a.collection, 'r1')).toBe(false)
        expect(a.collection.base.get('r1')?.title).toBe('local')
        // Another user changes `rank` before the server has the entry: the frame carries the server's title.
        a.sync([{ ...item('r1', 'server', 9), _version: 2 }])
        expect(distinct(seen)).toEqual(['insert:server', 'update:local', 'update:server'])
    })
})

describe('option: an overlay collection, a live query that merges queue rows over the synced rows', () => {
    it('WORKS WITH A CONDITION that 2c does not accept: the app must read the overlay collection and write the base collection', async () => {
        const base = probeCollection('base', { handler: 'resolves' })
        base.sync([item('r1', 'server', 1), item('gone', 'gone', 2)])
        type QueueRow = { id: string; title: string | null; rank: number | null; deleted: boolean }
        const queueRows = createCollection(localOnlyCollectionOptions<QueueRow, string>({ id: `queue-rows-of-${base.collection.id}`, getKey: (row) => row.id }))
        const merged = createLiveQueryCollection({
            startSync: true,
            query: (q) =>
                q
                    .from({ row: base.collection })
                    .join({ local: queueRows }, ({ row, local }) => eq(row.id, local.id), 'full')
                    .select(({ row, local }) => ({
                        id: coalesce(local.id, row.id),
                        title: coalesce(local.title, row.title),
                        rank: coalesce(local.rank, row.rank),
                        deleted: coalesce(local.deleted, false),
                    })),
        })
        await merged.preload()
        await Promise.all([
            queueRows.insert({ id: 'r1', title: 'local', rank: null, deleted: false }).when('settled'),
            queueRows.insert({ id: 'new', title: 'made offline', rank: 5, deleted: false }).when('settled'),
            queueRows.insert({ id: 'gone', title: null, rank: null, deleted: true }).when('settled'),
        ])
        const shown = merged.toArray.filter((row) => !row.deleted).map((row) => `${row.id}:${row.title}:${row.rank}`)
        expect(shown.sort()).toEqual(['new:made offline:5', 'r1:local:1'])
        // The base collection, which every screen reads today, shows nothing of the queue.
        expect(base.collection.get('r1')?.title).toBe('server')
        expect(base.collection.has('new')).toBe(false)
        expect(base.collection.has('gone')).toBe(true)
    })
})

describe('option: keep persisting for a short wait, then hand over to the overlay', () => {
    it('WORKS, but "settled" then means "the server answered, or the limit passed"', async () => {
        vi.useFakeTimers()
        const overlays: Transaction[] = []
        const answer = deferred()
        const handler: Handler = ({ transaction }) =>
            Promise.race([
                answer.promise,
                new Promise<void>((resolve) => {
                    setTimeout(() => {
                        overlays.push(showOverlay(stored(transaction.mutations), { of: transaction }))
                        resolve()
                    }, 2000)
                }),
            ])
        const a = probeCollection('a', { handler })
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        a.sync([item('r2')])
        await vi.advanceTimersByTimeAsync(1999)
        expect(a.collection.has('r2')).toBe(false)
        await vi.advanceTimersByTimeAsync(1)
        await transaction.when('settled')
        expect(transaction.state).toBe('completed')
        expect(a.collection.has('r2')).toBe(true)
        expect(distinct(seen)).toEqual(['insert:server', 'update:local'])
        expect(overlays.map((overlay) => overlay.state)).toEqual(['pending'])
    })
})

describe('option: keep persisting while offline, and release at the reconnect', () => {
    it('FAILS when the release only settles the transaction: the old value shows until the replay is answered', async () => {
        const offline = deferred()
        const a = probeCollection('a', { handler: () => offline.promise })
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        offline.resolve()
        await transaction.when('settled')
        a.sync([item('r1', 'server'), item('r2')])
        expect(distinct(seen)).toEqual(['insert:server', 'update:local', 'update:server'])
    })

    it('WORKS only with the overlay; a snapshot that is written in the tick of the release is still held until the settlement', async () => {
        const offline = deferred()
        const overlays: Transaction[] = []
        const handler: Handler = async ({ transaction }) => {
            await offline.promise
            overlays.push(showOverlay(stored(transaction.mutations), { of: transaction }))
        }
        const a = probeCollection('a', { handler })
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        // The reconnect.
        offline.resolve()
        expect(a.sync([item('r1', 'server'), item('r2')])).not.toBe(true)
        expect(a.collection.has('r2')).toBe(false)
        await transaction.when('settled')
        // It publishes at the settlement, under the overlay.
        expect(overlays.map((overlay) => overlay.state)).toEqual(['pending'])
        expect(a.collection.has('r2')).toBe(true)
        expect(a.sync([item('r3')])).toBe(true)
        expect(distinct(seen)).toEqual(['insert:server', 'update:local'])
    })
})

describe('option: a change in TanStack DB, so that a persisting transaction does not hold the sync', () => {
    it('WORKS in a probe with one method replaced; it is a patch of the library that its authors refused', async () => {
        const a = probeCollection('a')
        // The patch: `commitNextPendingTransactionBatch` and `onTransactionStateChange` ask `hasPersistingTransaction()`
        // (DB `collection/state.ts`). The garbage collection asks it too, and must keep its answer (not in this probe).
        a.collection._state.hasPersistingTransaction = () => false
        a.sync([item('r1', 'server', 1)])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        expect(transaction.state).toBe('persisting')
        expect(a.sync([item('r2'), { ...item('r1', 'server', 9), _version: 2 }])).toBe(true)
        expect(a.collection.has('r2')).toBe(true)
        expect(a.collection.get('r1')).toMatchObject({ title: 'local', rank: 1 })
        a.sync([{ ...item('r1', 'local', 9), _version: 3 }])
        a.waits[0]?.resolve()
        await transaction.when('settled')
        expect(a.collection.get('r1')).toMatchObject({ title: 'local', rank: 9, _version: 3 })
        expect(distinct(seen)).toEqual(['insert:server', 'update:local'])
    })
})

describe('option: accept the hold, with a limit after which the write rejects', () => {
    it('FAILS for the user: until the limit the collection gets no data; at the limit the change leaves the screen, and it comes back when the server applies the entry', async () => {
        vi.useFakeTimers()
        const answer = deferred()
        const handler: Handler = () =>
            Promise.race([
                answer.promise,
                new Promise<void>((_, reject) => {
                    setTimeout(() => reject(new Error('stalled')), 60_000)
                }),
            ])
        const a = probeCollection('a', { handler })
        a.sync([item('r1', 'server')])
        const seen = record(a.collection, 'r1')
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        const settled = expect(transaction.when('settled')).rejects.toThrow('stalled')
        a.sync([item('r2')])
        await vi.advanceTimersByTimeAsync(59_999)
        expect(a.collection.has('r2')).toBe(false)
        await vi.advanceTimersByTimeAsync(1)
        await settled
        expect(a.collection.has('r2')).toBe(true)
        // The entry is still in the queue. The server applies it later: the stream brings the row.
        a.sync([{ ...item('r1', 'local'), _version: 2 }])
        expect(distinct(seen)).toEqual(['insert:server', 'update:local', 'update:server', 'update:local'])
    })
})
