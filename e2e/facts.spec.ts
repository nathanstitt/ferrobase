import { expect, test, type WebSocket } from '@playwright/test'
import { type Proxy, startProxy } from './proxy'

// Fact G of the sync 2a spec (docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md, section 16):
// a TCP proxy in the harness cuts a page's WebSocket and lets it reconnect, and Playwright's
// `page.on('websocket')` shows the close and the frames of the new socket.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')

/** The `t` of each frame of a socket, in order, as the page sent (`>`) or received (`<`) it. */
function recordFrames(socket: WebSocket): string[] {
    const frames: string[] = []
    const kind = (payload: string | Buffer) => (JSON.parse(String(payload)) as { t: string }).t
    socket.on('framesent', ({ payload }) => frames.push(`> ${kind(payload)}`))
    socket.on('framereceived', ({ payload }) => frames.push(`< ${kind(payload)}`))
    return frames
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
    const sockets: { socket: WebSocket; frames: string[]; closed: Promise<unknown> }[] = []
    page.on('websocket', (socket) => {
        sockets.push({ socket, frames: recordFrames(socket), closed: socket.waitForEvent('close') })
    })

    await page.goto(`http://127.0.0.1:${proxy.port}/?user=alice`)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    // Three subscriptions: the full notes list, the "First five" window (whose tie load a live window
    // covers, so it sends no sub) and the user's own `users` row.
    await expect.poll(() => sockets[0]?.frames.filter((frame) => frame.startsWith('< snapshot')).length).toBe(3)
    const first = sockets[0]
    if (!first) throw new Error('no first socket')
    expect(new URL(first.socket.url()).port).toBe(String(proxy.port))

    proxy.hold()
    const second = page.waitForEvent('websocket')
    proxy.cut()
    await first.closed
    expect(first.socket.isClosed()).toBe(true)

    proxy.release()
    await second
    await expect.poll(() => sockets[1]?.frames.filter((frame) => frame.startsWith('< delta')).length).toBe(3)
    expect(sockets).toHaveLength(2)
    // The new socket says hello, gets ready, subscribes again (the two notes queries and users) and,
    // as the session resumes (spec section 8), gets a delta for each and no snapshot.
    expect(sockets[1]?.frames.slice(0, 2)).toEqual(['> hello', '< ready'])
    expect(sockets[1]?.frames.filter((frame) => frame === '> sub')).toHaveLength(3)
    expect(sockets[1]?.frames.filter((frame) => frame === '< snapshot')).toEqual([])
    await expect(page.getByTestId('notes-count')).toBeVisible()
    expect(errors).toEqual([])
})
