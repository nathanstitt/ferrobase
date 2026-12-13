import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { afterAll, afterEach, beforeAll, expect, it } from 'vitest'
import { startServer, type TestServer } from '../src/testing.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(repo, 'target/release/ferrobase')

// The app of these tests: a copy of the example copy of tests/global-setup.ts (its `kinds` package has the collection that
// the harness code writes), with the server code of the harness fixture over `server/index.ts`, its types and its web build.
let root = ''
let app = ''
let web = ''

beforeAll(() => {
    process.env.FERROBASE_BIN = binary
    root = mkdtempSync(join(tmpdir(), 'ferrobase-harness-'))
    app = join(root, 'app')
    web = join(root, 'web')
    const source = process.env.FERROBASE_TEST_APP
    if (source === undefined) throw new Error('FERROBASE_TEST_APP is not set: run the tests with vitest')
    cpSync(source, app, { recursive: true, filter: (path) => !path.endsWith('/node_modules') })
    symlinkSync(join(source, 'node_modules'), join(app, 'node_modules'))
    cpSync(join(import.meta.dirname, 'fixtures/harness/server/index.ts'), join(app, 'server/index.ts'))
    execFileSync(binary, ['types', '--app', app], { stdio: ['ignore', 'ignore', 'inherit'] })
    execFileSync(binary, ['build', '--app', app, '--out', web], { stdio: ['ignore', 'ignore', 'inherit'] })
})

afterAll(() => {
    rmSync(root, { recursive: true, force: true })
})

const started: TestServer[] = []

async function start(): Promise<TestServer> {
    const server = await startServer({ app, prebuilt: web })
    started.push(server)
    return server
}

afterEach(async () => {
    for (const server of started.splice(0)) await server.stop()
})

async function mark(server: TestServer, name: string): Promise<unknown> {
    const response = await server.fetch(`/api/app/mark/${name}`)
    const body: unknown = await response.json()
    return typeof body === 'object' && body !== null && 'value' in body ? body.value : undefined
}

it('startServer gives a url and a public route answers', async () => {
    const server = await start()
    expect(server.url).toMatch(/^http:\/\/127\.0\.0\.1:\d+$/)
    const response = await server.fetch('/api/app/ping')
    expect(response.status).toBe(200)
    expect(await response.json()).toEqual({ pong: true })
})

it('jobs.idle waits for a delayed job after clock.advance', async () => {
    const server = await start()
    const queued = await server.fetch('/api/app/later/j1', { method: 'POST' })
    expect(await queued.json()).toEqual({ queued: true })
    await server.jobs.idle()
    expect(await mark(server, 'j1')).toBeNull()
    const before = await server.clock.advance(0)
    const after = await server.clock.advance(60_000)
    expect(after).toBeGreaterThanOrEqual(before + 60_000)
    await server.jobs.idle()
    expect(await mark(server, 'j1')).toBe('done')
})

it('hooks.settled waits for an after hook', async () => {
    const server = await start()
    const written = await server.fetch('/api/app/write/w1', { method: 'POST' })
    expect(await written.json()).toEqual({ written: true })
    await server.hooks.settled()
    expect(await mark(server, 'w1')).toBe('done')
})

it('stop ends the child', async () => {
    const server = await start()
    await server.stop()
    // The port is closed: the child is gone.
    await expect(server.fetch('/api/app/ping')).rejects.toThrow()
})

it('a child that exits before its ready line rejects with its stderr', async () => {
    await expect(startServer({ app: join(root, 'no-such-app') })).rejects.toThrow(/no-such-app/)
})
