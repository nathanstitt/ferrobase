// The probes of the re-review of the Group 4 fixes (R1 to R5, N1 to N3), kept as tests. Each asserts the correct
// behaviour of the queue at a close, a crash or a failed store step while a mark is stored. Fake sockets and the memory
// storage with faults: each step is an event.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { RECONNECT_DELAYS_MS } from '../src/connection.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import { type FakeSocket, LIMITS, READY_TIME } from './fake-socket.ts'
import { closeConnections, insert, online, opened, withKey, writeFrames } from './queue-kit.ts'

const RECONNECT_MS = Math.ceil(Math.max(...RECONNECT_DELAYS_MS) * 1.2) + 1
const DAY = 86_400_000
const keysOn = (socket: FakeSocket | undefined) => writeFrames(socket).map((frame) => frame.key)
function refuse(socket: FakeSocket, frame: Record<string, unknown>, code: string): void {
    socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code, message: code } })
}
const turns = async (n = 30) => {
    for (let i = 0; i < n; i += 1) await Promise.resolve()
}

async function twoOnTheWire(inner = memoryQueue()) {
    const h = opened(inner)
    await h.faults.untilDone('load', 1)
    const socket = online(h.sockets[0])
    await h.faults.untilDone('setLimits', 1)
    const w1 = h.link.write(insert('n1'))
    const w2 = h.link.write(insert('n2'))
    const f1 = await socket.sentFrame(withKey(w1.key))
    const f2 = await socket.sentFrame(withKey(w2.key))
    return { ...h, socket, w1, w2, f1, f2 }
}

beforeEach(() => {
    vi.useFakeTimers()
})
afterEach(() => {
    closeConnections()
    vi.useRealTimers()
})

describe('the re-review of the Group 4 fixes', () => {
    it('R1 frame waits for a token, socket closes, next ready past retention: no mark, not unknown_outcome, sent on the next socket', async () => {
        const inner = memoryQueue()
        const h = opened(inner)
        await h.faults.untilDone('load', 1)
        const socket = online(h.sockets[0], READY_TIME, { ...LIMITS, ratePerSecond: 1, rateBurst: 2 })
        await h.faults.untilDone('setLimits', 1)
        const w1 = h.link.write(insert('n1'))
        await w1.stored
        await turns()
        const markedNs = h.watch.marked.flatMap((m) => m.ns)
        const sentBefore = keysOn(socket)
        socket.fireClose(1006)
        vi.advanceTimersByTime(RECONNECT_MS)
        const next = online(h.sockets[1], READY_TIME + 8 * DAY)
        await next.sentFrame(withKey(w1.key))
        const refused = (await h.queue.refused()).map((r) => r.code)
        expect({ markedNs: markedNs.length, sentBefore, refused }).toEqual({ markedNs: 0, sentBefore: [], refused: [] })
        expect(h.watch.marked.map((m) => m.sentUnder)).toEqual([READY_TIME + 8 * DAY])
    })

    it('R2 crash before the overtaken refusal of w1 is stored (after w2 ok): restart does not send w1', async () => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        refuse(first.socket, first.f1, 'storage')
        await first.faults.untilDone('markHeld', 1)
        first.faults.stopAt(1, 'before')
        first.socket.receive({ t: 'writeResult', id: first.f2.id, ok: true, seq: 5 })
        await turns()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await turns()
        await socket.sentFrame(withKey(first.w2.key))
        expect(keysOn(socket)).not.toContain(first.w1.key)
        expect((await second.queue.refused()).map((r) => r.key)).toEqual([first.w1.key])
    })

    it('R3 crash after markHeld(null) of w1 is stored but before w1 frame (w2 refused): restart sends w1 once', async () => {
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

    it('R4 close while markHeld waits, then a NEW write w3 on the next socket: w3 frame not before the overtaken refusal of w1 is stored', async () => {
        const first = await twoOnTheWire()
        first.faults.held.add('markHeld')
        refuse(first.socket, first.f1, 'storage')
        await first.faults.untilHeld('markHeld')
        first.socket.fireClose(1006)
        vi.advanceTimersByTime(RECONNECT_MS)
        const next = online(first.sockets[1])
        const w3 = first.link.write(insert('n3'))
        await turns()
        const early = keysOn(next)
        first.faults.held.delete('markHeld')
        first.faults.release()
        await next.sentFrame(withKey(w3.key))
        expect(early).toEqual([])
        expect(keysOn(next)).toEqual([first.w2.key, w3.key])
    })

    // The known limit of spec section 7 (correction 28): the mark of w1 cannot be stored, and the process stops before
    // the refusal of w1 as overtaken is stored. The restart finds w1 with no mark and sends it before w2. The error of the
    // store was reported (`queue_storage`). R5b is the same input where the refusal was stored: w1 does not go out.
    it('R5 markHeld fails and the process stops before the overtaken refusal of w1 is stored: the restart sends w1, then w2 (the limit of correction 28)', async () => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        first.faults.failing.add('markHeld')
        refuse(first.socket, first.f1, 'storage')
        await first.untilReported('queue_storage')
        first.faults.kill()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await socket.sentFrame(withKey(first.w2.key))
        expect(keysOn(socket)).toEqual([first.w1.key, first.w2.key])
    })

    it('R5b markHeld fails, its overtaken refusal is stored, crash, restart: w1 does not go out', async () => {
        const inner = memoryQueue()
        const first = await twoOnTheWire(inner)
        first.faults.failing.add('markHeld')
        refuse(first.socket, first.f1, 'storage')
        await first.untilReported('queue_storage')
        await first.faults.untilDone('settle', 1)
        await turns()
        first.faults.kill()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        const socket = online(second.sockets[0])
        await socket.sentFrame(withKey(first.w2.key))
        await turns(100)
        expect(keysOn(socket)).toEqual([first.w2.key])
        expect((await second.queue.refused()).map((r) => r.key)).toEqual([first.w1.key])
        await expect(first.w1.answered).rejects.toMatchObject({ code: 'storage' })
    })

    it('N1 a write withheld by a discard while an earlier mark is stored: the later write does not go out, and the withheld one gets no mark', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        const w0 = h.link.write(insert('n0'))
        const w1 = h.link.write(insert('n1'))
        const w2 = h.link.write(insert('n2'))
        await w2.stored
        h.faults.held.add('markSent')
        const socket = online(h.sockets[0])
        await h.faults.untilHeld('markSent')
        h.faults.held.add('settle')
        const discarding = h.queue.discard(w1.key).catch((error: { code: string }) => error.code)
        await turns()
        h.faults.held.delete('markSent')
        h.faults.release()
        await socket.sentFrame(withKey(w0.key))
        await turns(200)
        const early = keysOn(socket)
        const marks = h.watch.marked.map((m) => m.ns.length)
        h.faults.failing.add('settle')
        h.faults.held.delete('settle')
        h.faults.release()
        const code = await discarding
        await turns(200)
        expect({ early, marks, code, all: keysOn(socket) }).toEqual({ early: [w0.key], marks: [1], code: 'queue_storage', all: [w0.key, w1.key, w2.key] })
    })

    it('N2 socket closes during a mark, the next socket is ready before the mark ends: the write goes out once', async () => {
        const h = opened(memoryQueue())
        await h.faults.untilDone('load', 1)
        const first = online(h.sockets[0])
        await h.faults.untilDone('setLimits', 1)
        h.faults.held.add('markSent')
        const w1 = h.link.write(insert('n1'))
        await h.faults.untilHeld('markSent')
        first.fireClose(1006)
        vi.advanceTimersByTime(RECONNECT_MS)
        const next = online(h.sockets[1])
        await turns()
        h.faults.held.delete('markSent')
        h.faults.release()
        await next.sentFrame(withKey(w1.key))
        await turns(200)
        expect({ first: keysOn(first), next: keysOn(next) }).toEqual({ first: [], next: [w1.key] })
    })

    it('N3 socket closes during a mark, crash, restart past retention: the never-sent write is not unknown_outcome', async () => {
        const inner = memoryQueue()
        const h = opened(inner)
        await h.faults.untilDone('load', 1)
        const socket = online(h.sockets[0])
        await h.faults.untilDone('setLimits', 1)
        h.faults.held.add('markSent')
        const w1 = h.link.write(insert('n1'))
        await h.faults.untilHeld('markSent')
        socket.fireClose(1006)
        h.faults.held.delete('markSent')
        h.faults.release()
        await h.faults.untilDone('markSent', 1)
        await turns()
        const sent = keysOn(socket)
        h.faults.kill()
        const second = opened(inner)
        await second.faults.untilDone('load', 1)
        online(second.sockets[0], READY_TIME + 8 * DAY)
        await turns(200)
        const refused = (await second.queue.refused()).map((r) => r.code)
        expect({ sent, refused, next: keysOn(second.sockets[0]) }).toEqual({ sent: [], refused: [], next: [w1.key] })
    })
})
