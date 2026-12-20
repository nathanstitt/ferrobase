// The client's `channel()` (protocol 8, 2d spec sections 9.2, 9.3 and 21; plan 2d-2 Task 9, ruling AC). The first tests use
// a fake socket and fake timers: each frame, each close and each wait is made by the test, so no test sleeps. The last
// test runs two clients against the real server.
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { MAX_CHANNEL_MESSAGE_BYTES } from '../src/channel.ts'
import { type ChannelMessage, type Connection, connect, type FerrobaseError, RECONNECT_DELAYS_MS, RATE_RETRY_MS } from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, LIMITS, ready } from './fake-socket.ts'
import { connectAs, testId } from './helpers.ts'
import { startServer, type TestServer } from './server.ts'

/** What a publish settled with: resolved, or the code of its error. */
const settle = (publish: Promise<void>): Promise<string> =>
    publish.then(
        () => 'resolved',
        (error: FerrobaseError) => error.code
    )

type Frame = { t: string; id?: string; channel?: string; data?: unknown }

const framesOf = (socket: FakeSocket, t: string): Frame[] => (socket.frames() as Frame[]).filter((frame) => frame.t === t)

describe('channel() on a fake socket', () => {
    const connections: Connection[] = []
    let reports: FerrobaseError[] = []

    beforeEach(() => {
        vi.useFakeTimers()
        reports = []
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    function openReady() {
        const fakes = fakeSockets()
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            now: () => Date.now(),
            onProtocolError: (error) => reports.push(error),
        })
        connections.push(connection)
        const socket = (index: number): FakeSocket => {
            const found = fakes.sockets[index]
            if (!found) throw new Error(`no socket ${index}`)
            return found
        }
        socket(0).fireOpen()
        socket(0).receive(ready(0, 'a'.repeat(32), false, LIMITS))
        return { connection, socket, fakes }
    }

    /** What the handlers of a channel got, in order. */
    function recorder() {
        const events: (string | ChannelMessage)[] = []
        const closes: FerrobaseError[] = []
        const publishErrors: FerrobaseError[] = []
        return {
            events,
            closes,
            publishErrors,
            handlers: {
                onMessage: (message: ChannelMessage) => events.push(message),
                onGap: (dropped: number) => events.push(`gap ${dropped}`),
                onReady: () => events.push('ready'),
                onPublishError: (error: FerrobaseError) => publishErrors.push(error),
                onClose: (error: FerrobaseError) => closes.push(error),
            },
        }
    }

    it('messages_and_gaps_reach_the_handlers', () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        connection.channel('notes.feed', 'k1', seen.handlers)
        const [chsub] = framesOf(socket(0), 'chsub')
        expect(chsub).toMatchObject({ t: 'chsub', channel: 'notes.feed:k1' })
        const id = chsub?.id ?? ''
        socket(0).receive({ t: 'chready', id })
        socket(0).receive({ t: 'chmsg', id, data: { x: 1 }, from: 'u1', at: 5 })
        socket(0).receive({ t: 'chgap', id, dropped: 12 })
        socket(0).receive({ t: 'chmsg', id, data: null, from: null, at: 6 })
        expect(seen.events).toEqual(['ready', { data: { x: 1 }, from: 'u1', at: 5 }, 'gap 12', { data: null, from: null, at: 6 }])
        // A channel with no key sends the name alone.
        connection.channel('notes.feed', null, recorder().handlers)
        expect(framesOf(socket(0), 'chsub')[1]).toMatchObject({ channel: 'notes.feed' })
        expect(seen.closes).toEqual([])
    })

    it('a_reconnect_subscribes_again', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        const handle = connection.channel('notes.feed', 'k1', seen.handlers)
        const first = framesOf(socket(0), 'chsub')[0]?.id ?? ''
        socket(0).receive({ t: 'chready', id: first })
        socket(0).fireClose(1006)
        // While the socket is down the subscription is not live.
        expect(await settle(handle.publish('down'))).toBe('offline')
        await vi.advanceTimersByTimeAsync(Math.ceil((RECONNECT_DELAYS_MS[0] ?? 0) * 1.2) + 1)
        socket(1).fireOpen()
        socket(1).receive(ready(0, 'a'.repeat(32), true, LIMITS))
        const again = framesOf(socket(1), 'chsub')
        expect(again).toHaveLength(1)
        expect(again[0]).toMatchObject({ channel: 'notes.feed:k1' })
        const second = again[0]?.id ?? ''
        expect(second).not.toBe(first)
        // A late frame of the old id is nothing; the new id is the live one.
        socket(1).receive({ t: 'chmsg', id: first, data: 'old', from: null, at: 1 })
        socket(1).receive({ t: 'chready', id: second })
        socket(1).receive({ t: 'chmsg', id: second, data: 'new', from: null, at: 2 })
        expect(seen.events).toEqual(['ready', 'ready', { data: 'new', from: null, at: 2 }])
        expect(seen.closes).toEqual([])
    })

    it('chclosed_calls_on_close_once', () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        const handle = connection.channel('notes.feed', 'k1', seen.handlers)
        const id = framesOf(socket(0), 'chsub')[0]?.id ?? ''
        socket(0).receive({ t: 'chready', id })
        socket(0).receive({ t: 'chclosed', id, code: 'not_allowed', message: 'the user can no longer read the board' })
        socket(0).receive({ t: 'chclosed', id, code: 'not_found', message: 'again' })
        socket(0).receive({ t: 'chmsg', id, data: 1, from: null, at: 1 })
        expect(seen.closes.map((error) => error.code)).toEqual(['not_allowed'])
        expect(seen.events).toEqual(['ready'])
        // The handle ended: a publish is refused, and a close sends no `chunsub`.
        handle.close()
        expect(framesOf(socket(0), 'chunsub')).toEqual([])
        // A refused `chsub` ends a handle the same way, once.
        const refused = recorder()
        connection.channel('notes.missing', null, refused.handlers)
        const refusedId = framesOf(socket(0), 'chsub')[1]?.id ?? ''
        socket(0).receive({ t: 'error', id: refusedId, code: 'unknown_channel', message: 'no channel has the name' })
        socket(0).receive({ t: 'chready', id: refusedId })
        expect(refused.closes.map((error) => error.code)).toEqual(['unknown_channel'])
        expect(refused.events).toEqual([])
        expect(reports).toEqual([])
    })

    it('channel_changed_calls_on_close', async () => {
        const { connection, socket } = openReady()
        const live = recorder()
        const handle = connection.channel('notes.feed', 'k1', live.handlers)
        const waiting = recorder()
        connection.channel('notes.slow', null, waiting.handlers)
        const [first, second] = framesOf(socket(0), 'chsub').map((frame) => frame.id ?? '')
        socket(0).receive({ t: 'chready', id: first })
        // A swap ended the live subscription, and refused the one whose function rule still ran.
        socket(0).receive({ t: 'chclosed', id: first, code: 'channel_changed', message: 'the definition of the channel changed' })
        socket(0).receive({ t: 'error', id: second, code: 'channel_changed', message: 'the definition of the channel changed' })
        expect(live.closes.map((error) => error.code)).toEqual(['channel_changed'])
        expect(waiting.closes.map((error) => error.code)).toEqual(['channel_changed'])
        expect(live.events).toEqual(['ready'])
        expect(waiting.events).toEqual([])
        // The handle ended: a publish is refused and sends nothing.
        expect(await settle(handle.publish('after'))).toBe('not_subscribed')
        expect(framesOf(socket(0), 'chpub')).toEqual([])
        expect(reports).toEqual([])
    })

    it('publish_rejects_with_the_server_code', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        const handle = connection.channel('notes.feed', 'k1', seen.handlers)
        // Before `chready` the subscription is not live.
        expect(await settle(handle.publish(1))).toBe('offline')
        const id = framesOf(socket(0), 'chsub')[0]?.id ?? ''
        socket(0).receive({ t: 'chready', id })
        expect(await settle(handle.publish({ x: 120, y: 44 }))).toBe('resolved')
        expect(framesOf(socket(0), 'chpub')).toEqual([{ t: 'chpub', id, data: { x: 120, y: 44 } }])
        // The server answers no publish that passes: a refusal goes to `onPublishError`, and the handle stays live.
        socket(0).receive({ t: 'error', id, code: 'rate_limited', message: 'the publish rate of the subscription is used up' })
        expect(seen.publishErrors.map((error) => error.code)).toEqual(['rate_limited'])
        expect(seen.closes).toEqual([])
        // A message over the bound of every channel is refused here, with no frame.
        expect(await settle(handle.publish('x'.repeat(MAX_CHANNEL_MESSAGE_BYTES)))).toBe('message_too_large')
        expect(await settle(handle.publish(10n))).toBe('invalid_message')
        expect(framesOf(socket(0), 'chpub')).toHaveLength(1)
        socket(0).receive({ t: 'chmsg', id, data: 'still live', from: 'u2', at: 3 })
        expect(seen.events.at(-1)).toEqual({ data: 'still live', from: 'u2', at: 3 })
        // A code that is not of a publish ends the subscription.
        socket(0).receive({ t: 'error', id, code: 'server_error', message: 'broken' })
        expect(seen.closes.map((error) => error.code)).toEqual(['server_error'])
        expect(await settle(handle.publish(2))).toBe('not_subscribed')
    })

    it('close_sends_chunsub_and_stops_handlers', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        const handle = connection.channel('notes.feed', 'k1', seen.handlers)
        const id = framesOf(socket(0), 'chsub')[0]?.id ?? ''
        socket(0).receive({ t: 'chready', id })
        handle.close()
        handle.close()
        expect(framesOf(socket(0), 'chunsub')).toEqual([{ t: 'chunsub', id }])
        socket(0).receive({ t: 'chmsg', id, data: 1, from: null, at: 1 })
        socket(0).receive({ t: 'chgap', id, dropped: 1 })
        socket(0).receive({ t: 'chclosed', id, code: 'not_allowed', message: 'late' })
        socket(0).receive({ t: 'error', id, code: 'rate_limited', message: 'late' })
        expect(seen.events).toEqual(['ready'])
        expect(seen.closes).toEqual([])
        expect(seen.publishErrors).toEqual([])
        expect(reports).toEqual([])
        expect(await settle(handle.publish(1))).toBe('not_subscribed')
        // No `chsub` goes out for it after a reconnect.
        socket(0).fireClose(1006)
        await vi.advanceTimersByTimeAsync(Math.ceil((RECONNECT_DELAYS_MS[0] ?? 0) * 1.2) + 1)
        socket(1).fireOpen()
        socket(1).receive(ready(0, 'a'.repeat(32), true, LIMITS))
        expect(framesOf(socket(1), 'chsub')).toEqual([])
    })

    it('a_close_stops_a_handler_that_waits_for_its_turn', async () => {
        const { connection } = openReady()
        const seen = recorder()
        const handle = connection.channel('notes.feed', null, seen.handlers)
        // The close of the connection puts `onClose` behind the call; the app closes the handle before its turn.
        connection.close()
        handle.close()
        await Promise.resolve()
        expect(seen.closes).toEqual([])
        // The twin: with no close of the handle, `onClose` runs.
        const twin = recorder()
        const { connection: other } = openReady()
        other.channel('notes.feed', null, twin.handlers)
        other.close()
        await Promise.resolve()
        expect(twin.closes.map((error) => error.code)).toEqual(['closed'])
    })

    it('a_rate_limited_chsub_goes_again', async () => {
        const { connection, socket } = openReady()
        const seen = recorder()
        connection.channel('notes.feed', null, seen.handlers)
        const first = framesOf(socket(0), 'chsub')[0]?.id ?? ''
        socket(0).receive({ t: 'error', id: first, code: 'rate_limited', message: 'too many messages' })
        expect(seen.closes).toEqual([])
        await vi.advanceTimersByTimeAsync(RATE_RETRY_MS)
        const again = framesOf(socket(0), 'chsub')
        expect(again).toHaveLength(2)
        expect(again[1]?.id).not.toBe(first)
    })

    it('a_closed_connection_ends_each_channel', async () => {
        const { connection } = openReady()
        const seen = recorder()
        connection.channel('notes.feed', null, seen.handlers)
        connection.close()
        await Promise.resolve()
        expect(seen.closes.map((error) => error.code)).toEqual(['closed'])
        const late = recorder()
        const handle = connection.channel('notes.feed', null, late.handlers)
        await Promise.resolve()
        expect(late.closes.map((error) => error.code)).toEqual(['offline'])
        expect(await settle(handle.publish(1))).toBe('not_subscribed')
    })
})

describe('channel() against the real server', () => {
    let server: TestServer
    const connections: Connection[] = []

    beforeAll(async () => {
        server = await startServer()
    })

    afterAll(async () => {
        await server.stop()
    })

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
    })

    /** A live handle of `user` on `notes.feed:k1`, and the messages that it gets. */
    async function subscribed(user: string) {
        const connection = connectAs(server, testId(user))
        connections.push(connection)
        const messages: ChannelMessage[] = []
        let gotMessage: (message: ChannelMessage) => void = () => {}
        const next = () =>
            new Promise<ChannelMessage>((resolve) => {
                gotMessage = resolve
            })
        let failed: (error: FerrobaseError) => void = () => {}
        const handle = await new Promise<ReturnType<Connection['channel']>>((resolve, reject) => {
            failed = reject
            const made = connection.channel('notes.feed', 'k1', {
                onMessage: (message) => {
                    messages.push(message)
                    gotMessage(message)
                },
                onReady: () => resolve(made),
                onClose: (error) => failed(error),
            })
        })
        return { handle, messages, next }
    }

    it('two_clients_talk_through_a_channel', async () => {
        const alice = await subscribed('alice')
        const bob = await subscribed('bob')
        const toBob = bob.next()
        await alice.handle.publish({ text: 'hello bob' })
        const message = await toBob
        expect(message.data).toEqual({ text: 'hello bob' })
        expect(message.from).toBe(testId('alice'))
        expect(typeof message.at).toBe('number')
        const toAlice = alice.next()
        await bob.handle.publish('hello alice')
        expect((await toAlice).data).toBe('hello alice')
        // The probe: a later message of alice goes through the same queue of bob's connection, behind an echo of bob's own
        // message. When the probe has come, such an echo would have come before it. Alice needs no probe: an echo of her
        // message would have come before 'hello alice'.
        const probe = bob.next()
        await alice.handle.publish('probe')
        expect((await probe).data).toBe('probe')
        // No echo: each one got only the messages of the other.
        expect(alice.messages.map((each) => each.data)).toEqual(['hello alice'])
        expect(bob.messages.map((each) => each.data)).toEqual([{ text: 'hello bob' }, 'probe'])
    })
})
