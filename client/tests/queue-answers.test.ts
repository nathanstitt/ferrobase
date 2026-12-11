// The server's answers to a write of the queue (sync 2c plan, Task 12): a refusal removes the entry and keeps a refused
// write for the app; a transient code keeps the entry; an entry whose key the server no longer keeps is not sent again;
// a frame above the limit of a new `ready` is refused. Fake sockets: each frame of the server is a step of the test.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { RATE_RETRY_MS, RECONNECT_DELAYS_MS, type RestoredWrite } from '../src/connection.ts'
import { memoryQueue } from '../src/memory-queue.ts'
import type { WriteQueue } from '../src/queue.ts'
import type { RefusedWrite } from '../src/queue-storage.ts'
import { type FakeSocket, LIMITS, READY_TIME } from './fake-socket.ts'
import { note } from './helpers.ts'
import {
    closeConnections,
    insert,
    isWrite,
    newEntry,
    type Opened,
    online,
    opened,
    pending,
    seed,
    stored,
    untilEntries,
    withKey,
    writeFrames,
} from './queue-kit.ts'

const RETENTION_MS = LIMITS.writeKeyRetentionSeconds * 1000
const MARGIN_MS = 3_600_000

/** Resolves with the next `count` refused writes that `onRefused` gives. */
function nextRefused(queue: WriteQueue, count = 1): Promise<RefusedWrite[]> {
    const got: RefusedWrite[] = []
    return new Promise((resolve) => {
        const stop = queue.onRefused((refused) => {
            got.push(refused)
            if (got.length === count) {
                stop()
                resolve(got)
            }
        })
    })
}

/** Resolves with the first restored write that the link announces. */
function firstRestored(harness: Opened): Promise<RestoredWrite> {
    const [listed] = harness.link.restored.list()
    if (listed !== undefined) return Promise.resolve(listed)
    return new Promise((resolve) => {
        const stop = harness.link.restored.subscribe((write) => {
            stop()
            resolve(write)
        })
    })
}

/** The socket closes, and the reconnect timer makes the next socket. */
function reconnect(socket: FakeSocket): void {
    socket.fireClose()
    vi.advanceTimersByTime(Math.ceil(Math.max(...RECONNECT_DELAYS_MS) * 1.2))
}

beforeEach(() => {
    vi.useFakeTimers()
})

afterEach(() => {
    closeConnections()
    vi.useRealTimers()
})

describe('the answers of the server to a queued write', () => {
    it.each(['rule_denied', 'invalid_row', 'hook_rejected', 'rejected', 'not_found', 'conflict', 'unknown_collection', 'key_reused'])(
        '%s is a refusal: the entry goes, the refused list has it, the promise rejects',
        async (code) => {
            const inner = memoryQueue()
            const harness = opened(inner)
            const { connection, queue, link, sockets, faults } = harness
            await faults.untilDone('load', 1)
            const socket = online(sockets[0])
            let heard = 0
            queue.onRefused(() => {
                heard += 1
            })
            const done = connection.write(insert('n1'))
            const frame = await socket.sentFrame(isWrite)
            const key = String(frame.key)
            socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code, message: `refused: ${code}` } })
            await expect(done).rejects.toMatchObject({ code, message: `refused: ${code}` })
            await faults.untilDone('settle', 1)
            await untilEntries(queue, 0)
            expect(heard).toBe(1)
            expect((await queue.refused()).map((each) => [each.key, each.code, each.message, each.ops])).toEqual([[key, code, `refused: ${code}`, insert('n1')]])
            reconnect(socket)
            const again = online(sockets[1])
            const second = link.write(insert('n2'))
            await again.sentFrame(withKey(second.key))
            expect(writeFrames(again).map((each) => each.key)).toEqual([second.key])
            faults.kill()
            const left = await stored(inner)
            expect(left.entries.map((each) => each.key)).toEqual([second.key])
            expect(left.refused.map((each) => [each.key, each.code])).toEqual([[key, code]])
        }
    )

    // The merge of 3a and 2c: a refusal of server code names its field and its reason (protocol 6). With the queue the
    // refusal does not come through the write's transaction, so the refused write keeps both for a form.
    it('a refusal with a field and a reason keeps them in the refused list and on the error', async () => {
        const inner = memoryQueue()
        const { connection, queue, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        const done = connection.write(insert('n1'))
        const frame = await socket.sentFrame(isWrite)
        const error = { code: 'rejected', message: 'A note needs a title', field: 'title', reason: 'title_required' }
        socket.receive({ t: 'writeResult', id: frame.id, ok: false, error })
        await expect(done).rejects.toMatchObject(error)
        await faults.untilDone('settle', 1)
        const [refused] = await queue.refused()
        expect(refused).toMatchObject({ key: String(frame.key), ...error })
        faults.kill()
        const left = await stored(inner)
        expect(left.refused.map((each) => [each.field, each.reason])).toEqual([['title', 'title_required']])
    })

    it('the entries after a refused entry are sent and decided on their own', async () => {
        const { connection, queue, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const results = [insert('n1'), insert('n2'), insert('n3')].map((ops) => connection.write(ops))
        const [first, second, third] = results
        first?.catch(() => undefined)
        third?.catch(() => undefined)
        await faults.untilDone('add', 3)
        const socket = online(sockets[0])
        await socket.sentFrame((frame) => isWrite(frame) && writeFrames(socket).length === 3)
        const frames = writeFrames(socket)
        const refusedTwo = nextRefused(queue, 2)
        socket.receive({ t: 'writeResult', id: frames[0]?.id, ok: false, error: { code: 'conflict', message: 'c' } })
        socket.receive({ t: 'writeResult', id: frames[1]?.id, ok: true, seq: 1 })
        socket.receive({ t: 'writeResult', id: frames[2]?.id, ok: false, error: { code: 'not_found', message: 'n' } })
        socket.receive({ t: 'commit', seq: 1 })
        await second
        await expect(first).rejects.toMatchObject({ code: 'conflict' })
        await expect(third).rejects.toMatchObject({ code: 'not_found' })
        await refusedTwo
        expect((await queue.refused()).map((each) => [each.key, each.code])).toEqual([
            [frames[0]?.key, 'conflict'],
            [frames[2]?.key, 'not_found'],
        ])
    })

    it('a refusal of a loaded entry is in refused() though no code holds its promise', async () => {
        const unhandled: unknown[] = []
        const listener = (reason: unknown) => unhandled.push(reason)
        process.on('unhandledRejection', listener)
        try {
            const inner = memoryQueue()
            const entry = newEntry('n1')
            await seed(inner, 'dead', [entry])
            const { queue, sockets, faults } = opened(inner)
            await faults.untilDone('load', 1)
            const socket = online(sockets[0])
            const frame = await socket.sentFrame(withKey(entry.key))
            const refused = nextRefused(queue)
            socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code: 'not_found', message: 'gone' } })
            await refused
            expect((await queue.refused()).map((each) => [each.key, each.code])).toEqual([[entry.key, 'not_found']])
            await queue.whenIdle()
            vi.useRealTimers()
            // A macrotask: Node reports an unhandled rejection after the microtasks of the turn.
            await new Promise<void>((done) => setImmediate(done))
            expect(unhandled).toEqual([])
        } finally {
            process.off('unhandledRejection', listener)
        }
    })

    it('an entry that was sent and whose key is past the retention is not sent and ends as unknown_outcome', async () => {
        const inner = memoryQueue()
        const entry = newEntry('n1', { sentUnder: 1000 })
        await seed(inner, 'dead', [entry])
        const { queue, link, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const refused = nextRefused(queue)
        const socket = online(sockets[0], 1000 + RETENTION_MS - MARGIN_MS)
        expect((await refused).map((each) => [each.key, each.code])).toEqual([[entry.key, 'unknown_outcome']])
        const second = link.write(insert('n2'))
        await socket.sentFrame(withKey(second.key))
        expect(writeFrames(socket).map((each) => each.key)).toEqual([second.key])
        expect((await queue.refused())[0]?.message).toBe('The server no longer keeps the key of this write; the write was sent before and may or may not be stored')
    })

    it('an entry one millisecond below the limit is sent', async () => {
        const inner = memoryQueue()
        const entry = newEntry('n1', { sentUnder: 1000 })
        await seed(inner, 'dead', [entry])
        const { queue, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const socket = online(sockets[0], 1000 + RETENTION_MS - MARGIN_MS - 1)
        await socket.sentFrame(withKey(entry.key))
        expect(await queue.refused()).toEqual([])
    })

    it('an entry that was never sent is sent at any age', async () => {
        const inner = memoryQueue()
        const entry = newEntry('n1', { sentUnder: null, createdAt: 0 })
        await seed(inner, 'dead', [entry])
        const { sockets, faults, watch } = opened(inner)
        await faults.untilDone('load', 1)
        const time = READY_TIME + 10 * 365 * 86_400_000
        const socket = online(sockets[0], time)
        await socket.sentFrame(withKey(entry.key))
        expect(watch.marked).toEqual([{ ns: [1], sentUnder: time }])
    })

    it('the age rule reads the retention of the current ready', async () => {
        const inner = memoryQueue()
        const old = newEntry('n1', { sentUnder: 1000 })
        const younger = newEntry('n2', { sentUnder: 1001 })
        await seed(inner, 'dead', [old, younger])
        const { queue, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const refused = nextRefused(queue)
        // The limit of `old` is 1000 + 82 800 000 (one day less the margin); `younger` is one millisecond below its limit.
        const socket = online(sockets[0], 1000 + 82_800_000, { ...LIMITS, writeKeyRetentionSeconds: 86_400 })
        expect((await refused).map((each) => [each.key, each.code])).toEqual([[old.key, 'unknown_outcome']])
        await socket.sentFrame(withKey(younger.key))
        expect(writeFrames(socket).map((each) => each.key)).toEqual([younger.key])
    })

    it('an entry that is larger than the frame limit of the new ready is refused with frame_too_large', async () => {
        const inner = memoryQueue()
        const large = newEntry('n1', { ops: JSON.stringify([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice', { title: 'x'.repeat(2000) }) }]) })
        await seed(inner, 'dead', [large])
        const { queue, link, sockets, faults } = opened(inner)
        await faults.untilDone('load', 1)
        const refused = nextRefused(queue)
        const socket = online(sockets[0], READY_TIME, { ...LIMITS, maxFrameBytes: 1000 })
        expect((await refused).map((each) => [each.key, each.code, each.message])).toEqual([
            [large.key, 'frame_too_large', 'The write is larger than the 1000 bytes that the server takes in one frame; it was not sent. Send less in one call.'],
        ])
        const small = link.write([{ op: 'delete', collection: 'notes/notes', id: 'x' }])
        await socket.sentFrame(withKey(small.key))
        expect(writeFrames(socket).map((each) => each.key)).toEqual([small.key])
    })

    it('a close 1009 refuses the first entry on the wire with frame_too_large and sends the others again', async () => {
        const { queue, link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        const first = link.write(insert('n1'))
        const second = link.write(insert('n2'))
        await socket.sentFrame(withKey(second.key))
        const refused = nextRefused(queue)
        reconnectWith1009(socket)
        expect((await refused).map((each) => [each.key, each.code])).toEqual([[first.key, 'frame_too_large']])
        await expect(first.answered).rejects.toMatchObject({ code: 'frame_too_large' })
        const again = online(sockets[1])
        await again.sentFrame(withKey(second.key))
        expect(writeFrames(again).map((each) => each.key)).toEqual([second.key])
    })

    it('an error frame with the id of a write is decided by the same rule', async () => {
        const { queue, link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        const write = link.write(insert('n1'))
        const frame = await socket.sentFrame(isWrite)
        const refused = nextRefused(queue)
        socket.receive({ t: 'error', code: 'invalid_message', message: 'bad frame', id: frame.id })
        expect((await refused).map((each) => [each.key, each.code, each.message])).toEqual([[write.key, 'invalid_message', 'bad frame']])
        await expect(write.answered).rejects.toMatchObject({ code: 'invalid_message' })
        await untilEntries(queue, 0)
    })

    it('a transient code does not refuse the entry', async () => {
        const { queue, link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        const write = link.write(insert('n1'))
        const frame = await socket.sentFrame(isWrite)
        socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code: 'storage', message: 'disk' } })
        const from = socket.sent.length
        vi.advanceTimersByTime(RATE_RETRY_MS - 1)
        expect(writeFrames(socket)).toHaveLength(1)
        vi.advanceTimersByTime(1)
        await socket.sentFrame(isWrite, from)
        expect(writeFrames(socket).map((each) => each.key)).toEqual([write.key, write.key])
        expect(queue.status().entries).toBe(1)
        expect(await queue.refused()).toEqual([])
        expect(await pending(write.answered)).toBe(true)
        expect(faults.log).not.toContain('settle')
    })

    it('the stored limits of a ready are the frame limit of the next start', async () => {
        const inner = memoryQueue()
        const first = opened(inner)
        await first.faults.untilDone('load', 1)
        online(first.sockets[0], READY_TIME, { ...LIMITS, maxFrameBytes: 5000 })
        await first.faults.untilDone('setLimits', 1)
        first.faults.kill()
        const second = opened(inner)
        const large = second.link.write([{ op: 'insert', collection: 'notes/notes', row: note('n1', 'alice', { title: 'x'.repeat(6000) }) }])
        await expect(large.stored).rejects.toMatchObject({ code: 'frame_too_large' })
        await second.link.write(insert('n2')).stored
    })

    it('dismiss removes a refused write for the next start too', async () => {
        const inner = memoryQueue()
        const first = opened(inner)
        await first.faults.untilDone('load', 1)
        const socket = online(first.sockets[0])
        const one = first.link.write(insert('n1'))
        const two = first.link.write(insert('n2'))
        await socket.sentFrame(withKey(two.key))
        const refused = nextRefused(first.queue, 2)
        for (const frame of writeFrames(socket)) socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code: 'conflict', message: 'c' } })
        await refused
        expect((await first.queue.refused()).map((each) => each.key)).toEqual([one.key, two.key])
        await first.queue.dismiss(one.key)
        expect((await first.queue.refused()).map((each) => each.key)).toEqual([two.key])
        first.faults.kill()
        const second = opened(inner)
        expect((await second.queue.refused()).map((each) => each.key)).toEqual([two.key])
    })

    it('a refusal rejects answered and leaves stored resolved', async () => {
        const { link, sockets, faults } = opened(memoryQueue())
        await faults.untilDone('load', 1)
        const socket = online(sockets[0])
        const write = link.write(insert('n1'))
        await write.stored
        const frame = await socket.sentFrame(isWrite)
        socket.receive({ t: 'writeResult', id: frame.id, ok: false, error: { code: 'not_found', message: 'gone' } })
        await expect(write.answered).rejects.toMatchObject({ code: 'not_found' })
        await write.stored
    })

    it('an entry past the retention rejects the settled promise of its restored write', async () => {
        const inner = memoryQueue()
        const entry = newEntry('n1', { sentUnder: 1000 })
        await seed(inner, 'dead', [entry])
        const harness = opened(inner)
        const restored = await firstRestored(harness)
        expect(restored.key).toBe(entry.key)
        online(harness.sockets[0], 1000 + RETENTION_MS - MARGIN_MS)
        await expect(restored.settled).rejects.toMatchObject({ code: 'unknown_outcome' })
        expect(harness.link.restored.list()).toEqual([])
    })
})

/** The server closes the socket with 1009 (a frame over its limit). */
function reconnectWith1009(socket: FakeSocket): void {
    socket.fireClose(1009)
    vi.advanceTimersByTime(Math.ceil(Math.max(...RECONNECT_DELAYS_MS) * 1.2))
}
