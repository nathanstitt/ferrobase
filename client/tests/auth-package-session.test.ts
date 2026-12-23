// A session that a package route started (the package-sessions design, R17 and R20): `auth.adoptSession` signs in with
// the answer of the route, and `TestServer.adopt` and `TestServer.fetch(…, { origin: true })` of
// `@ferrobase/client/testing` act as that session. The package `visit` of the fixture has the capability `sessions`: a
// route that starts a session after an email-proof code, and a route that starts one for its seeded demo user.
//
// The native path sends its requests with `node:http`: the `fetch` of Node sends `Sec-Fetch-Mode`, which marks a browser,
// and a browser start needs the app's `Origin`.
import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { request } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { createAuth } from '../src/auth/index.ts'
import type { SessionAnswer } from '../src/auth/http.ts'
import { type Connection, connect, FerrobaseError } from '../src/index.ts'
import { startServer, type TestServer } from '../src/testing.ts'
import { type AuthServer, memoryStorage, startAuthServer } from './auth-server.ts'
import { untilEvent } from './helpers.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'release/ferrobase')

/** The roles of both servers: `guest` and `member` are roles that the capability may give (not a manager, not the first). */
const ROLES = { 'auth.roles': 'owner,admin,member,guest', 'auth.managerRoles': 'admin', 'auth.firstRole': 'owner' }
const ROLE_ENV: Record<string, string> = {
    FERROBASE_AUTH_ROLES: ROLES['auth.roles'],
    FERROBASE_AUTH_MANAGER_ROLES: ROLES['auth.managerRoles'],
    FERROBASE_AUTH_FIRST_ROLE: ROLES['auth.firstRole'],
}

let root = ''
let app = ''
let web = ''
// The test server of the harness (seeded: the demo user), and the auth server whose mails a test reads.
let server: TestServer
let mailed: AuthServer
const connections: Connection[] = []

// The app: a copy of the example copy of tests/global-setup.ts with the package `visit` of the fixture, its types and its web
// build.
beforeAll(async () => {
    root = mkdtempSync(join(tmpdir(), 'ferrobase-sessions-'))
    app = join(root, 'app')
    web = join(root, 'web')
    const source = process.env.FERROBASE_TEST_APP
    if (source === undefined) throw new Error('FERROBASE_TEST_APP is not set: run the tests with vitest')
    cpSync(source, app, { recursive: true, filter: (path) => !path.endsWith('/node_modules') })
    symlinkSync(join(source, 'node_modules'), join(app, 'node_modules'))
    cpSync(join(import.meta.dirname, 'fixtures/sessions/packages/visit'), join(app, 'packages/visit'), { recursive: true })
    execFileSync(binary, ['types', '--app', app], { stdio: ['ignore', 'ignore', 'inherit'] })
    execFileSync(binary, ['build', '--app', app, '--out', web], { stdio: ['ignore', 'ignore', 'inherit'] })
    // The child takes the environment at its spawn.
    const before = Object.fromEntries(Object.keys(ROLE_ENV).map((name) => [name, process.env[name]]))
    Object.assign(process.env, ROLE_ENV)
    try {
        server = await startServer({ app, prebuilt: web, binary })
    } finally {
        for (const [name, value] of Object.entries(before)) {
            if (value === undefined) Reflect.deleteProperty(process.env, name)
            else process.env[name] = value
        }
    }
    mailed = await startAuthServer({ app, set: Object.entries(ROLES).map(([key, value]) => `${key}=${value}`) })
})

afterAll(async () => {
    for (const connection of connections.splice(0)) connection.close()
    await server?.stop()
    await mailed?.stop()
    rmSync(root, { recursive: true, force: true })
})

/** A POST of `body` as JSON to `path` with `node:http`: no `Origin` and no fetch metadata, as a native app sends it. */
function nativePost(url: string, path: string, body: unknown): Promise<{ status: number; body: unknown; cookies: string[] }> {
    return new Promise((resolvePost, rejectPost) => {
        const text = JSON.stringify(body)
        const sent = request(new URL(path, url), { method: 'POST', headers: { 'content-type': 'application/json', 'content-length': Buffer.byteLength(text) } }, (response) => {
            const chunks: Buffer[] = []
            response.on('data', (chunk: Buffer) => chunks.push(chunk))
            response.on('end', () => {
                const answer = Buffer.concat(chunks).toString('utf8')
                const cookies = response.headers['set-cookie'] ?? []
                resolvePost({ status: response.statusCode ?? 0, body: answer === '' ? null : JSON.parse(answer), cookies })
            })
            response.on('error', rejectPost)
        })
        sent.on('error', rejectPost)
        sent.end(text)
    })
}

/** The session answer of a route call that must answer 200. */
function answerOf(posted: { status: number; body: unknown }): SessionAnswer {
    expect(posted.status, JSON.stringify(posted.body)).toBe(200)
    return posted.body as SessionAnswer
}

function untilReady(connection: Connection): Promise<void> {
    return untilEvent((listener) => connection.onReady?.(listener) ?? (() => {}), () => connection.status() === 'open')
}

/** A demo session of the seeded demo user, by the native path: the answer has a refresh token. */
async function demoAnswer(): Promise<SessionAnswer> {
    const visitor = await server.signInAs('visitor@example.test')
    return answerOf(await nativePost(server.url, '/api/visit/demo', { user: visitor.id }))
}

describe('a session of the kind package', () => {
    it('the native path: a proof, a start, then adoptSession signs in, and the socket and R6 show the kind package', async () => {
        const email = 'pat@example.test'
        const issued = await nativePost(mailed.url, '/api/visit/issue', { email })
        expect(issued.status, JSON.stringify(issued.body)).toBe(200)
        const { id } = issued.body as { id: string }
        const code = (await mailed.lastMail(email)).text.replace(/\D/g, '')
        const answer = answerOf(await nativePost(mailed.url, '/api/visit/start', { id, code, email }))
        expect(answer.session).toMatchObject({ kind: 'package', package: 'visit', reason: 'sign in by mail', mfa: false, provedAt: 0 })
        expect(answer.refreshToken).toEqual(expect.any(String))

        const storage = memoryStorage()
        const auth = createAuth({ url: mailed.url, storage, plainStorage: memoryStorage() })
        await auth.adoptSession(answer)
        expect([auth.state, auth.user?.email, auth.session?.kind]).toEqual(['signedIn', email, 'package'])
        // As a sign-in does: the refresh token of the native answer is in the store.
        expect([...storage.values.values()]).toContain(answer.refreshToken)

        const connection = connect({ url: mailed.wsUrl, auth })
        connections.push(connection)
        await untilReady(connection)
        expect(connection.auth).toEqual({ kind: 'package', mfa: false, scopes: null, package: 'visit', reason: 'sign in by mail' })
        const me = (await (await auth.fetch('/api/auth/me')).json()) as { session: { kind: string; package: string | null } }
        expect([me.session.kind, me.session.package]).toEqual(['package', 'visit'])

        // R2: a package session cannot change the password.
        const refused = await auth.changePassword('a new password of the visitor').then(
            () => null,
            (error: unknown) => error
        )
        expect(refused).toBeInstanceOf(FerrobaseError)
        expect((refused as FerrobaseError).code).toBe('not_allowed')
    })

    it('the demo path: a start with no proof for the demo user, then adopt and adoptSession sign in', async () => {
        const answer = await demoAnswer()
        expect(answer.session).toMatchObject({ kind: 'package', package: 'visit', reason: 'demo visit' })
        const adopted = server.adopt(answer)
        expect([adopted.id, adopted.token]).toEqual([answer.user.id, answer.accessToken])
        const me = (await (await adopted.fetch('/api/auth/me')).json()) as { session: { kind: string; reason: string | null } }
        expect([me.session.kind, me.session.reason]).toEqual(['package', 'demo visit'])
        const renewed = await adopted.refresh()
        expect([renewed.answer.session.id, renewed.answer.session.kind]).toEqual([answer.session.id, 'package'])

        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        await auth.adoptSession((await demoAnswer()) as SessionAnswer)
        expect([auth.state, auth.session?.kind, auth.session?.package]).toEqual(['signedIn', 'package', 'visit'])
    })

    it('the browser path: a start with the app Origin gets the refresh cookie and no refresh token', async () => {
        const visitor = await server.signInAs('visitor@example.test')
        const init = { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ user: visitor.id }) }
        const response = await server.fetch('/api/visit/demo', { ...init, origin: true })
        const body = (await response.json()) as SessionAnswer
        expect(response.status, JSON.stringify(body)).toBe(200)
        expect(response.headers.getSetCookie().some((cookie) => cookie.startsWith('__Host-fb_refresh='))).toBe(true)
        expect(body.refreshToken).toBeUndefined()
        expect(body.session.kind).toBe('package')
        // The positive control of the Origin: the fetch of Node with no Origin is a browser with no Origin.
        const refused = await server.fetch('/api/visit/demo', init)
        expect(refused.status).toBe(403)
        expect(refused.headers.getSetCookie()).toEqual([])
        await expect(server.adopt(body).refresh()).rejects.toThrow(/no refresh token/)
    })

    it('adoptSession and adopt refuse an answer of another shape', async () => {
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        const pending = { pending: { token: 't', purpose: 'mfa_verify', expiresAt: 0 } }
        await expect(auth.adoptSession(pending as unknown as SessionAnswer)).rejects.toThrow(TypeError)
        await expect(auth.adoptSession({ accessToken: 'a' } as unknown as SessionAnswer)).rejects.toThrow(TypeError)
        expect(auth.state).not.toBe('signedIn')
        expect(() => server.adopt(pending as unknown as SessionAnswer)).toThrow(TypeError)
        // The message names the field, and never prints the answer: it holds live tokens.
        const secret = 'fb_rt_a-live-secret'
        const noSession = { accessToken: secret, expiresAt: 0, refreshToken: secret, user: { id: 'u' } }
        const runs: (() => unknown)[] = [() => server.adopt(noSession as unknown as SessionAnswer), () => auth.adoptSession(noSession as unknown as SessionAnswer)]
        for (const run of runs) {
            const thrown = await Promise.resolve()
                .then(run)
                .then(
                    () => null,
                    (error: unknown) => error
                )
            expect(thrown).toBeInstanceOf(TypeError)
            expect((thrown as TypeError).message).toContain('session.id')
            expect((thrown as TypeError).message).not.toContain(secret)
        }
    })
})
