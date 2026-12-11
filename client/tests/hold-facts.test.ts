// The facts of the hold (facts file, S1.0; 2c spec section 5, fact 11), with TanStack DB alone: a transaction in the
// state `persisting` holds back every committed sync transaction of each collection that it changes, from `commit()`
// to its settlement (DB `collection/state.ts`, `hasPersistingTransaction` and `commitNextPendingTransactionBatch`). A
// transaction that is `pending` holds nothing. The queue of 2c must therefore keep no transaction in `persisting`
// while an entry waits for its answer.
//
// No server and no adapter: the test drives the sync of each collection by hand (tests/overlay-kit.ts). No test waits
// on time.

import { createLiveQueryCollection, createTransaction, eq } from '@tanstack/db'
import { describe, expect, it } from 'vitest'
import { deferred, item, type Probe, probeCollection } from './overlay-kit.ts'

/** The committed sync transactions that the collection holds back. */
const held = (probe: Probe) => probe.collection._state.pendingSyncedTransactions.filter((transaction) => transaction.committed).length

describe('facts: a persisting transaction and the sync of its collections (TanStack DB alone)', () => {
    it('H1 holds a sync transaction of another row and of the same row, from commit() to the settlement; a resolve releases it', async () => {
        const a = probeCollection('a')
        expect(a.sync([item('r1')])).toBe(true)
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        expect(transaction.state).toBe('persisting')
        const receipt = a.sync([item('r2')])
        expect(receipt).not.toBe(true)
        expect(a.collection.has('r2')).toBe(false)
        expect(held(a)).toBe(1)
        a.sync([item('r1', 'server')])
        expect(a.collection.base.get('r1')?.title).toBe('r1')
        expect(held(a)).toBe(2)
        a.waits[0]?.resolve()
        await transaction.when('settled')
        await receipt
        expect(a.collection.has('r2')).toBe(true)
        expect(a.collection.get('r1')?.title).toBe('server')
        expect(held(a)).toBe(0)
    })

    it('H2 a reject releases it too', async () => {
        const a = probeCollection('a')
        a.sync([item('r1')])
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        a.sync([item('r2')])
        expect(a.collection.has('r2')).toBe(false)
        a.waits[0]?.reject(new Error('refused'))
        await expect(transaction.when('settled')).rejects.toThrow('refused')
        expect(transaction.state).toBe('failed')
        expect(a.collection.has('r2')).toBe(true)
        expect(a.collection.get('r1')?.title).toBe('r1')
    })

    it('H3 a transaction that is pending (not committed) holds nothing: the sync applies under it', () => {
        const a = probeCollection('a')
        a.sync([item('r1')])
        const transaction = createTransaction({ autoCommit: false, mutationFn: () => Promise.resolve() })
        transaction.mutate(() =>
            a.collection.update('r1', (row) => {
                row.title = 'local'
            })
        )
        expect(transaction.state).toBe('pending')
        expect(a.sync([item('r2'), item('r1', 'server')])).toBe(true)
        expect(a.collection.has('r2')).toBe(true)
        expect(a.collection.base.get('r1')?.title).toBe('server')
        expect(a.collection.get('r1')?.title).toBe('local')
        transaction.rollback()
        expect(a.collection.get('r1')?.title).toBe('server')
    })

    it('H4 each collection that the transaction changes is held; another collection is not', async () => {
        const a = probeCollection('a')
        const b = probeCollection('b')
        const c = probeCollection('c')
        a.sync([item('a1')])
        b.sync([item('b1')])
        const gate = deferred()
        const transaction = createTransaction({ mutationFn: () => gate.promise })
        transaction.mutate(() => {
            a.collection.update('a1', (row) => {
                row.title = 'local'
            })
            b.collection.insert(item('b2'))
        })
        expect(transaction.state).toBe('persisting')
        a.sync([item('a9')])
        b.sync([item('b9')])
        expect(c.sync([item('c9')])).toBe(true)
        expect(a.collection.has('a9')).toBe(false)
        expect(b.collection.has('b9')).toBe(false)
        expect(c.collection.has('c9')).toBe(true)
        gate.resolve()
        await transaction.when('settled')
        expect(a.collection.has('a9')).toBe(true)
        expect(b.collection.has('b9')).toBe(true)
    })

    it('H5 a truncate goes through, with the sync transactions that waited before it', () => {
        const a = probeCollection('a')
        a.sync([item('r1')])
        const transaction = a.collection.update('r1', (row) => {
            row.title = 'local'
        })
        a.sync([item('r2')])
        expect(a.collection.has('r2')).toBe(false)
        a.truncate([item('r1', 'server'), item('r3')])
        expect(a.collection.has('r3')).toBe(true)
        expect(held(a)).toBe(0)
        expect(transaction.state).toBe('persisting')
        expect(a.collection.get('r1')?.title).toBe('local')
    })

    it('H6 a live query with a join shows the rows of the free collection and not the held rows', async () => {
        const notes = probeCollection('notes')
        const authors = probeCollection('authors')
        notes.sync([{ ...item('n1'), owner: 'u1' }])
        authors.sync([item('u1', 'Ann')])
        const joined = createLiveQueryCollection({
            startSync: true,
            query: (q) =>
                q
                    .from({ note: notes.collection })
                    .join({ author: authors.collection }, ({ note, author }) => eq(note.owner, author.id), 'inner')
                    .select(({ note, author }) => ({ id: note.id, title: note.title, author: author.title })),
        })
        await joined.preload()
        expect(joined.toArray.map((row) => `${row.id}:${row.author}`)).toEqual(['n1:Ann'])
        const transaction = notes.collection.update('n1', (row) => {
            row.title = 'local'
        })
        // The server: a new note n2 of a new author u2, and a new name for u1.
        notes.sync([{ ...item('n2'), owner: 'u2' }])
        authors.sync([item('u2', 'Bob'), item('u1', 'Anna')])
        // The authors are free: the join shows the new name. The notes are held: n2 does not show.
        expect(joined.toArray.map((row) => `${row.id}:${row.title}:${row.author}`)).toEqual(['n1:local:Anna'])
        notes.waits[0]?.resolve()
        await transaction.when('settled')
        expect(joined.toArray.map((row) => `${row.id}:${row.author}`).sort()).toEqual(['n1:Anna', 'n2:Bob'])
    })

    it('H7 a second persisting transaction keeps the hold after the first one settles', async () => {
        const a = probeCollection('a')
        a.sync([item('r1'), item('r2')])
        const first = a.collection.update('r1', (row) => {
            row.title = 'one'
        })
        const second = a.collection.update('r2', (row) => {
            row.title = 'two'
        })
        a.sync([item('r3')])
        a.waits[0]?.resolve()
        await first.when('settled')
        expect(a.collection.has('r3')).toBe(false)
        a.waits[1]?.resolve()
        await second.when('settled')
        expect(a.collection.has('r3')).toBe(true)
    })
})
