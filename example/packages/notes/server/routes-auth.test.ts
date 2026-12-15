// The private route `GET /notes/count` of `routes.ts`, through `ferrobase test-server` and signed-in users
// (`server.signIn` of `@ferrobase/client/testing`).
import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { startServer, type TestServer } from '@ferrobase/client/testing'
import { afterAll, afterEach, beforeAll, expect, it } from 'vitest'

const example = resolve(import.meta.dirname, '../../..')
const binary = process.env.FERROBASE_BIN ?? resolve(example, '../target/release/ferrobase')

// The seed route is of this test only. It is a private route that makes a note through `ctx.db`, so that the rules of the
// notes apply: a note is made for the caller (its owner is the caller).
const SEED = `import { routes } from 'ferrobase:server'

routes.post('/test-note', async (_request, ctx) => {
    const note = await ctx.db.create('notes/notes', { title: 'A note', private: false, owner: ctx.user.id })
    return Response.json({ id: note.id })
})
`

let root = ''
let app = ''
let web = ''

// A copy of the example with the seed route; its web build is the prebuilt directory of the servers of the tests.
beforeAll(() => {
    process.env.FERROBASE_BIN = binary
    root = mkdtempSync(join(tmpdir(), 'ferrobase-example-auth-'))
    app = join(root, 'app')
    web = join(root, 'web')
    cpSync(example, app, { recursive: true, filter: (path) => !/\/(node_modules|dist)$/.test(path) && !path.endsWith('/vite.config.ts') })
    symlinkSync(join(example, 'node_modules'), join(app, 'node_modules'))
    writeFileSync(join(app, 'packages/notes/server/test-seed.ts'), SEED)
    const entry = join(app, 'packages/notes/server/index.ts')
    writeFileSync(entry, `${readFileSync(entry, 'utf8')}\nimport './test-seed'\n`)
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

type Caller = Awaited<ReturnType<TestServer['signIn']>>

async function addNote(caller: Caller): Promise<void> {
    const answer = await caller.fetch('/api/notes/test-note', { method: 'POST' })
    expect(answer.status).toBe(200)
}

async function count(caller: Caller): Promise<unknown> {
    const answer = await caller.fetch('/api/notes/notes/count')
    expect(answer.status).toBe(200)
    const body: unknown = await answer.json()
    return typeof body === 'object' && body !== null && 'notes' in body ? body.notes : undefined
}

it('the count route counts only the notes of the caller', async () => {
    const server = await start()
    expect((await server.fetch('/api/notes/notes/count')).status, 'the route is private').toBe(401)
    const alice = await server.signIn()
    const bob = await server.signIn()
    expect(await count(alice)).toBe(0)
    await addNote(alice)
    await addNote(alice)
    await addNote(bob)
    // The notes are not private, so each user could read the other's; the count is still the caller's own.
    expect(await count(alice)).toBe(2)
    expect(await count(bob)).toBe(1)
})
