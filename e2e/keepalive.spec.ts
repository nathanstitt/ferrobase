import { spawn, type ChildProcess } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test, type WebSocket } from '@playwright/test'
import { contextList } from './contexts'
import { type Proxy, startProxy } from './proxy'
import { createUsers, signIn } from './sign-in'

// The keepalive of the sync socket (design 2a, section 10). A server with a short idle time and a short
// ping interval, set by the test settings `--idle-timeout-ms` and `--ping-interval-ms`: a connection
// that sends no frame for one second is closed with 4000. A page that sits idle for three times that
// time must stay connected, because the browser answers each WebSocket ping of the server by itself.
// The page loads through the TCP proxy (e2e/proxy.ts), which counts the pongs of the browser: the wait
// is for a count of pongs that spans more than three idle times, not for a time.

const root = join(import.meta.dirname, '..')
const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200') + 6
const base = `http://127.0.0.1:${port}`
const IDLE_MS = 1000
const PING_MS = 250
/** The pings of the server, one each PING_MS, that span more than three idle times. */
const PINGS = (3 * IDLE_MS) / PING_MS + 1

let server: ChildProcess
let proxy: Proxy | undefined
const contexts = contextList()

// The pages close before the proxy: a proxy that closes first makes each page behind it connect again to a closed port.
test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
    await proxy?.close()
    proxy = undefined
})
let work: string

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-keepalive-'))
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const env = { HOME: process.env.HOME, PATH: emptyPath }
    const binary = join(root, 'target/release/ferrobase')
    createUsers(binary, join(work, 'data'), env, ['alice', 'bob'])
    // `serve` needs the dev flag until plan Task 19; the pages sign in.
    const args = [
        'serve',
        '--app',
        join(root, 'example'),
        '--data',
        join(work, 'data'),
        '--port',
        String(port),
        '--public-url',
        `http://localhost:${port}`,
        '--insecure-dev-auth',
        '--idle-timeout-ms',
        String(IDLE_MS),
        '--ping-interval-ms',
        String(PING_MS),
    ]
    server = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] })
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
    await new Promise<void>((resolve, reject) => {
        server.once('exit', (code) => reject(new Error(`ferrobase serve exited with ${code}:\n${log}`)))
        createInterface({ input: server.stdout! }).on('line', (line) => {
            if (line.includes('"event":"ready"')) resolve()
        })
    })
})

test.afterAll(async () => {
    if (server && server.exitCode === null) {
        const exited = new Promise((resolve) => server.once('exit', resolve))
        server.kill()
        await exited
    }
    rmSync(work, { recursive: true, force: true })
})

test('a page that sits idle for three idle times stays on its socket and still gets live changes', async ({ browser }) => {
    const through = await startProxy(port)
    proxy = through
    const errors: string[] = []
    const sockets: WebSocket[] = []
    const alice = await (await contexts.newContext(browser)).newPage()
    alice.on('pageerror', (error) => errors.push(error.message))
    alice.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    alice.on('websocket', (socket) => sockets.push(socket))
    const first = alice.waitForEvent('websocket')
    await signIn(alice, 'alice', `http://127.0.0.1:${through.port}`)
    await expect(alice.getByTestId('notes-count')).toBeVisible()
    const socket = await first
    const sent: string[] = []
    socket.on('framesent', ({ payload }) => sent.push(String(payload)))

    // Idle: the page sends nothing (its own ping comes after 25 s). The server pings every 250 ms, the
    // browser answers, and each answer is a frame. Without it the server would close the socket at 1 s.
    await through.untilPongs(through.pongs() + PINGS)
    expect({ sockets: sockets.length, closed: socket.isClosed(), sent }).toEqual({ sockets: 1, closed: false, sent: [] })

    // The socket is alive: a note that another user writes reaches the idle page.
    const bob = await (await contexts.newContext(browser)).newPage()
    bob.on('pageerror', (error) => errors.push(error.message))
    await signIn(bob, 'bob', base)
    await expect(bob.getByTestId('notes-count')).toBeVisible()
    await bob.getByTestId('note-title-input').fill('written while alice was idle')
    await bob.getByTestId('note-add').click()
    await expect(alice.locator('[data-testid^="note-row-"]', { hasText: 'written while alice was idle' })).toBeVisible()
    expect(sockets).toHaveLength(1)
    expect(sockets[0]?.isClosed()).toBe(false)
    expect(errors).toEqual([])
})
