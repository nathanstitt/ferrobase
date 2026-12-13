// Edge cases of the queue that the group review of Tasks 11 to 14 found (its probes P1 to P6), and the tests of its
// fix round: the order after a socket close and after a restart, a discard while a retry fires, a sign-out after a
// close, the order of the stored refusal and `answered`, `sentUnder` of an entry that waits behind a held-back write,
// a failed settle, `stalled` and `rate_limited`, and the `markSent` guard. Fake sockets and fake timers: each frame and
// each wait is a step of the test.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { RECONNECT_DELAYS_MS } from '../src/connection.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import { LIMITS, READY_TIME, type FakeSocket } from './fake-socket.ts'
import { faulty } from './faulty-storage.ts'
import { closeConnections, insert, newEntry, online, opened, pending, SCOPE, stored, untilEntries, withKey, writeFrames } from './queue-kit.ts'

function refuse(socket: FakeSocket, frame: Record<string, unknown>, code: string): void {
    socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code, message: code } })
}

const keysOn = (socket: FakeSocket | undefined) => writeFrames(socket).map((frame) => frame.key)

/** The time after which the connection has made its next socket, from any back-off step. */
const RECONNECT_MS = Math.ceil(Math.max(...RECONNECT_DELAYS_MS) * 1.2) + 1

/** A connection with a queue on a ready socket, and two writes on the wire, w1 before w2. */
async function twoOnTheWire(inner = memoryQueue()) {
    const harness = opened(inner)
    await harness.faults.untilDone('load', 1)
    const socket = online(harness.sockets[0])
    await harness.faults.untilDone('setLimits', 1)
    const w1 = harness.link.write(insert('n1'))
    const w2 = harness.link.write(insert('n2'))
    const f1 = await socket.sentFrame(withKey(w1.key))
    const f2 = await socket.sentFrame(withKey(w2.key))
    return { ...harness, socket, w1, w2, f1, f2 }
}

beforeEach(() => {
    vi.useFakeTimers()
})

afterEach(() => {
    closeConnections()
    vi.useRealTimers()
})

describe('the order of a held-back write and a later write on the wire (overtaken rule, ruling of the group review)', () => {
    it('a socket close before the answer of the later write refuses the held-back write as overtaken; the later write goes out again alone', async () => {
        const { sockets, socket, queue, w1, w2, f1 } = await twoOnTheWire()
        refuse(socket, f1, 'storage')
        socket.fireClose(1006)
        await expect(w1.answered).rejects.toMatchObject({ code: 'storage' })
        vi.advanceTimersByTime(RECONNECT_MS)
        const next = online(sockets[1])
        await next.sentFrame(withKey(w2.key))
        expect(keysOn(next)).toEqual([w2.key])
        expect((await queue.refused()).map((write) => [write.key, write.code])).toEqual([[w1.key, 'storage']])
    })

    it('after a restart, a held-back write that had a later write on the wire is refused as overtaken and is not sent', async () => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        refuse(first.socket, first.f1, 'storage')
        await first.faults.untilDone('markHeld', 1)
        first.faults.kill()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await socket.sentFrame(withKey(first.w2.key))
        expect(keysOn(socket)).toEqual([first.w2.key])
        expect((await second.queue.refused()).map((write) => [write.key, write.code])).toEqual([[first.w1.key, 'storage']])
    })

    it('a later write that the server refuses clears the mark: the held-back write goes out again, also after a restart', async () => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        refuse(first.socket, first.f1, 'storage')
        await first.faults.untilDone('markHeld', 1)
        refuse(first.socket, first.f2, 'rule_denied')
        await expect(first.w2.answered).rejects.toMatchObject({ code: 'rule_denied' })
        await first.faults.untilDone('markHeld', 2)
        vi.advanceTimersByTime(1000)
        await first.socket.sentFrame(withKey(first.w1.key), first.socket.sent.length - 1)
        expect(keysOn(first.socket)).toEqual([first.w1.key, first.w2.key, first.w1.key])
        first.faults.kill()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await socket.sentFrame(withKey(first.w1.key))
        expect((await second.queue.refused()).map((write) => write.key)).toEqual([first.w2.key])
    })
})

describe('the fixes of the group review of Tasks 11 to 14', () => {
    it('a discard while the retry of a held-back write fires: the frame does not go out again, and answered says discarded', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        const socket = online(h.sockets[0])
        await h.faults.untilDone('setLimits', 1)
        const w1 = h.link.write(insert('n1'))
        const f1 = await socket.sentFrame(withKey(w1.key))
        refuse(socket, f1, 'rate_limited')
        h.faults.held.add('settle')
        const discarding = h.queue.discard(w1.key)
        await h.faults.untilHeld('settle')
        vi.advanceTimersByTime(1000)
        h.faults.release()
        await discarding
        await expect(w1.answered).rejects.toMatchObject({ code: 'discarded' })
        // The positive control: a later write goes out, and w1 went out one time only.
        const w2 = h.link.write(insert('n2'))
        await socket.sentFrame(withKey(w2.key))
        expect(keysOn(socket)).toEqual([w1.key, w2.key])
    })

    it('a discard whose store step fails leaves the write in the queue, and it goes out again', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        const socket = online(h.sockets[0])
        await h.faults.untilDone('setLimits', 1)
        const w1 = h.link.write(insert('n1'))
        const f1 = await socket.sentFrame(withKey(w1.key))
        refuse(socket, f1, 'rate_limited')
        h.faults.failing.add('settle')
        await expect(h.queue.discard(w1.key)).rejects.toMatchObject({ code: 'queue_storage' })
        h.faults.failing.delete('settle')
        vi.advanceTimersByTime(1000)
        await socket.sentFrame(withKey(w1.key), socket.sent.length - 1)
        expect(keysOn(socket)).toEqual([w1.key, w1.key])
    })

    it('signOut after close deletes the store', async () => {
        const inner = memoryQueue()
        const h = opened(inner)
        await h.faults.untilDone('load', 1)
        const w1 = h.link.write(insert('n1'))
        await w1.stored
        h.connection.close()
        await h.connection.signOut()
        expect(h.faults.log).toContain('destroy')
        expect((await stored(inner)).entries).toEqual([])
    })

    it('signOut while the store opens deletes the store after the load, with no false report', async () => {
        // The open waits in a second fault tool below the one of `opened` (the connection opens its store at `connect`).
        const { storage: slow, faults: slowFaults } = faulty(memoryQueue())
        slowFaults.held.add('open')
        const h = opened(slow)
        await slowFaults.untilHeld('open')
        const signingOut = h.connection.signOut()
        slowFaults.held.delete('open')
        slowFaults.release()
        await signingOut
        expect(h.reports.map((error) => error.code)).toEqual([])
        expect(h.faults.log).toEqual(['open', 'load', 'markClear', 'destroy'])
    })

    it('an overtaken write: its refusal is stored before answered rejects, and before the later write leaves the store', async () => {
        const inner = memoryQueue()
        const { socket, faults, w1, f2 } = await twoOnTheWire(inner)
        const f1 = writeFrames(socket)[0] ?? {}
        refuse(socket, f1, 'storage')
        await faults.untilDone('markHeld', 1)
        const base = faults.log.length
        // The process dies at the second storage step after the `ok` of w2.
        faults.stopAt(2, 'before')
        socket.receive({ t: 'writeResult', id: f2.id, ok: true, seq: 5 })
        await expect(w1.answered).rejects.toMatchObject({ code: 'storage' })
        expect(faults.log.slice(base)).toEqual(['settle', 'settle'])
        const after = await stored(inner)
        expect(after.entries.map((entry) => entry.key)).not.toContain(w1.key)
        expect(after.refused.map((write) => write.key)).toEqual([w1.key])
        const next = opened(inner)
        await next.faults.untilDone('load', 1)
        const again = online(next.sockets[0])
        await next.faults.untilDone('setLimits', 1)
        // w2 is in the store still (its settle died): it goes out again; w1 does not.
        await again.sentFrame(isWriteFrame)
        expect(keysOn(again)).not.toContain(w1.key)
    })

    it('a write made while an earlier write is held back is stored with no sentUnder, and is not refused as unknown_outcome after the retention', async () => {
        const inner = memoryQueue()
        const h = opened(inner)
        await h.faults.untilDone('load', 1)
        const socket = online(h.sockets[0])
        await h.faults.untilDone('setLimits', 1)
        const w1 = h.link.write(insert('n1'))
        const f1 = await socket.sentFrame(withKey(w1.key))
        refuse(socket, f1, 'rate_limited')
        const w2 = h.link.write(insert('n2'))
        await w2.stored
        // No mark at an add; w1 was marked before its frame, w2 never.
        expect(h.watch.added.map((entry) => entry.sentUnder)).toEqual([null, null])
        expect(h.watch.marked.map((each) => [each.ns.length, each.sentUnder])).toEqual([[1, READY_TIME]])
        expect(keysOn(socket)).toEqual([w1.key])
        h.connection.close()
        await w2.answered.catch(() => undefined)
        const next = opened(inner)
        await next.faults.untilDone('load', 1)
        const later = online(next.sockets[0], READY_TIME + 7 * 86_400_000)
        await later.sentFrame(withKey(w2.key))
        await untilEntries(next.queue, 1)
        // w1 went on the wire under the first ready, so its key may be gone: unknown_outcome. w2 never went: it is sent.
        expect((await next.queue.refused()).map((write) => [write.key, write.code])).toEqual([[w1.key, 'unknown_outcome']])
    })

    it('a discard of a write whose add waits: stored settles before answered rejects', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        h.faults.held.add('add')
        const w1 = h.link.write(insert('n1'))
        await h.faults.untilHeld('add')
        const order: string[] = []
        w1.stored.then(
            () => order.push('stored'),
            () => order.push('stored-no')
        )
        w1.answered.then(
            () => order.push('answered'),
            () => order.push('answered-no')
        )
        const discarding = h.queue.discard(w1.key).catch(() => order.push('discard-err'))
        h.faults.held.delete('add')
        h.faults.release()
        await w1.answered.catch(() => undefined)
        await discarding
        expect(order).toEqual(['stored', 'answered-no'])
    })

    it('a settle that fails takes the entry out of the status, and whenIdle resolves', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        const socket = online(h.sockets[0])
        await h.faults.untilDone('setLimits', 1)
        const w1 = h.link.write(insert('n1'))
        const f1 = await socket.sentFrame(withKey(w1.key))
        h.faults.failing.add('settle')
        socket.receive({ t: 'writeResult', id: f1.id, ok: true, seq: 1 })
        socket.receive({ t: 'commit', seq: 1 })
        await w1.answered
        await h.untilReported('queue_storage')
        expect(h.queue.status().entries).toBe(0)
        await h.queue.whenIdle()
    })

    it('a rate_limited answer below the third does not clear a stalled that transient attempts set', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        const socket = online(h.sockets[0])
        await h.faults.untilDone('setLimits', 1)
        const w1 = h.link.write(insert('n1'))
        await socket.sentFrame(withKey(w1.key))
        for (let attempt = 1; attempt <= 3; attempt += 1) {
            const last = writeFrames(socket).at(-1) ?? {}
            refuse(socket, last, 'storage')
            if (attempt < 3) {
                const next = socket.sentFrame(withKey(w1.key), socket.sent.length)
                vi.advanceTimersByTime([1000, 2000][attempt - 1] ?? 0)
                await next
            }
        }
        expect(h.queue.status().stalled).toEqual({ key: w1.key, code: 'storage', attempts: 3 })
        const next = socket.sentFrame(withKey(w1.key), socket.sent.length)
        vi.advanceTimersByTime(5000)
        refuse(socket, await next, 'rate_limited')
        expect(h.queue.status().stalled).toEqual({ key: w1.key, code: 'storage', attempts: 3 })
    })

    it('while a markSent of the socket waits, a drain marks and sends nothing more', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        const w1 = h.link.write(insert('n1'))
        const w2 = h.link.write(insert('n2'))
        await w2.stored
        h.faults.held.add('markSent')
        const socket = online(h.sockets[0])
        // The order checks of both writes start in one pass; the first one that ends marks w1 alone, and the second one
        // ends (a drain runs) while that markSent waits.
        await h.faults.untilHeld('markSent')
        await h.watch.untilCalled('clearOlder', 2)
        expect(await pending(socket.sentFrame(withKey(w1.key)))).toBe(true)
        h.faults.held.delete('markSent')
        h.faults.release()
        await socket.sentFrame(withKey(w2.key))
        expect(keysOn(socket)).toEqual([w1.key, w2.key])
        // Each entry is marked one time: a drain during the wait would mark w1 again (its sentUnder is still null then).
        const marked = h.watch.marked.flatMap((each) => each.ns)
        expect(marked).toHaveLength(2)
        expect(new Set(marked).size).toBe(2)
    })
})

describe('the follow-up of the group review of Tasks 11 to 14', () => {
    it('a write that waits for the order check of a living owner past the key retention is not refused as unknown_outcome: it was never sent', async () => {
        const inner = memoryQueue()
        const living = await inner.open(SCOPE, 'living')
        const older = await living.add(newEntry('l1'))
        const first = opened(inner)
        await first.faults.untilDone('load', 1)
        const socket = online(first.sockets[0])
        await first.faults.untilDone('setLimits', 1)
        const w1 = first.link.write(insert('n1'))
        await w1.stored
        await first.watch.untilCalled('clearOlder', 1)
        expect(keysOn(socket)).toEqual([])
        // The socket closes; the next one is ready past the key retention of the first ready.
        socket.fireClose(1006)
        vi.advanceTimersByTime(RECONNECT_MS)
        const later = online(first.sockets[1], READY_TIME + 8 * 86_400_000)
        // The age check runs in the drain of the ready; a refusal would be in the store's chain before this read.
        expect(await first.queue.refused()).toEqual([])
        expect(first.queue.status().entries).toBe(1)
        // The positive control: when the living owner settles its older entry, the write goes out.
        await living.settle(older, null)
        await later.sentFrame(withKey(w1.key))
        living.close()
    })

    it('a resent later write does not go out on the next socket before the mark of the held-back write is stored', async () => {
        const { sockets, socket, faults, w1, w2, f1 } = await twoOnTheWire()
        faults.held.add('markHeld')
        refuse(socket, f1, 'storage')
        await faults.untilHeld('markHeld')
        socket.fireClose(1006)
        vi.advanceTimersByTime(RECONNECT_MS)
        const next = online(sockets[1])
        expect(await pending(next.sentFrame(withKey(w2.key)))).toBe(true)
        faults.held.delete('markHeld')
        faults.release()
        await next.sentFrame(withKey(w2.key))
        expect(keysOn(next)).toEqual([w2.key])
        await expect(w1.answered).rejects.toMatchObject({ code: 'storage' })
    })

    it.each([
        // The client saw the refusal and died before it stored the mark: it knows no more than with no answer seen (spec
        // section 7, "Limit; owner informed"): both writes go out again, w1 first.
        { name: 'before the mark is stored: both go out again (the limit of section 7)', mode: 'before' as const, sent: ['w1', 'w2'], refusedNames: [] },
        { name: 'after the mark is stored: the held-back write ends as overtaken, the later write goes out', mode: 'after' as const, sent: ['w2'], refusedNames: ['w1'] },
    ])('crash at the mark of a held-back write, $name', async ({ mode, sent, refusedNames }) => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        first.faults.stopAt(1, mode)
        refuse(first.socket, first.f1, 'storage')
        await (mode === 'before' ? first.watch.untilCalled('markHeld', 1) : first.faults.untilDone('markHeld', 1))
        const name = (key: unknown) => (key === first.w1.key ? 'w1' : key === first.w2.key ? 'w2' : String(key))
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await socket.sentFrame(withKey(first.w2.key))
        expect(keysOn(socket).map(name)).toEqual(sent)
        expect((await second.queue.refused()).map((write) => name(write.key))).toEqual(refusedNames)
    })
})

describe('the fixes of the group review of Tasks 15 and 16 (its probes R1 to R5)', () => {
    it('an entry whose frame waits for a token of the rate is not marked; a close and a ready past the key retention do not refuse it, and it goes out', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        // A bucket of floor(2 × 0.8) = 1 token, which the hello took: no write frame can leave on this socket now.
        const socket = online(h.sockets[0], READY_TIME, { ...LIMITS, ratePerSecond: 1, rateBurst: 2 })
        await h.faults.untilDone('setLimits', 1)
        const w1 = h.link.write(insert('n1'))
        await w1.stored
        await h.watch.untilCalled('clearOlder', 1)
        expect(await pending(socket.sentFrame(withKey(w1.key)))).toBe(true)
        expect(h.watch.marked).toEqual([])
        socket.fireClose(1006)
        vi.advanceTimersByTime(RECONNECT_MS)
        const next = online(h.sockets[1], READY_TIME + 8 * DAY)
        await next.sentFrame(withKey(w1.key))
        expect(await h.queue.refused()).toEqual([])
        // It is marked when its frame leaves, under the ready of that socket.
        expect(h.watch.marked.map((each) => each.sentUnder)).toEqual([READY_TIME + 8 * DAY])
    })

    it('a crash before the overtaken refusal of the held-back write is stored (after the ok of the later write): the restart does not send it', async () => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        refuse(first.socket, first.f1, 'storage')
        await first.faults.untilDone('markHeld', 1)
        first.faults.stopAt(1, 'before')
        first.socket.receive({ t: 'writeResult', id: first.f2.id, ok: true, seq: 5 })
        await first.watch.untilCalled('settle', 1)
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await socket.sentFrame(withKey(first.w2.key))
        expect(keysOn(socket)).not.toContain(first.w1.key)
        expect((await second.queue.refused()).map((write) => write.key)).toEqual([first.w1.key])
    })

    it('a crash after the mark of the held-back write is cleared (the later write was refused), before its frame: the restart sends it one time', async () => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        refuse(first.socket, first.f1, 'storage')
        await first.faults.untilDone('markHeld', 1)
        refuse(first.socket, first.f2, 'rule_denied')
        await first.faults.untilDone('markHeld', 2)
        first.faults.kill()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await socket.sentFrame(withKey(first.w1.key))
        expect(keysOn(socket)).toEqual([first.w1.key])
    })

    it('a close while the mark of a held-back write waits, then a new write on the next socket: no frame goes before the overtaken refusal is stored', async () => {
        const first = await twoOnTheWire()
        first.faults.held.add('markHeld')
        refuse(first.socket, first.f1, 'storage')
        await first.faults.untilHeld('markHeld')
        first.socket.fireClose(1006)
        vi.advanceTimersByTime(RECONNECT_MS)
        const next = online(first.sockets[1])
        // w3's add waits in the store's chain behind the held mark; w2 is stored and could go at once.
        const w3 = first.link.write(insert('n3'))
        expect(await pending(next.sentFrame(isWriteFrame))).toBe(true)
        first.faults.held.delete('markHeld')
        first.faults.release()
        await next.sentFrame(withKey(w3.key))
        expect(keysOn(next)).toEqual([first.w2.key, w3.key])
    })

    it('a failed mark of a held-back write ends it as overtaken at once, so a crash and a restart do not send it before the later write', async () => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        first.faults.failing.add('markHeld')
        refuse(first.socket, first.f1, 'storage')
        await first.untilReported('queue_storage')
        await expect(first.w1.answered).rejects.toMatchObject({ code: 'storage' })
        first.faults.kill()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await socket.sentFrame(withKey(first.w2.key))
        expect(keysOn(socket)).toEqual([first.w2.key])
        expect((await second.queue.refused()).map((write) => write.key)).toEqual([first.w1.key])
    })
})

const DAY = 86_400_000
const isWriteFrame = (frame: Record<string, unknown>) => frame.t === 'write'
