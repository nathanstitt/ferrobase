import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { chmodSync, cpSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, watch, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { afterAll, afterEach, beforeAll, expect, it, vi } from 'vitest'
import { CLAIM_PATH, startServer, type TestServer } from '../src/testing.ts'
import { startServer as startServe } from './server.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'release/ferrobase')

// The app of these tests: a copy of the example copy of tests/global-setup.ts (its `kinds` package has the collection that
// the harness code writes), with the server code of the harness fixture over `server/index.ts`, its types and its web build.
let root = ''
let app = ''
let web = ''

beforeAll(() => {
    root = mkdtempSync(join(tmpdir(), 'ferrobase-harness-'))
    app = join(root, 'app')
    web = join(root, 'web')
    const source = process.env.FERROBASE_TEST_APP
    if (source === undefined) throw new Error('FERROBASE_TEST_APP is not set: run the tests with vitest')
    cpSync(source, app, { recursive: true, filter: (path) => !path.endsWith('/node_modules') })
    symlinkSync(join(source, 'node_modules'), join(app, 'node_modules'))
    cpSync(join(import.meta.dirname, 'fixtures/harness/packages/notes/server/index.ts'), join(app, 'packages/notes/server/index.ts'))
    // The harness code hooks `kinds/words`, so `notes` needs `kinds` as a peer: a hook reaches only the collections of its peers.
    writeFileSync(
        join(app, 'packages/notes/manifest.ts'),
        "export default { name: 'notes', version: '1.0.0', description: 'Notes of the harness', peerVersions: { ferrobase: '*', kinds: '*' }, server: 'server/index.ts' }\n"
    )
    // The example's help uses the token `notes-host`, which only the client part of its own manifest declares.
    rmSync(join(app, 'packages/notes/help'), { recursive: true })
    // The slot `notes.cards` goes with that client part too, so `drive` gives no entry to it (`slot_unknown`).
    const drive = join(app, 'packages/drive/manifest.ts')
    const entry = "        slots: { 'notes.cards': 'slots/card' },\n"
    const manifest = readFileSync(drive, 'utf8')
    if (!manifest.includes(entry)) throw new Error(`the manifest of the example's drive changed: ${manifest}`)
    writeFileSync(drive, manifest.replace(entry, ''))
    execFileSync(binary, ['types', '--app', app], { stdio: ['ignore', 'ignore', 'inherit'] })
    execFileSync(binary, ['build', '--app', app, '--out', web], { stdio: ['ignore', 'ignore', 'inherit'] })
})

afterAll(() => {
    rmSync(root, { recursive: true, force: true })
})

const started: TestServer[] = []

async function start(settings?: Readonly<Record<string, string>>): Promise<TestServer> {
    const server = await startServer({ app, prebuilt: web, binary, settings })
    started.push(server)
    return server
}

/**
 * As `start`, with `name=value` in the environment of the server (the child takes the environment at its spawn), and
 * the `settings` of the server.
 */
async function startWithEnv(name: string, value: string, settings?: Readonly<Record<string, string>>): Promise<TestServer> {
    const before = process.env[name]
    process.env[name] = value
    try {
        return await start(settings)
    } finally {
        if (before === undefined) Reflect.deleteProperty(process.env, name)
        else process.env[name] = before
    }
}

/** As `start`, with the loopback address as the trusted proxy (`trustProxy: true`), so that `fetchFrom` can set the client. */
async function startTrusting(): Promise<TestServer> {
    const server = await startServer({ app, prebuilt: web, binary, trustProxy: true })
    started.push(server)
    return server
}

afterEach(async () => {
    for (const server of started.splice(0)) await server.stop()
})

async function mark(server: TestServer, name: string): Promise<unknown> {
    const response = await server.fetch(`/api/notes/mark/${name}`)
    const body: unknown = await response.json()
    return typeof body === 'object' && body !== null && 'value' in body ? body.value : undefined
}

it('startServer gives a url and a public route answers', async () => {
    const server = await start()
    expect(server.url).toMatch(/^http:\/\/127\.0\.0\.1:\d+$/)
    const response = await server.fetch('/api/notes/ping')
    expect(response.status).toBe(200)
    expect(await response.json()).toEqual({ pong: true })
})

it('jobs.idle waits for a delayed job after clock.advance', async () => {
    const server = await start()
    const queued = await server.fetch('/api/notes/later/j1', { method: 'POST' })
    expect(await queued.json()).toEqual({ queued: true })
    await server.jobs.idle()
    expect(await mark(server, 'j1')).toBeNull()
    const before = await server.clock.advance(0)
    const after = await server.clock.advance(60_000)
    expect(after).toBeGreaterThanOrEqual(before + 60_000)
    await server.jobs.idle()
    expect(await mark(server, 'j1')).toBe('done')
})

// The requests that the test sends while the gate of the hook is closed (a count, not a time).
const PROBES_WHILE_GATED = 200

it('jobs.drain runs a delayed job', async () => {
    const server = await start()
    const before = await server.clock.now()
    await server.fetch('/api/notes/later/d1', { method: 'POST' })
    await server.jobs.idle()
    expect(await mark(server, 'd1')).toBeNull()
    const drained = await server.jobs.drain({ withinMs: 120_000 })
    expect(drained.rounds).toBe(1)
    expect(drained.now).toBeGreaterThanOrEqual(before + 60_000)
    expect(await mark(server, 'd1')).toBe('done')
})

it('jobs.list gives the queued jobs', async () => {
    const server = await start()
    const before = await server.clock.now()
    await server.fetch('/api/notes/later/l1', { method: 'POST' })
    const { jobs, more } = await server.jobs.list()
    expect(more).toBe(false)
    expect(jobs.map(({ name, package: of, attempt, key }) => ({ name, of, attempt, key }))).toEqual([
        { name: 'mark', of: 'notes', attempt: 1, key: null },
    ])
    expect(jobs[0]?.nextRunAt).toBeGreaterThan(before)
})

it('hooks.settled waits for an after hook', async () => {
    // The call limit of an `after` hook (10 s by default) ends a hook that waits at its gate. On a slow machine the probes
    // took longer than that (the hook's reads of its gate share the one shared thread with the probes), so this server has
    // a limit far above the time-out of the test: only the gate ends the hook. Each probe is a route call, and a call on a
    // shared thread gets a new runtime and loads the bundle (13 ms in CI, more than 20 ms under load, so 200 probes took
    // 3 to 6 s): with one idle runtime the probes reuse the runtime of the probe before.
    const server = await startWithEnv('FERROBASE_SERVER_CODE_CALL_LIMIT_MS', '3600000', { 'serverCode.sharedIdleRuntimes': '1' })
    const written = await server.fetch('/api/notes/write/w1', { method: 'POST' })
    expect(await written.json()).toEqual({ written: true })
    // The hook is running (and waits at its gate, which only the test opens) once it has set its `started` mark.
    while ((await mark(server, 'started-w1')) === null) {
        // Not yet.
    }
    let answered = false
    const settled = server.hooks.settled().then((counts) => {
        answered = true
        return counts
    })
    for (let probe = 0; probe < PROBES_WHILE_GATED; probe++) await mark(server, 'started-w1')
    expect(answered, 'settled answered while the hook waits at its gate').toBe(false)
    const opened = await server.fetch('/api/notes/open/w1', { method: 'POST' })
    expect(await opened.json()).toEqual({ opened: true })
    expect(await settled).toEqual({ afterFailed: 0, afterAttemptsFailed: 0 })
    expect(await mark(server, 'w1')).toBe('done')
})

it('a server that the test leaves running gets SIGTERM at the exit of the test process and removes its data directory', async () => {
    const tmp = mkdtempSync(join(tmpdir(), 'ferrobase-leave-'))
    try {
        // The script starts a server and ends its process when the test writes a line; the script does not stop the server.
        const script = spawn(process.execPath, [join(import.meta.dirname, 'fixtures/harness/leave-running.ts'), app, web, binary], {
            env: { ...process.env, TMPDIR: tmp },
            stdio: ['pipe', 'pipe', 'inherit'],
        })
        await once(script.stdout, 'data')
        // The server has made its data directory in `tmp`. The watch starts before the script ends, so that no event is lost.
        expect(readdirSync(tmp).length).toBeGreaterThan(0)
        const emptied = new Promise<void>((resolveEmptied) => {
            const watcher = watch(tmp, () => {
                if (readdirSync(tmp).length === 0) {
                    watcher.close()
                    resolveEmptied()
                }
            })
        })
        const ended = once(script, 'exit')
        script.stdin.end('go\n')
        await ended
        // The server is an orphan now: its removal of the directory is the only event that says it ended its work.
        await emptied
        expect(readdirSync(tmp)).toEqual([])
    } finally {
        rmSync(tmp, { recursive: true, force: true })
    }
})

it('stop rejects when the server exits with a failure, with what it wrote to stderr', async () => {
    const stub = join(root, 'failing-server.sh')
    writeFileSync(stub, '#!/bin/sh\necho \'{"event":"ready","url":"http://127.0.0.1:1"}\'\ncat > /dev/null\necho boom >&2\nexit 3\n')
    chmodSync(stub, 0o755)
    const server = await startServer({ app, binary: stub })
    await expect(server.stop()).rejects.toThrow(/code 3.*boom/s)
})

/** A stub of the binary that prints `ready` and waits for the end of its stdin, for `startServer({ binary })`. */
function readyStub(name: string, ready: string): string {
    const stub = join(root, name)
    writeFileSync(stub, `#!/bin/sh\necho '${ready}'\ncat > /dev/null\n`)
    chmodSync(stub, 0o755)
    return stub
}

// T11 (plan 3c-2; spec 8.13): the ports of the JS listeners in the ready line are `server.listeners`, each on the loopback
// address that `test-server` binds. The twin: a ready line with no listeners gives an empty map. The ports are text of a
// stub: no socket is bound on them.
it('ready_line_listeners_are_read', async () => {
    const ready = '{"event":"ready","url":"http://127.0.0.1:1","listeners":{"notes.hello":4321,"notes.second":4322}}'
    const listening = await startServer({ app, binary: readyStub('listening-server.sh', ready) })
    expect(listening.listeners).toEqual({ 'notes.hello': { host: '127.0.0.1', port: 4321 }, 'notes.second': { host: '127.0.0.1', port: 4322 } })
    await listening.stop()
    const quiet = await startServer({ app, binary: readyStub('quiet-server.sh', '{"event":"ready","url":"http://127.0.0.1:1"}') })
    expect(quiet.listeners).toEqual({})
    await quiet.stop()
})

// The `seed` of the ready line is `server.seed` (the day and the start of the seed clock, the offset of the seed's local
// midnight, the environment and the key of the snapshot), and its `setupToken` is `server.setupToken`; a line with neither
// (an app with no seed, a superuser exists) gives `undefined`, and a seed of another shape is refused.
it('ready_line_seed_is_read', async () => {
    const line = (seed: string, more = '') => `{"event":"ready","url":"http://127.0.0.1:1","seed":${seed}${more}}`
    const ready = line(
        '{"day":"2026-03-15","startMs":1773576000000,"utcOffsetMinutes":-300,"env":"test","key":"k1"}',
        ',"setupToken":"fb_setup_x"'
    )
    const seeded = await startServer({ app, binary: readyStub('seeded-server.sh', ready) })
    expect(seeded.seed).toEqual({ day: '2026-03-15', startMs: 1773576000000, utcOffsetMinutes: -300, env: 'test', key: 'k1' })
    expect(seeded.setupToken).toBe('fb_setup_x')
    await seeded.stop()
    const plain = await startServer({ app, binary: readyStub('plain-server.sh', '{"event":"ready","url":"http://127.0.0.1:1"}') })
    expect(plain.seed).toBeUndefined()
    expect(plain.setupToken).toBeUndefined()
    await plain.stop()
    const id = '"env":"test","key":"k1"'
    const refused: [string, string][] = [
        ['bad-seed-server.sh', `{"day":"2026-03-15","startMs":"1","utcOffsetMinutes":0,${id}}`],
        ['bad-day-server.sh', `{"day":"2026-3-15","startMs":1773576000000,"utcOffsetMinutes":0,${id}}`],
        ['no-offset-server.sh', `{"day":"2026-03-15","startMs":1773576000000,${id}}`],
        ['wide-offset-server.sh', `{"day":"2026-03-15","startMs":1773576000000,"utcOffsetMinutes":900,${id}}`],
        ['low-offset-server.sh', `{"day":"2026-03-15","startMs":1773576000000,"utcOffsetMinutes":-841,${id}}`],
        ['part-offset-server.sh', `{"day":"2026-03-15","startMs":1773576000000,"utcOffsetMinutes":1.5,${id}}`],
        ['text-offset-server.sh', `{"day":"2026-03-15","startMs":1773576000000,"utcOffsetMinutes":"60",${id}}`],
        ['no-env-server.sh', '{"day":"2026-03-15","startMs":1773576000000,"utcOffsetMinutes":0,"key":"k1"}'],
        ['no-key-server.sh', '{"day":"2026-03-15","startMs":1773576000000,"utcOffsetMinutes":0,"env":"test"}'],
        ['number-key-server.sh', '{"day":"2026-03-15","startMs":1773576000000,"utcOffsetMinutes":0,"env":"test","key":1}'],
    ]
    for (const [name, seed] of refused) {
        await expect(startServer({ app, binary: readyStub(name, line(seed)) }), name).rejects.toThrow(/seed/)
    }
})

// Task 3 of plan test-e2e: `settings` reach the server as `--set` (a link template with `{origin}` is valid only when the
// server replaced it with its own origin), `setupToken` makes the first superuser, `clock.now()` reads the clock, and
// `reset()` gives a new setup token (which `setupToken` gives from then on) and puts the clock back to the real time.
it('settings, setupToken, clock.now and reset', async () => {
    const server = await startServer({ app, prebuilt: web, binary, settings: { 'auth.urls.setup': '{origin}/setup#token={token}' } })
    started.push(server)
    const first = server.setupToken
    expect(first).toMatch(/^fb_setup_[A-Za-z0-9_-]+$/)
    const before = await server.clock.now()
    const moved = await server.clock.advance(86_400_000)
    expect(moved).toBeGreaterThanOrEqual(before + 86_400_000)
    expect(await server.clock.now()).toBeGreaterThanOrEqual(moved)
    const answer = await server.reset()
    expect(answer.seed).toBeUndefined()
    expect(answer.setupToken).toMatch(/^fb_setup_/)
    expect(answer.setupToken).not.toBe(first)
    expect(server.setupToken).toBe(answer.setupToken)
    expect(await server.clock.now()).toBeLessThan(moved)
    const made = await server.fetch('/api/auth/setup', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
            token: server.setupToken,
            id: '01JFZ9Q7X8K2M3N4P5R6S7T8V9',
            email: 'root@example.test',
            name: 'Root',
            password: 'Correct-Horse-Battery-9-Staple',
        }),
    })
    expect(made.status, await made.clone().text()).toBe(200)
})

// G146: `cron: 'held'` and `cron: 'real'` reach the child as `--set test.cron`.
it('the cron option reaches the child as its setting', async () => {
    for (const cron of ['held', 'real'] as const) {
        const out = join(root, `cron-option-${cron}.txt`)
        const server = await startServer({ app, binary: recordingStub(`cron-${cron}.sh`, out), cron })
        await server.stop()
        expect(readFileSync(out, 'utf8').trim()).toBe(`test-server --app ${app} --set test.cron=${cron}`)
    }
})

it('cron.run asks the server, which refuses a schedule that no package has', async () => {
    const server = await startServer({ app, prebuilt: web, binary, cron: 'held' })
    started.push(server)
    await expect(server.cron.run('notes', 'nightly')).rejects.toThrow(/\/_test\/cron-run answered 404: .*unknown_schedule/)
})

// A ready line whose `listeners` is not a map of names to ports is refused: the harness does not guess a port.
it('a ready line with a bad listener port rejects', async () => {
    const ready = '{"event":"ready","url":"http://127.0.0.1:1","listeners":{"notes.hello":"4321"}}'
    const stub = readyStub('bad-listener-server.sh', ready)
    await expect(startServer({ app, binary: stub })).rejects.toThrow(/listeners.*notes\.hello/s)
})

// The option `binary` wins over `FERROBASE_BIN`, which stays as the fallback of a user. The process environment of the
// test is not changed: `FERROBASE_BIN` is the one that vitest started with.
it('the option binary wins over FERROBASE_BIN', async () => {
    const ready = '{"event":"ready","url":"http://127.0.0.1:1","listeners":{"notes.option":4323}}'
    const server = await startServer({ app, binary: readyStub('option-server.sh', ready) })
    expect(server.listeners).toEqual({ 'notes.option': { host: '127.0.0.1', port: 4323 } })
    await server.stop()
})

/** A stub of the binary that writes the two server-code variables and its arguments to `out`, then acts as `readyStub`. */
function recordingStub(name: string, out: string): string {
    const stub = join(root, name)
    const record = `echo "$FERROBASE_SERVER_CODE_SHARED_IDLE_RUNTIMES $FERROBASE_SERVER_CODE_AFTER_HOOK_CONCURRENCY $*" > '${out}'`
    writeFileSync(stub, `#!/bin/sh\n${record}\necho '{"event":"ready","url":"http://127.0.0.1:1"}'\ncat > /dev/null\n`)
    chmodSync(stub, 0o755)
    return stub
}

// G105: `sharedIdleRuntimes` and `afterHookConcurrency` reach the child as the env of `serve`'s keys, which test-server
// reads; `alwaysReuseRuntimes` adds the flag of test-server.
it('the server-code options reach the child as its env and its flag', async () => {
    const out = join(root, 'server-code-options.txt')
    const binary = recordingStub('server-code-server.sh', out)
    const server = await startServer({ app, binary, sharedIdleRuntimes: 3, afterHookConcurrency: 5, alwaysReuseRuntimes: true })
    await server.stop()
    expect(readFileSync(out, 'utf8').trim()).toBe(`3 5 test-server --app ${app} --always-reuse-runtimes`)
})

// G105 fix round 1: an inherited FERROBASE_SERVER_CODE_* value reaches the child, and an option of startServer wins over
// it. The variable is set on this process for the test only.
it('an option of startServer wins over an inherited server-code variable', async () => {
    const name = 'FERROBASE_SERVER_CODE_SHARED_IDLE_RUNTIMES'
    const before = process.env[name]
    process.env[name] = '7'
    try {
        const inherited = join(root, 'inherited-option.txt')
        const plain = await startServer({ app, binary: recordingStub('inherited-server.sh', inherited) })
        await plain.stop()
        expect(readFileSync(inherited, 'utf8').trim()).toBe(`7  test-server --app ${app}`)
        const given = join(root, 'given-option.txt')
        const server = await startServer({ app, binary: recordingStub('given-server.sh', given), sharedIdleRuntimes: 3 })
        await server.stop()
        expect(readFileSync(given, 'utf8').trim()).toBe(`3  test-server --app ${app}`)
    } finally {
        if (before === undefined) delete process.env[name]
        else process.env[name] = before
    }
})

// Review Focus 4 of g105: a bad number is refused before the spawn (the stub writes nothing). The twin: the good values
// above start the child.
it('a bad server-code option is refused before the spawn', async () => {
    const cases = [
        { name: 'sharedIdleRuntimes', given: { sharedIdleRuntimes: -1 } },
        { name: 'sharedIdleRuntimes', given: { sharedIdleRuntimes: 1.5 } },
        { name: 'sharedIdleRuntimes', given: { sharedIdleRuntimes: Number.NaN } },
        { name: 'afterHookConcurrency', given: { afterHookConcurrency: 0 } },
        { name: 'afterHookConcurrency', given: { afterHookConcurrency: 1.5 } },
        { name: 'afterHookConcurrency', given: { afterHookConcurrency: Number.POSITIVE_INFINITY } },
    ]
    for (const [index, { name, given }] of cases.entries()) {
        const out = join(root, `refused-option-${index}.txt`)
        const binary = recordingStub(`refused-option-${index}.sh`, out)
        await expect(startServer({ app, binary, ...given }), JSON.stringify(given)).rejects.toThrow(new RegExp(`startServer: ${name} must be`))
        expect(readdirSync(root), JSON.stringify(given)).not.toContain(`refused-option-${index}.txt`)
    }
})

// Review Minor 5 of g105: a number above the bound of the binary (`MAX_IDLE_RUNTIMES` 1024, `MAX_AFTER_HOOK_CONCURRENCY`
// 1,000,000 in `crates/ferrobase/src/server_code_settings.rs`) is refused before the spawn too. The error names the
// option, the value and the bounds. The twin: the largest values start the child.
it('a server-code option above its bound is refused before the spawn', async () => {
    const cases = [
        { given: { sharedIdleRuntimes: 1025 }, error: 'startServer: sharedIdleRuntimes must be a whole number from 0 to 1024, not 1025' },
        {
            given: { afterHookConcurrency: 1_000_001 },
            error: 'startServer: afterHookConcurrency must be a whole number from 1 to 1000000, not 1000001',
        },
    ]
    for (const [index, { given, error }] of cases.entries()) {
        const out = join(root, `above-bound-${index}.txt`)
        const binary = recordingStub(`above-bound-${index}.sh`, out)
        await expect(startServer({ app, binary, ...given }), JSON.stringify(given)).rejects.toThrow(error)
        expect(readdirSync(root), JSON.stringify(given)).not.toContain(`above-bound-${index}.txt`)
    }
    const out = join(root, 'at-bound.txt')
    const server = await startServer({ app, binary: recordingStub('at-bound.sh', out), sharedIdleRuntimes: 1024, afterHookConcurrency: 1_000_000 })
    await server.stop()
    expect(readFileSync(out, 'utf8').trim()).toBe(`1024 1000000 test-server --app ${app}`)
})

it('signIn gives a fetch that reaches a private route as that user', async () => {
    const server = await start()
    expect((await server.fetch('/api/notes/whoami')).status).toBe(401)
    const member = await server.signIn()
    expect(member.id).toMatch(/^[0-9A-Z]{26}$/)
    const answer = await member.fetch('/api/notes/whoami')
    expect(answer.status).toBe(200)
    expect(await answer.json()).toEqual({ id: member.id, role: 'member' })
    // Each call is a new user, and the role is the one asked for.
    const admin = await server.signIn({ role: 'admin' })
    expect(admin.id).not.toBe(member.id)
    expect(await (await admin.fetch('/api/notes/whoami')).json()).toEqual({ id: admin.id, role: 'admin' })
    // The fetch keeps the other headers of the caller.
    const withHeader = await member.fetch('/api/notes/whoami', { headers: { Accept: 'application/json' } })
    expect(withHeader.status).toBe(200)
})

// With no trusted proxy, the server ignores X-Forwarded-For, so `fetchFrom` refuses before it sends a request. The stub's
// url is port 1: a request that went out fails with a connection error, not with this message.
it('fetchFrom without trustProxy throws and sends nothing', async () => {
    const stub = await startServer({ app, binary: readyStub('untrusting-server.sh', '{"event":"ready","url":"http://127.0.0.1:1"}') })
    try {
        await expect(Promise.resolve().then(() => stub.fetchFrom('203.0.113.1', '/x'))).rejects.toThrow(/trustProxy/)
    } finally {
        await stub.stop()
    }
    const server = await start()
    const user = await server.signIn()
    await expect(Promise.resolve().then(() => user.fetchFrom('203.0.113.1', '/api/notes/client-me'))).rejects.toThrow(/trustProxy/)
})

// The address goes into a header value, so only an IP address is accepted (no header injection, no host name).
it('fetchFrom rejects a text that is no IP address', async () => {
    const server = await startTrusting()
    await expect(Promise.resolve().then(() => server.fetchFrom('203.0.113.1\r\nx: y', '/api/notes/client'))).rejects.toThrow(/address/)
    await expect(Promise.resolve().then(() => server.fetchFrom('example.com', '/api/notes/client'))).rejects.toThrow(/address/)
})

/** The statuses of `count` sequential posts to the limited route from `address`, and the body of the last one. */
async function submitsFrom(server: TestServer, address: string, count: number): Promise<{ statuses: number[]; last: unknown }> {
    const statuses: number[] = []
    let last: unknown
    for (let submit = 0; submit < count; submit++) {
        const response = await server.fetchFrom(address, '/api/notes/submit', { method: 'POST' })
        statuses.push(response.status)
        last = await response.json()
    }
    return { statuses, last }
}

it('a limited route gives 200 five times then 429, and another address still passes', async () => {
    const server = await startTrusting()
    const { statuses, last } = await submitsFrom(server, '203.0.113.1', 6)
    expect(statuses).toEqual([200, 200, 200, 200, 200, 429])
    expect(last).toMatchObject({ allowed: false, remaining: 0 })
    const retryAfterMs = typeof last === 'object' && last !== null && 'retryAfterMs' in last ? last.retryAfterMs : undefined
    expect(retryAfterMs).toBeGreaterThanOrEqual(1)
    expect((await submitsFrom(server, '203.0.113.2', 1)).statuses).toEqual([200])
})

// R10 through the real binary: parallel hits of one key count exactly `max`.
it('parallel requests from one address pass exactly max', async () => {
    const server = await startTrusting()
    const posts = Array.from({ length: 12 }, () => server.fetchFrom('198.51.100.4', '/api/notes/submit', { method: 'POST' }))
    const statuses = (await Promise.all(posts)).map((response) => response.status)
    expect(statuses.filter((status) => status === 200)).toHaveLength(5)
    expect(statuses.filter((status) => status === 429)).toHaveLength(7)
})

it('ctx.client is the forwarded address only with trustProxy', async () => {
    const plain = await start()
    const spoofed = await plain.fetch('/api/notes/client', { headers: { 'X-Forwarded-For': '203.0.113.1' } })
    expect(await spoofed.json()).toEqual({ address: '127.0.0.1', network: '127.0.0.1/32' })
    const trusting = await startTrusting()
    const forwarded = await trusting.fetchFrom('2001:db8::7', '/api/notes/client')
    expect(await forwarded.json()).toEqual({ address: '2001:db8::7', network: '2001:db8::/64' })
})

it('SignedIn.fetchFrom sends the bearer and the address', async () => {
    const server = await startTrusting()
    const user = await server.signIn()
    const answer = await user.fetchFrom('203.0.113.5', '/api/notes/client-me')
    expect(answer.status).toBe(200)
    expect(await answer.json()).toEqual({ id: user.id, client: { address: '203.0.113.5', network: '203.0.113.5/32' } })
})

it('signIn of a role that is not a role name rejects with the answer of the server', async () => {
    const server = await start()
    await expect(server.signIn({ role: 'Not A Role' })).rejects.toThrow(/\/_test\/user answered 422.*invalid_role/s)
})

it('mail gives a mail of server code with its recipients, headers and attachments, with bcc only in the envelope', async () => {
    const server = await start()
    const sent = await server.fetch('/api/notes/mail', { method: 'POST' })
    expect(sent.status).toBe(200)
    await sent.body?.cancel()
    const [mail] = await server.mail({ kind: 'app' })
    if (mail === undefined) throw new Error('the server captured no mail')
    expect(mail.recipients?.to).toEqual([{ address: 'ann@example.test', name: 'Ann' }])
    expect(mail.recipients?.bcc).toEqual([{ address: 'bob@example.test' }])
    expect(mail.headers).toEqual({ 'Auto-Submitted': 'auto-replied', 'X-Ferrobase-Origin': 'package/notes', 'X-Harness-Loop': 'h.example' })
    expect(mail.fromName).toBe('Harness')
    expect(mail.attachments?.[0]).toMatchObject({ name: 'a.txt', type: 'text/plain', bytes: 2 })
    expect(mail).not.toHaveProperty('from_name')
})

it('mail rejects a mail with a field of a wrong type', async () => {
    const server = await start()
    const good = { to: 'ann@example.test', kind: 'app', subject: 'Hello', text: 'Hi', html: null, link: null, replyTo: null }
    const answers = [
        { ...good, attachments: [{ name: 'a.txt', type: 'text/plain', bytes: '2', sha256: 'ab' }] },
        { ...good, attachments: [{ filename: 'a.txt', content_type: 'text/plain', bytes: 2, sha256: 'ab' }] },
        { ...good, recipients: { to: [{ address: 1 }] } },
        { ...good, recipients: { to: [{ email: 'ann@example.test' }] } },
        { ...good, subject: 3 },
        { ...good, link: 4 },
        { ...good, fromName: 5 },
        { ...good, headers: { 'X-A': 6 } },
    ]
    try {
        for (const mail of answers) {
            vi.stubGlobal('fetch', async () => Response.json({ mails: [mail], dropped: [] }))
            await expect(server.mail()).rejects.toThrow(/\/_test\/mail answered/)
        }
        vi.stubGlobal('fetch', async () => Response.json({ mails: [good], dropped: [] }))
        expect(await server.mail()).toEqual([good])
    } finally {
        vi.unstubAllGlobals()
    }
})

// The Task 5 review of plan test-e2e: each `/_test` call needs the control token of the ready line. A call with no token or
// with another one is refused with 403 `forbidden`; the harness sends it, so its own calls pass.
it('a control call with no control token or a wrong one is refused', async () => {
    const server = await start()
    const call = (headers: Record<string, string>) =>
        fetch(`${server.url}/_test/user`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json', ...headers },
            body: JSON.stringify({ role: 'member' }),
        })
    const refused: Record<string, string>[] = [{}, { 'x-ferrobase-control': 'fbc_wrong' }]
    for (const headers of refused) {
        const answer = await call(headers)
        expect(answer.status).toBe(403)
        expect(await answer.json()).toMatchObject({ error: { code: 'forbidden' } })
    }
    const reset = await fetch(`${server.url}/_test/reset`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' })
    expect(reset.status).toBe(403)
    await reset.body?.cancel()
    expect((await server.signIn()).id).toMatch(/^[0-9A-Z]{26}$/)
})

it('sessionClaim gives a code that /_test/claim takes one time, with no control token, for the refresh cookie', async () => {
    const server = await start()
    const member = await server.signIn()
    const claimed = await server.sessionClaim(`${member.id.toLowerCase()}@example.test`)
    expect(claimed.id).toBe(member.id)
    const claim = () =>
        fetch(`${server.url}${CLAIM_PATH}`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ code: claimed.claim }),
        })
    const first = await claim()
    expect(first.status).toBe(200)
    expect(first.headers.get('set-cookie')).toMatch(/^__Host-fb_refresh=[^;]+; Path=\/; Secure; HttpOnly; SameSite=Strict/)
    await first.body?.cancel()
    const second = await claim()
    expect(second.status).toBe(403)
    await second.body?.cancel()
})

it('serve has no /_test/user', async () => {
    const served = await startServe()
    try {
        const answer = await fetch(`${served.url}/_test/user`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ role: 'member', superuser: true }),
        })
        expect(answer.status).toBe(405)
    } finally {
        await served.stop()
    }
})

// Task 5 of plan test-e2e: `mail()` gives the mails of server code by `to` and `kind`, `push()` the captured push of a
// device, `stats()` the open sockets, `records` reads and writes with full authority through the `before` hook of the
// fixture, `session(email, { cookie: true })` gives the refresh cookie of a browser, and `reset()` empties the mails.
it('mail, push, stats, records and a browser session', async () => {
    const server = await start()
    for (const to of ['a@example.test', 'b@example.test']) {
        const sent = await server.fetch(`/api/notes/mail/${to}`, { method: 'POST' })
        expect(await sent.json()).toEqual({ transport: 'capture', code: null, recipients: 1, refused: [] })
    }
    expect((await server.mail()).map((mail) => mail.to)).toEqual(['a@example.test', 'b@example.test'])
    const toA = await server.mail({ to: 'a@example.test', kind: 'app' })
    expect(toA).toEqual([
        {
            to: 'a@example.test',
            kind: 'app',
            subject: 'Hello',
            text: 'Hello a@example.test',
            html: null,
            link: null,
            replyTo: null,
            recipients: { to: [{ address: 'a@example.test' }] },
            headers: { 'Auto-Submitted': 'auto-generated', 'X-Ferrobase-Origin': 'package/notes' },
        },
    ])
    expect(await server.mail({ kind: 'invite' })).toEqual([])
    expect(await server.stats()).toEqual({ openSockets: 0, droppedMails: 0 })

    const member = await server.signIn()
    const card = await server.records.create('kinds/cards', { title: 'one', owner: member.id })
    expect(card.note).toBe('before:one')
    expect((await server.records.get('kinds/cards', card.id))?.title).toBe('one')
    expect((await server.records.update('kinds/cards', card.id, { title: 'two' })).title).toBe('two')
    await server.records.delete('kinds/cards', card.id)
    expect(await server.records.get('kinds/cards', card.id)).toBeNull()
    await expect(server.records.create('kinds/cards', { owner: member.id })).rejects.toThrow(/answered 400.*invalid_row/s)

    const device = await member.fetch('/api/push/devices', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ platform: 'android', token: 'tok-harness-1', bundle: 'org.example.app', environment: 'production' }),
    })
    expect(device.status, await device.clone().text()).toBe(200)
    const pushed = await member.fetch('/api/notes/push', { method: 'POST' })
    const sentDevice = { id: expect.any(String), user: member.id, platform: 'android', result: 'sent', reason: null, disabled: false }
    expect(await pushed.json()).toEqual({ sent: 1, failed: 0, disabled: 0, devices: [sentDevice] })
    const pushes = await server.push()
    expect(pushes.map((push) => [push.user, push.platform])).toEqual([[member.id, 'android']])

    const browser = await server.session(`${member.id.toLowerCase()}@example.test`, { cookie: true })
    expect(browser.id).toBe(member.id)
    expect(browser.setCookie).toMatch(/^__Host-fb_refresh=[^;]+; Path=\/; Secure; HttpOnly; SameSite=Strict; Max-Age=\d+$/)

    // A mail of auth goes through its queue after the answer: `mail()` settles that queue first (the default), so the reset
    // mail of the request is there with no wait in the test.
    const email = `${member.id.toLowerCase()}@example.test`
    const requested = await server.fetch('/api/auth/password/reset/request', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ email }),
    })
    expect(requested.status, await requested.clone().text()).toBe(202)
    const resets = await server.mail({ to: email, kind: 'reset' })
    expect(resets.map((mail) => mail.to)).toEqual([email])

    await server.reset()
    expect(await server.mail()).toEqual([])
})

/** R13 (a password reset by mail) for `email`; the route answers 202 also when it sends no mail. */
async function requestReset(server: TestServer, email: string): Promise<void> {
    const requested = await server.fetch('/api/auth/password/reset/request', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ email }),
    })
    expect(requested.status, await requested.clone().text()).toBe(202)
}

// Task 5c of plan test-e2e: the auth throttles are held by default (one worker is one client address), a mail that auth
// does not send is in `droppedMail()` and counted in `stats()`, and `reset({ throttles: true })` counts the throttles in the
// new database only.
it('held throttles, dropped mails and a reset that counts the throttles', async () => {
    const server = await start()
    const member = await server.signIn()
    const email = `${member.id.toLowerCase()}@example.test`
    for (let index = 0; index < 4; index += 1) await requestReset(server, email)
    expect(await server.mail({ to: email, kind: 'reset' })).toHaveLength(4)
    await requestReset(server, 'Nobody@Example.test')
    expect(await server.droppedMail()).toEqual([{ to: 'nobody@example.test', kind: 'reset', reason: 'unknown_target' }])
    expect(await server.stats()).toEqual({ openSockets: 0, droppedMails: 1 })

    await server.reset({ throttles: true })
    expect(await server.droppedMail()).toEqual([])
    const counted = `${(await server.signIn()).id.toLowerCase()}@example.test`
    for (let index = 0; index < 4; index += 1) await requestReset(server, counted)
    expect(await server.mail({ to: counted })).toHaveLength(3)
    expect(await server.droppedMail({ to: counted })).toEqual([{ to: counted, kind: 'reset', reason: 'throttled' }])

    await server.reset()
    const held = `${(await server.signIn()).id.toLowerCase()}@example.test`
    for (let index = 0; index < 4; index += 1) await requestReset(server, held)
    expect(await server.mail({ to: held })).toHaveLength(4)
})

it('stop ends the child', async () => {
    const server = await start()
    await server.stop()
    // The port is closed: the child is gone.
    await expect(server.fetch('/api/notes/ping')).rejects.toThrow()
})

it('a child that exits before its ready line rejects with its stderr', async () => {
    await expect(startServer({ app: join(root, 'no-such-app'), binary })).rejects.toThrow(/no-such-app/)
})
