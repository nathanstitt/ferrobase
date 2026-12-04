import { expect, test, type WebSocket } from '@playwright/test'
import { type Proxy, startProxy } from './proxy'

// Fact G of the sync 2a spec (docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md, section 16):
// a TCP proxy in the harness cuts a page's WebSocket and lets it reconnect, and Playwright's
// `page.on('websocket')` shows the close and the frames of the new socket.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')

interface Frame {
    t: string
    id?: string
    sub?: string
    since?: number
}

/** Each frame of a socket, in order, as the page sent (`out`) or received (`in`) it. */
function recordFrames(socket: WebSocket): { out: Frame[]; in: Frame[] } {
    const frames = { out: [] as Frame[], in: [] as Frame[] }
    socket.on('framesent', ({ payload }) => frames.out.push(JSON.parse(String(payload)) as Frame))
    socket.on('framereceived', ({ payload }) => frames.in.push(JSON.parse(String(payload)) as Frame))
    return frames
}

/** The `sub` frames that the page sent on a socket, and the answers (`snapshot` or `delta`) by sub id. */
function subsOf(frames: { out: Frame[]; in: Frame[] }) {
    const sent = frames.out.filter((frame) => frame.t === 'sub')
    const answers = frames.in.filter((frame) => frame.t === 'snapshot' || frame.t === 'delta')
    const answered = sent.length > 0 && sent.every((sub) => answers.some((answer) => answer.sub === sub.id))
    return { sent, answers, answered }
}

/** Each sent `sub` id is answered exactly once, and every answer is for a sent id. */
function expectEachAnsweredOnce(frames: { out: Frame[]; in: Frame[] }) {
    const { sent, answers } = subsOf(frames)
    expect(answers.map((answer) => answer.sub).sort()).toEqual(sent.map((sub) => sub.id).sort())
}

let proxy: Proxy | undefined

test.afterEach(async () => {
    await proxy?.close()
    proxy = undefined
})

test('a cut of the proxy closes the page\'s WebSocket, and after the release a new socket syncs again', async ({ page }) => {
    proxy = await startProxy(port)
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    const sockets: { socket: WebSocket; frames: { out: Frame[]; in: Frame[] }; closed: Promise<unknown> }[] = []
    page.on('websocket', (socket) => {
        sockets.push({ socket, frames: recordFrames(socket), closed: socket.waitForEvent('close') })
    })

    await page.goto(`http://127.0.0.1:${proxy.port}/?user=alice`)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    // What the fact is, whatever the data: on the first socket every `sub` that the page sent is answered
    // by a snapshot, once.
    await expect.poll(() => sockets[0] !== undefined && subsOf(sockets[0].frames).answered).toBe(true)
    const first = sockets[0]
    if (!first) throw new Error('no first socket')
    expect(new URL(first.socket.url()).port).toBe(String(proxy.port))
    expectEachAnsweredOnce(first.frames)
    expect(subsOf(first.frames).answers.every((answer) => answer.t === 'snapshot')).toBe(true)

    proxy.hold()
    const second = page.waitForEvent('websocket')
    proxy.cut()
    await first.closed
    expect(first.socket.isClosed()).toBe(true)

    proxy.release()
    await second
    await expect.poll(() => sockets[1] !== undefined && subsOf(sockets[1].frames).answered).toBe(true)
    expect(sockets).toHaveLength(2)
    const again = sockets[1]
    if (!again) throw new Error('no second socket')
    // The new socket says hello, gets ready, subscribes again to the same queries and, as the session
    // resumes (spec section 8), every `sub` with `since` is answered by a delta and none by a snapshot.
    expect(again.frames.out[0]?.t).toBe('hello')
    expect(again.frames.in[0]?.t).toBe('ready')
    expectEachAnsweredOnce(again.frames)
    const { sent, answers } = subsOf(again.frames)
    expect(sent.length).toBe(subsOf(first.frames).sent.length)
    const resumed = sent.filter((sub) => sub.since !== undefined)
    expect(resumed.length).toBeGreaterThan(0)
    for (const sub of resumed) {
        expect(answers.filter((answer) => answer.sub === sub.id).map((answer) => answer.t)).toEqual(['delta'])
    }
    await expect(page.getByTestId('notes-count')).toBeVisible()
    expect(errors).toEqual([])
})
