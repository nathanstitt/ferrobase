// Transient refusals of a queued write (sync 2c plan, Task 13): the entry stays and goes out again with its key after
// 1, 2, 5, 10, 30 and then 60 s; after 3 attempts the status says `stalled`; the app can discard it; an entry that a
// later entry overtook ends as a refusal. Fake sockets and fake timers: each frame and each wait is a step of the test.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { connect, RATE_RETRY_MS, RECONNECT_DELAYS_MS } from '../src/connection.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import { transientDelay, type WriteQueue } from '../src/queue.ts'
import { type FakeSocket, fakeSockets, fakeToken } from './fake-socket.ts'
import { note, testId } from './helpers.ts'
import {
    closeConnections,
    connections,
    handlers,
    insert,
    isWrite,
    online,
    opened,
    pending,
    stored,
    untilEntries,
    URL,
    USER,
    withKey,
    writeFrames,
} from './queue-kit.ts'

/** The failed `writeResult` of `frame` with `code`. */
function refuse(socket: FakeSocket, frame: Record<string, unknown>, code: string): void {
    socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code, message: `the server said ${code}` } })
}

/** The frames of `key` on `socket`. */
const framesOf = (socket: FakeSocket, key: string) => writeFrames(socket).filter((frame) => frame.key === key)

/** The next frame of `key` after the frames that `socket` sent so far. */
function nextFrameOf(socket: FakeSocket, key: string): Promise<Record<string, unknown>> {
    return socket.sentFrame(withKey(key), socket.sent.length)
}

/** Refuses the last frame of `key` with `code`, and waits the first transient delay until its next frame. */
async function refuseAndResend(socket: FakeSocket, key: string, code: string, delay: number): Promise<Record<string, unknown>> {
    const last = framesOf(socket, key).at(-1)
    if (last === undefined) throw new Error('no frame of the key')
    refuse(socket, last, code)
    const next = nextFrameOf(socket, key)
    advance(socket, delay)
    return next
}

const stalledOf = (queue: WriteQueue) => queue.status().stalled

/** A connection with a queue over `inner` on a ready socket, and its first write on the wire. */
async function oneOnTheWire(inner = memoryQueue()) {
    const harness = opened(inner)
    await harness.faults.untilDone('load', 1)
    const socket = online(harness.sockets[0])
    await harness.faults.untilDone('setLimits', 1)
    const write = harness.link.write(insert('n1'))
    const frame = await socket.sentFrame(withKey(write.key))
    return { ...harness, socket, write, frame }
}

/** Refuses the write of `key` with `code` `count` times, with its resends (the delay of each from its attempt number). */
async function refuseTimes(socket: FakeSocket, key: string, code: string, count: number): Promise<void> {
    for (let index = 0; index < count; index += 1) {
        // Each refusal answers one frame: the attempt number is the count of the frames of the key.
        await refuseAndResend(socket, key, code, transientDelay(framesOf(socket, key).length))
    }
}

/**
 * Advances the fake time by `ms`, with a `pong` of the server every 20 s: a wait of 30 s or 60 s is longer than the
 * client's keepalive (a `ping` after 25 s of silence, a close 10 s later), and a live server answers the `ping`.
 */
function advance(socket: FakeSocket, ms: number): void {
    let left = ms
    while (left > 0) {
        const step = Math.min(left, 20_000)
        vi.advanceTimersByTime(step)
        left -= step
        if (left > 0) socket.receive({ t: 'pong' })
    }
}

beforeEach(() => {
    vi.useFakeTimers()
})

afterEach(() => {
    closeConnections()
    vi.useRealTimers()
})

describe('a refusal of a queued write that a repeat does not cure', () => {
    it('server_error is a refusal: the write goes to the refused list with its code and is not sent again (a hook that throws throws again)', async () => {
        const { queue, socket, write, frame } = await oneOnTheWire()
        refuse(socket, frame, 'server_error')
        await expect(write.answered).rejects.toMatchObject({ code: 'server_error' })
        const refused = (await queue.refused()).map((each) => ({ key: each.key, code: each.code }))
        vi.advanceTimersByTime(60_000)
        expect({ refused, entries: queue.status().entries, frames: framesOf(socket, write.key).length }).toEqual({
            refused: [{ key: write.key, code: 'server_error' }],
            entries: 0,
            frames: 1,
        })
    })

    it('hook_timeout refuses a queued write (the hook limit counts CPU time, so a repeat gives the same answer)', async () => {
        const { queue, socket, write, frame } = await oneOnTheWire()
        const seen: string[] = []
        queue.onRefused((refused) => seen.push(`${refused.code}/${refused.reason}`))
        socket.receive({
            t: 'writeResult',
            id: frame.id,
            ok: false,
            error: { code: 'hook_timeout', message: 'the server could not do this write in time', reason: 'record' },
        })
        // Past the first transient wait (1 s): a transient answer would have sent the write again by now.
        vi.advanceTimersByTime(1000)
        expect(framesOf(socket, write.key)).toHaveLength(1)
        await expect(write.answered).rejects.toMatchObject({ code: 'hook_timeout', reason: 'record' })
        const refused = (await queue.refused()).map((each) => ({ key: each.key, code: each.code, reason: each.reason }))
        vi.advanceTimersByTime(60_000)
        expect({ refused, seen, entries: queue.status().entries, frames: framesOf(socket, write.key).length }).toEqual({
            refused: [{ key: write.key, code: 'hook_timeout', reason: 'record' }],
            seen: ['hook_timeout/record'],
            entries: 0,
            frames: 1,
        })
    })
})

describe('a transient refusal of a queued write', () => {
    // `write_conflict` (plan dav-4, Task 3e): a row that a guard read changed in each attempt of the server; the server
    // did not run the write and did not keep the answer with the key.
    it.each(['storage', 'server_busy', 'write_conflict'])('%s keeps the entry and sends it again with the same key', async (code) => {
        const { queue, socket, write, frame, faults } = await oneOnTheWire()
        refuse(socket, frame, code)
        expect(queue.status().entries).toBe(1)
        expect(await queue.refused()).toEqual([])
        expect(await pending(write.answered)).toBe(true)
        expect(faults.log).not.toContain('settle')
        const next = nextFrameOf(socket, write.key)
        vi.advanceTimersByTime(999)
        expect(framesOf(socket, write.key)).toHaveLength(1)
        vi.advanceTimersByTime(1)
        const again = await next
        expect(again.key).toBe(write.key)
        expect(JSON.stringify(again.ops)).toBe(JSON.stringify(frame.ops))
    })

    it('the waits are 1, 2, 5, 10, 30, 60 and 60 s', async () => {
        const { socket, write } = await oneOnTheWire()
        const delays = [1000, 2000, 5000, 10_000, 30_000, 60_000, 60_000]
        for (const [index, delay] of delays.entries()) {
            const last = framesOf(socket, write.key).at(-1)
            if (last === undefined) throw new Error('no frame')
            refuse(socket, last, 'storage')
            const next = nextFrameOf(socket, write.key)
            advance(socket, delay - 1)
            expect(framesOf(socket, write.key), `before the wait ${index + 1}`).toHaveLength(index + 1)
            advance(socket, 1)
            await next
            expect(framesOf(socket, write.key), `after the wait ${index + 1}`).toHaveLength(index + 2)
        }
    })

    it('the later entries wait behind an entry that waits', async () => {
        const { socket, write, frame, link } = await oneOnTheWire()
        refuse(socket, frame, 'storage')
        const later = link.write(insert('n2'))
        await later.stored
        expect(framesOf(socket, later.key)).toHaveLength(0)
        const again = await resendAfterFirstDelay(socket, write.key)
        expect(framesOf(socket, later.key)).toHaveLength(0)
        socket.receive({ t: 'writeResult', id: again.id, ok: true, seq: 1 })
        await socket.sentFrame(withKey(later.key))
        expect(writeFrames(socket).map((each) => each.key)).toEqual([write.key, write.key, later.key])
    })

    it('stalled is set at the third refusal with the key, the code and the count, and a subscriber is told', async () => {
        const { queue, socket, write } = await oneOnTheWire()
        const seen: unknown[] = []
        queue.subscribe(() => seen.push(queue.status().stalled))
        await refuseTimes(socket, write.key, 'storage', 2)
        expect(stalledOf(queue)).toBeNull()
        await refuseTimes(socket, write.key, 'storage', 1)
        refuse(socket, framesOf(socket, write.key).at(-1) ?? {}, 'storage')
        expect(stalledOf(queue)).toEqual({ key: write.key, code: 'storage', attempts: 4 })
        expect(seen).toEqual([
            { key: write.key, code: 'storage', attempts: 3 },
            { key: write.key, code: 'storage', attempts: 4 },
        ])
    })

    it('an ok clears stalled', async () => {
        const { queue, socket, write } = await oneOnTheWire()
        await refuseTimes(socket, write.key, 'storage', 3)
        expect(stalledOf(queue)?.attempts).toBe(3)
        socket.receive({ t: 'writeResult', id: framesOf(socket, write.key).at(-1)?.id, ok: true, seq: 1 })
        expect(stalledOf(queue)).toBeNull()
        socket.receive({ t: 'commit', seq: 1 })
        await write.answered
    })

    it('a refusal clears stalled', async () => {
        const { queue, socket, write } = await oneOnTheWire()
        await refuseTimes(socket, write.key, 'storage', 3)
        expect(stalledOf(queue)?.attempts).toBe(3)
        refuse(socket, framesOf(socket, write.key).at(-1) ?? {}, 'not_found')
        expect(stalledOf(queue)).toBeNull()
        await expect(write.answered).rejects.toMatchObject({ code: 'not_found' })
    })

    it('a close clears stalled and keeps the count', async () => {
        const { queue, socket, sockets, write } = await oneOnTheWire()
        await refuseTimes(socket, write.key, 'storage', 2)
        refuse(socket, framesOf(socket, write.key).at(-1) ?? {}, 'storage')
        expect(stalledOf(queue)?.attempts).toBe(3)
        socket.fireClose()
        expect(stalledOf(queue)).toBeNull()
        vi.advanceTimersByTime(Math.ceil(Math.max(...RECONNECT_DELAYS_MS) * 1.2))
        const again = online(sockets[1])
        // At once: the rule of 2a sends every entry in order at a `ready`.
        const frame = await again.sentFrame(withKey(write.key))
        refuse(again, frame, 'storage')
        expect(stalledOf(queue)).toEqual({ key: write.key, code: 'storage', attempts: 4 })
    })

    it('discard removes a stalled entry, its promise rejects with discarded, and the queue goes on', async () => {
        const inner = memoryQueue()
        const { queue, socket, write, link, faults } = await oneOnTheWire(inner)
        await refuseTimes(socket, write.key, 'storage', 2)
        refuse(socket, framesOf(socket, write.key).at(-1) ?? {}, 'storage')
        expect(stalledOf(queue)?.attempts).toBe(3)
        const later = link.write(insert('n2'))
        await later.stored
        expect(framesOf(socket, later.key)).toHaveLength(0)
        await queue.discard(write.key)
        await expect(write.answered).rejects.toMatchObject({ code: 'discarded' })
        expect(stalledOf(queue)).toBeNull()
        await socket.sentFrame(withKey(later.key))
        await untilEntries(queue, 1)
        faults.kill()
        expect((await stored(inner)).entries.map((each) => each.key)).toEqual([later.key])
    })

    it('discard of an entry on the wire rejects with discard_refused and the entry stays', async () => {
        const { queue, socket, write, frame } = await oneOnTheWire()
        await expect(queue.discard(write.key)).rejects.toMatchObject({ code: 'discard_refused' })
        expect(queue.status().entries).toBe(1)
        socket.receive({ t: 'writeResult', id: frame.id, ok: true, seq: 1 })
        socket.receive({ t: 'commit', seq: 1 })
        await write.answered
    })

    it('discard of an entry that waits for the socket removes it before it is ever sent', async () => {
        const { queue, link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const first = link.write(insert('n1'))
        const second = link.write(insert('n2'))
        await second.stored
        await queue.discard(first.key)
        await expect(first.answered).rejects.toMatchObject({ code: 'discarded' })
        const socket = online(sockets[0])
        await socket.sentFrame(withKey(second.key))
        expect(writeFrames(socket).map((each) => each.key)).toEqual([second.key])
    })

    it('rate_limited backs off 1, 2, 4, 8, 16, 30 and 30 s, and stalled shows from the third in a row', async () => {
        const { queue, socket, write } = await oneOnTheWire()
        const delays = [RATE_RETRY_MS, 2000, 4000, 8000, 16_000, 30_000, 30_000]
        for (const [index, delay] of delays.entries()) {
            refuse(socket, framesOf(socket, write.key).at(-1) ?? {}, 'rate_limited')
            const attempts = index + 1
            expect(stalledOf(queue), `after the answer ${attempts}`).toEqual(attempts >= 3 ? { key: write.key, code: 'rate_limited', attempts } : null)
            const next = nextFrameOf(socket, write.key)
            advance(socket, delay - 1)
            expect(framesOf(socket, write.key), `before the wait ${attempts}`).toHaveLength(attempts)
            advance(socket, 1)
            await next
        }
    })

    it('another answer resets the count of rate_limited answers', async () => {
        const { queue, socket, write } = await oneOnTheWire()
        await refuseAndResend(socket, write.key, 'rate_limited', 1000)
        await refuseAndResend(socket, write.key, 'rate_limited', 2000)
        // A transient code is another answer: the rate count starts again (the transient count is 1).
        await refuseAndResend(socket, write.key, 'storage', 1000)
        expect(stalledOf(queue)).toBeNull()
        // Again from 1 s: one wait of 1000 ms gives the next frame.
        await refuseAndResend(socket, write.key, 'rate_limited', 1000)
        await refuseAndResend(socket, write.key, 'rate_limited', 2000)
        expect(stalledOf(queue)).toBeNull()
        refuse(socket, framesOf(socket, write.key).at(-1) ?? {}, 'rate_limited')
        expect(stalledOf(queue)).toEqual({ key: write.key, code: 'rate_limited', attempts: 3 })
    })

    it.each(['storage', 'rate_limited'])('an entry that waits while a later entry is applied ends as a refusal with its code (%s)', async (code) => {
        const { queue, socket, write, frame, link } = await oneOnTheWire()
        const later = link.write(insert('n2'))
        const laterFrame = await socket.sentFrame(withKey(later.key))
        refuse(socket, frame, code)
        socket.receive({ t: 'writeResult', id: laterFrame.id, ok: true, seq: 1 })
        await expect(write.answered).rejects.toMatchObject({
            code,
            message: 'The server did not run this write, and a later write was applied first; this write was not stored',
        })
        await untilEntries(queue, 0)
        expect((await queue.refused()).map((each) => [each.key, each.code])).toEqual([[write.key, code]])
        const third = link.write(insert('n3'))
        const from = socket.sent.length
        await socket.sentFrame(withKey(third.key), from)
        advance(socket, 120_000)
        expect(writeFrames(socket).map((each) => each.key)).toEqual([write.key, later.key, third.key])
    })

    it('an entry that waits while a later entry is refused is sent again', async () => {
        const { socket, write, frame, link } = await oneOnTheWire()
        const later = link.write(insert('n2'))
        later.answered.catch(() => undefined)
        const laterFrame = await socket.sentFrame(withKey(later.key))
        refuse(socket, frame, 'storage')
        refuse(socket, laterFrame, 'not_found')
        const next = nextFrameOf(socket, write.key)
        vi.advanceTimersByTime(1000)
        expect((await next).key).toBe(write.key)
    })

    it('with no queue, storage rejects the write at once', async () => {
        const { sockets, factory } = fakeSockets()
        const connection = connect({ url: URL, auth: () => fakeToken(USER), webSocketFactory: factory })
        connections.push(connection)
        const socket = online(sockets[0])
        const done = connection.write(insert('n1'))
        const frame = await socket.sentFrame(isWrite)
        refuse(socket, frame, 'storage')
        await expect(done).rejects.toMatchObject({ code: 'storage' })
    })

    it('a subscription gets its frames while the first entry is stalled', async () => {
        const { connection, queue, socket, write } = await oneOnTheWire()
        const inserted: string[] = []
        let snapshots = 0
        connection.subscribe('notes/notes', { where: null }, {
            ...handlers,
            onSnapshot: () => {
                snapshots += 1
            },
            onInsert: (row) => inserted.push(String(row.id)),
        })
        const sub = await socket.sentFrame((frame) => frame.t === 'sub')
        socket.receive({ t: 'snapshot', sub: sub.id, rows: [], seq: 0 })
        expect(snapshots).toBe(1)
        await refuseTimes(socket, write.key, 'storage', 2)
        refuse(socket, framesOf(socket, write.key).at(-1) ?? {}, 'storage')
        expect(stalledOf(queue)?.attempts).toBe(3)
        socket.receive({ t: 'change', sub: sub.id, event: 'insert', row: note('b1', 'bob'), seq: 5 })
        socket.receive({ t: 'commit', seq: 5 })
        expect(inserted).toEqual([testId('b1')])
        expect(stalledOf(queue)?.attempts).toBe(3)
        expect(await pending(write.answered)).toBe(true)
    })

    it('discard rejects answered with discarded, and stored stays resolved', async () => {
        const { queue, socket, write } = await oneOnTheWire()
        await refuseTimes(socket, write.key, 'storage', 2)
        refuse(socket, framesOf(socket, write.key).at(-1) ?? {}, 'storage')
        await queue.discard(write.key)
        await expect(write.answered).rejects.toMatchObject({ code: 'discarded' })
        await write.stored
    })
})

/** The resend of `key` after the first transient delay (the refusal came before). */
function resendAfterFirstDelay(socket: FakeSocket, key: string): Promise<Record<string, unknown>> {
    const next = nextFrameOf(socket, key)
    vi.advanceTimersByTime(1000)
    return next
}
