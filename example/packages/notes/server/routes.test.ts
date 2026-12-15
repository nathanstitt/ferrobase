// The public routes and the schedule of `routes.ts`, through `ferrobase test-server` (`@ferrobase/client/testing`). The
// private route `GET /notes/count` waits for the callers of Task 19: the test server has no signed-in user.
import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { startServer, type TestServer } from '@ferrobase/client/testing'
import { afterAll, afterEach, beforeAll, expect, it } from 'vitest'

const example = resolve(import.meta.dirname, '../../..')
const binary = process.env.FERROBASE_BIN ?? resolve(example, '../target/release/ferrobase')

// The seed route is of this test only: the test server has no signed-in user and no client, so a note has no other way in.
// An owner is a user row; the note is not private, because the share route refuses a private note.
const SEED = `import { newId, routes } from 'ferrobase:server'

routes.post(
    '/test-seed',
    async (_request, ctx) => {
        const owner = await ctx.admin.db.create('users', { id: newId(), role: 'member' })
        const note = await ctx.admin.db.create('notes/notes', { title: 'A shared note', private: false, owner: owner.id })
        return Response.json({ id: note.id })
    },
    { public: true }
)

routes.post(
    '/test-private/:id',
    async (_request, ctx) => {
        await ctx.admin.db.update('notes/notes', ctx.params.id ?? '', { private: true })
        return Response.json({ private: true })
    },
    { public: true }
)
`

const HOUR_MS = 60 * 60 * 1000
const DAY_MS = 24 * HOUR_MS
const SIX_HOURS_MS = 6 * HOUR_MS
// The job runs at the minute of its schedule: the time that it reads is the time of the clock when it runs.
const MINUTE_MS = 60 * 1000

let root = ''
let app = ''
let web = ''

// A copy of the example with the seed route; its web build is the prebuilt directory of the servers of the tests.
beforeAll(() => {
    process.env.FERROBASE_BIN = binary
    root = mkdtempSync(join(tmpdir(), 'ferrobase-example-'))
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

async function json(response: Response): Promise<Record<string, unknown>> {
    const body: unknown = await response.json()
    if (typeof body !== 'object' || body === null) throw new Error(`not an object: ${JSON.stringify(body)}`)
    return Object.fromEntries(Object.entries(body))
}

async function seededNote(server: TestServer): Promise<string> {
    const { id } = await json(await server.fetch('/api/notes/test-seed', { method: 'POST' }))
    if (typeof id !== 'string') throw new Error('the seed route gave no note id')
    return id
}

async function share(server: TestServer, note: string): Promise<{ token: string; shares: number }> {
    const answer = await server.fetch('/api/notes/share', { method: 'POST', body: JSON.stringify({ note }) })
    expect(answer.status).toBe(200)
    const { token, shares } = await json(answer)
    if (typeof token !== 'string' || typeof shares !== 'number') throw new Error('the share route gave no token')
    return { token, shares }
}

it('a shared note opens with its token and not with a changed token', async () => {
    const server = await start()
    const note = await seededNote(server)
    const first = await share(server, note)
    expect(first.shares).toBe(1)
    const opened = await server.fetch(`/api/notes/shared/${first.token}`)
    expect(opened.status).toBe(200)
    expect(await json(opened)).toEqual({ title: 'A shared note' })

    // The first character is part of the signed text: the signature no longer fits.
    const changed = first.token.replace(/^./, (letter) => (letter === 'A' ? 'B' : 'A'))
    const refused = await server.fetch(`/api/notes/shared/${changed}`)
    expect(refused.status).toBe(401)
    expect(await json(refused)).toMatchObject({ error: { code: 'invalid_token' } })

    // The counter of shares counts each share, and the second share has its own token that opens too.
    const second = await share(server, note)
    expect(second.shares).toBe(2)
    expect((await server.fetch(`/api/notes/shared/${second.token}`)).status).toBe(200)
})

it('a share of a note that is missing is a 404, and a share with no note is a 400', async () => {
    const server = await start()
    const missing = await server.fetch('/api/notes/share', { method: 'POST', body: JSON.stringify({ note: '01ARZ3NDEKTSV4RRFFQ69G5FAV' }) })
    expect(missing.status).toBe(404)
    const none = await server.fetch('/api/notes/share', { method: 'POST', body: '{}' })
    expect(none.status).toBe(400)
})

it('a note that was shared and then made private is not served', async () => {
    const server = await start()
    const note = await seededNote(server)
    const { token } = await share(server, note)
    expect((await server.fetch(`/api/notes/shared/${token}`)).status).toBe(200)
    expect((await server.fetch(`/api/notes/test-private/${note}`, { method: 'POST' })).status).toBe(200)
    const answer = await server.fetch(`/api/notes/shared/${token}`)
    expect(answer.status).toBe(404)
    expect(await json(answer)).toMatchObject({ error: { code: 'not_found' } })
})

async function digestAt(server: TestServer): Promise<number> {
    await server.jobs.idle()
    const { at } = await json(await server.fetch('/api/notes/digest/last'))
    if (typeof at !== 'number') throw new Error('the digest has not run')
    return at
}

// In `test-server`, `Date.now()` of a job is the clock of the server, so the run of the schedule has a time that the test
// can bound: from its minute to the end of that minute. The real time that passes in the test is a few seconds at most.
it('the digest runs at 06:00', async () => {
    const server = await start()
    // The next 06:00 UTC of the clock of the server.
    const now = await server.clock.advance(0)
    const today = Math.floor(now / DAY_MS) * DAY_MS + SIX_HOURS_MS
    const target = today > now ? today : today + DAY_MS
    await server.clock.advance(target - now)
    const first = await digestAt(server)
    expect(first).toBeGreaterThanOrEqual(target)
    expect(first).toBeLessThan(target + MINUTE_MS)

    // One hour before the next 06:00 the digest has not run again; the clock is far from the hour of the schedule, so no
    // real time of the day can make it run.
    await server.clock.advance(DAY_MS - HOUR_MS)
    expect(await digestAt(server)).toBe(first)

    // At the next 06:00 it runs again.
    await server.clock.advance(HOUR_MS)
    const second = await digestAt(server)
    expect(second).toBeGreaterThanOrEqual(target + DAY_MS)
    expect(second).toBeLessThan(target + DAY_MS + MINUTE_MS)
})
