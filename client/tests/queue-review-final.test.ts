// The probes of the final review of part 2c (F1 to F5), kept as tests: the order of the writes when the server holds a
// write back while the marks of a later batch are stored (spec section 7, the overtaken rule), a close or a sign-out
// during the load of the store, and a second `signOut` after a failed one. Fake sockets and the memory storage with
// faults: each step is an event. A test that hangs fails at vitest's time-out, and its message names the wait. F6: an
// owner that closes while the load of a new owner waits, in the memory and the SQLite storages.

import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, beforeEach, describe, expect, it, onTestFailed, vi } from 'vitest'
import type { Connection } from '../src/connection.ts'
import { RECONNECT_DELAYS_MS } from '../src/connection.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import { FerrobaseError } from '../src/protocol.ts'
import type { QueueStorage } from '../src/queue-storage.ts'
import { sqlQueue } from '../src/sqlite-queue.ts'
import type { FakeSocket } from './fake-socket.ts'
import { nodeSqliteDriver } from './node-sqlite-driver.ts'
import { closeConnections, insert, newEntry, online, opened, pending, SCOPE, seed, storedEntries, withKey, writeFrames } from './queue-kit.ts'

const RECONNECT_MS = Math.ceil(Math.max(...RECONNECT_DELAYS_MS) * 1.2) + 1
const keysOn = (socket: FakeSocket | undefined) => writeFrames(socket).map((frame) => frame.key)
const turns = async (n = 30) => {
    for (let i = 0; i < n; i += 1) await Promise.resolve()
}

let waitingAt = ''

/** Awaits `promise` as the wait `label`: a hang fails with that name. */
async function at<T>(label: string, promise: Promise<T>): Promise<T> {
    waitingAt = label
    const value = await promise
    waitingAt = ''
    return value
}

beforeEach(() => {
    waitingAt = ''
    onTestFailed(({ task }) => {
        const error = task.result?.errors?.[0]
        if (error !== undefined && waitingAt !== '') error.message = `${error.message} (the test waited at: ${waitingAt})`
    })
    vi.useFakeTimers()
})
const directories: string[] = []

afterEach(() => {
    closeConnections()
    vi.useRealTimers()
    for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})

function storageOf(kind: 'memory' | 'SQLite'): QueueStorage {
    if (kind === 'memory') return memoryQueue()
    const directory = mkdtempSync(join(tmpdir(), 'ferrobase-queue-'))
    directories.push(directory)
    return sqlQueue(nodeSqliteDriver(directory))
}

// w1 is on the wire; the batch of w2 waits for its `markSent`; the server holds w1 back. w2 is not on the wire yet, so
// the overtaken rule (spec section 7, correction 26) does not apply to w1: w2 must not go out before w1 goes out again.
// The batch ends when the mark of w2 is stored and then cleared again (its frame did not leave).
async function heldDuringMark(code: string) {
    const inner = memoryQueue()
    const h = opened(inner)
    await at('the load', h.faults.untilDone('load', 1))
    const first = online(h.sockets[0])
    await at('the limits', h.faults.untilDone('setLimits', 1))
    const w1 = h.link.write(insert('n1'))
    const f1 = await at('the frame of w1', first.sentFrame(withKey(w1.key)))
    await turns()
    h.faults.held.add('markSent')
    const w2 = h.link.write(insert('n2'))
    await at('the mark of w2', h.faults.untilHeld('markSent'))
    first.receive({ t: 'writeResult', id: f1.id, ok: false, error: { code, message: 'x' } })
    await turns()
    h.faults.held.delete('markSent')
    h.faults.release()
    // The mark of w1, the mark of w2, then the clear of the mark of w2 (`markSent(ns, null)`).
    await at('the clear of the mark of w2', h.faults.untilDone('markSent', 3))
    await turns()
    return { inner, h, first, w1, w2 }
}

function signOutOf(connection: Connection): Promise<string> {
    return connection.signOut().then(
        () => 'resolved',
        () => 'rejected'
    )
}

describe('the final review of part 2c', () => {
    it('F1 a write held back while the next batch is marked: the later write does not go on the wire before it', async () => {
        const { first, w1 } = await heldDuringMark('rate_limited')
        expect(keysOn(first)).toEqual([w1.key])
    })

    it('F2 then the socket closes: the next socket sends w1, then w2, and nothing is refused', async () => {
        const { h, first, w1, w2 } = await heldDuringMark('rate_limited')
        const onFirst = keysOn(first)
        first.fireClose(1006)
        vi.advanceTimersByTime(RECONNECT_MS)
        const next = online(h.sockets[1])
        await at('w1 on the next socket', next.sentFrame(withKey(w1.key)))
        await at('w2 on the next socket', next.sentFrame(withKey(w2.key)))
        const refused = (await h.queue.refused()).map((r) => r.key)
        expect({ onFirst, next: keysOn(next), refused }).toEqual({ onFirst: [w1.key], next: [w1.key, w2.key], refused: [] })
    })

    it('F3 then a crash (a transient code): the store has no mark of w1 and no `sentUnder` of w2, so a restart sends w1 first', async () => {
        const { inner, h, first, w1, w2 } = await heldDuringMark('storage')
        const onFirst = keysOn(first)
        h.faults.kill()
        const entries = await storedEntries(inner)
        const byKey = Object.fromEntries(entries.map((e) => [e.key, { sent: e.sentUnder !== null, heldFor: e.heldFor }]))
        expect({ onFirst, w1: byKey[w1.key], w2: byKey[w2.key] }).toEqual({
            onFirst: [w1.key],
            w1: { sent: true, heldFor: null },
            w2: { sent: false, heldFor: null },
        })
    })

    it('F6 the marks of a batch are stored while the refusal of an overtaken write is stored: the batch waits for that step', async () => {
        const h = opened(memoryQueue())
        await at('the load', h.faults.untilDone('load', 1))
        const first = online(h.sockets[0])
        await at('the limits', h.faults.untilDone('setLimits', 1))
        const w1 = h.link.write(insert('n1'))
        const w2 = h.link.write(insert('n2'))
        const f1 = await at('the frame of w1', first.sentFrame(withKey(w1.key)))
        const f2 = await at('the frame of w2', first.sentFrame(withKey(w2.key)))
        await turns()
        h.faults.held.add('markSent')
        const w3 = h.link.write(insert('n3'))
        await at('the mark of w3', h.faults.untilHeld('markSent'))
        // w1 is held back with w2 on the wire (its mark waits behind the mark of w3: the store runs one step at a time),
        // then w2 is applied: w1 ends as overtaken. The mark of w3 is stored while those steps wait.
        h.faults.held.add('markHeld')
        first.receive({ t: 'writeResult', id: f1.id, ok: false, error: { code: 'rate_limited', message: 'x' } })
        first.receive({ t: 'writeResult', id: f2.id, ok: true, seq: 1 })
        await turns()
        h.faults.held.delete('markSent')
        h.faults.release(1)
        await at('the mark of w1 after the mark of w3', h.faults.untilHeld('markHeld'))
        await turns(100)
        const during = keysOn(first)
        h.faults.held.delete('markHeld')
        h.faults.release()
        await at('w3 after the refusal of w1', first.sentFrame(withKey(w3.key)))
        expect({ during, refused: (await h.queue.refused()).map((r) => r.key) }).toEqual({ during: [w1.key, w2.key], refused: [w1.key] })
    })

    it.each(['close', 'signOut'] as const)('F4 %s while the load waits: no restored write is made or announced', async (how) => {
        const inner = memoryQueue()
        await seed(inner, 'dead', [newEntry('n0')])
        const h = opened(inner)
        const announced: string[] = []
        h.link.restored.subscribe((write) => announced.push(write.key))
        h.faults.held.add('load')
        await at('the load', h.faults.untilHeld('load'))
        const ended = how === 'close' ? (h.connection.close(), Promise.resolve()) : h.connection.signOut()
        h.faults.held.delete('load')
        h.faults.release()
        await at(`the end of ${how}`, ended)
        await turns(100)
        const listed = h.link.restored.list()
        const stuck = await Promise.all(listed.map((write) => pending(write.settled)))
        expect({ listed: listed.length, stuck, announced }).toEqual({ listed: 0, stuck: [], announced: [] })
    })

    it('F5 signOut, its destroy fails, the app calls signOut again: the second call deletes the store', async () => {
        const inner = memoryQueue()
        const h = opened(inner)
        await at('the load', h.faults.untilDone('load', 1))
        const w = h.link.write(insert('n1'))
        await at('the store of the write', w.stored)
        h.faults.failing.add('destroy')
        const first = await at('the first signOut', signOutOf(h.connection))
        h.faults.failing.delete('destroy')
        const second = await at('the second signOut', signOutOf(h.connection))
        // The owner dies, so that a new owner reads every entry of the scope.
        h.faults.kill()
        const left = (await storedEntries(inner)).length
        expect({ first, second, left }).toEqual({ first: 'rejected', second: 'resolved', left: 0 })
    })

    it('F5b signOut fails twice: the second call rejects too, and the store is still there', async () => {
        const inner = memoryQueue()
        const h = opened(inner)
        await at('the load', h.faults.untilDone('load', 1))
        const w = h.link.write(insert('n1'))
        await at('the store of the write', w.stored)
        h.faults.failing.add('destroy')
        const first = await at('the first signOut', signOutOf(h.connection))
        const second = await at('the second signOut', signOutOf(h.connection))
        h.faults.kill()
        const left = (await storedEntries(inner)).length
        expect({ first, second, left }).toEqual({ first: 'rejected', second: 'rejected', left: 1 })
    })

    it('F5c a failed signOut rejects with queue_storage and reports it, as other storage failures are', async () => {
        const h = opened(memoryQueue())
        await at('the load', h.faults.untilDone('load', 1))
        h.faults.failing.add('destroy')
        const code = await at(
            'the signOut',
            h.connection.signOut().then(
                () => 'resolved',
                (error: unknown) => (error instanceof FerrobaseError ? error.code : 'not a FerrobaseError')
            )
        )
        expect({ code, reported: h.reports.map((error) => error.code) }).toEqual({ code: 'queue_storage', reported: ['queue_storage'] })
    })

    // The store of the new owner is open and its load waits; then another owner closes. The storage gives that owner's
    // entries to the open store (onAdopted), and the load then reads them as the new owner's. Each entry counts once.
    it.each(['memory', 'SQLite'] as const)('F6 %s: an owner closes while the load of a new owner waits; its entries come one time', async (kind) => {
        const inner = storageOf(kind)
        const dying = await inner.open(SCOPE, 'dying')
        const e1 = newEntry('n1')
        const e2 = newEntry('n2')
        await dying.add(e1)
        await dying.add(e2)
        const h = opened(inner)
        h.faults.held.add('load')
        await at('the load', h.faults.untilHeld('load'))
        dying.close()
        // The hand-over of the close is done: an open of another scope runs after it (the SQL storage runs its operations
        // one after another; the memory storage hands over in the close itself).
        const probe = await at('the probe', inner.open({ server: 'https://probe.test', user: 'probe' }, 'probe'))
        probe.close()
        h.faults.held.delete('load')
        h.faults.release()
        await at('the end of the load', h.faults.untilDone('load', 1))
        await turns(100)
        const restored = h.link.restored.list().map((write) => write.key)
        expect({ entries: h.queue.status().entries, restored }).toEqual({ entries: 2, restored: [e1.key, e2.key] })
    })
})
