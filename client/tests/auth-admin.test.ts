// The helpers `auth.admin.*` of `@ferrobase/client/auth` (plan Task 29; 1c spec sections 12.7 and 25), against
// `ferrobase-test` (tests/auth-server.ts). Each helper has one test: the happy path as a superuser (signed in just now,
// so the step-up routes pass), and `forbidden` for a member. Each wait is on an event.

import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { adminHelpers } from '../src/auth/admin.ts'
import { answerOf, type RouteRequest } from '../src/auth/http.ts'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { FerrobaseError } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, startAuthServer } from './auth-server.ts'
import { testId } from './helpers.ts'

let server: AuthServer
let root: Auth
let member: Auth
let memberId: string

beforeAll(async () => {
    server = await startAuthServer({ set: ['auth.roles=admin,member', 'auth.managerRoles=admin'] })
    const rootId = await server.createUser('root')
    const set = await server.cli(['set-superuser', '--user', rootId, '--on'])
    if (!set.ok) throw new Error(`set-superuser: ${set.error.code}`)
    memberId = await server.createUser('mark')
    root = await signedIn('root')
    member = await signedIn('mark')
})

afterAll(async () => {
    await server?.stop()
})

/** A new auth object of the test server, signed in as `name`. */
async function signedIn(name: string): Promise<Auth> {
    const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
    await auth.signIn(`${name}@example.test`, PASSWORD)
    return auth
}

/** The code of the FerrobaseError that `work` rejects with. */
async function codeOf(work: Promise<unknown>): Promise<string> {
    try {
        await work
    } catch (error) {
        if (error instanceof FerrobaseError) return error.code
        throw error
    }
    throw new Error('the call did not fail')
}

/** A new member named `name`, the target of one test. */
function target(name: string): Promise<string> {
    return server.createUser(name)
}

describe('auth.admin', () => {
    it('users: a page of the users', async () => {
        const page = await root.admin.users({ limit: 100 })
        expect(page.users.map((user) => user.id)).toContain(memberId)
        expect(page.users.find((user) => user.id === memberId)?.state).toBe('active')
        expect(await codeOf(member.admin.users())).toBe('forbidden')
    })

    it('invite: a new invited user and its token', async () => {
        const id = testId('ivy')
        const invited = await root.admin.invite({ id, email: 'ivy@example.test', role: 'member' })
        expect(invited.user.id).toBe(id)
        expect(invited.invite.token.length).toBeGreaterThan(0)
        expect(await codeOf(member.admin.invite({ id: testId('ivo'), email: 'ivo@example.test', role: 'member' }))).toBe('forbidden')
    })

    it('inviteAgain: a new invite token', async () => {
        const id = testId('ina')
        const first = await root.admin.invite({ id, email: 'ina@example.test', role: 'member' })
        const again = await root.admin.inviteAgain(id)
        expect(again.token).not.toBe(first.invite.token)
        expect(await codeOf(member.admin.inviteAgain(id))).toBe('forbidden')
    })

    it('revokeInvite: the invite token ends', async () => {
        const id = testId('rex')
        const invited = await root.admin.invite({ id, email: 'rex@example.test', role: 'member' })
        expect(await codeOf(member.admin.revokeInvite(id))).toBe('forbidden')
        await root.admin.revokeInvite(id)
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        expect(await codeOf(auth.inspectInvite(invited.invite.token))).toBe('invalid_token')
    })

    it('update: a new name', async () => {
        const id = await target('una')
        const user = await root.admin.update(id, { name: 'Una Renamed' })
        expect(user.name).toBe('Una Renamed')
        expect(await codeOf(member.admin.update(id, { name: 'Nope' }))).toBe('forbidden')
    })

    it('remove: the user goes; a superuser lists it with deleted', async () => {
        const id = await target('dora')
        expect(await codeOf(member.admin.remove(id))).toBe('forbidden')
        const heir = await target('hal')
        expect(await root.admin.remove(id, { transferTo: heir, dryRun: true })).toEqual({ reassigned: {}, packages: {}, dryRun: true })
        expect((await root.admin.users({ limit: 100 })).users.map((user) => user.id)).toContain(id)
        expect(await root.admin.remove(id, { transferTo: heir, options: { note: 'left' } })).toEqual({ reassigned: {}, packages: {}, dryRun: false })
        const page = await root.admin.users({ limit: 100 })
        expect(page.users.map((user) => user.id)).not.toContain(id)
        const deleted = await root.admin.users({ limit: 100, deleted: true })
        expect(deleted.users.every((user) => user.state === 'deleted')).toBe(true)
        expect(deleted.users.find((user) => user.id === id)?.state).toBe('deleted')
        expect(deleted.users.map((user) => user.id)).not.toContain(memberId)
    })

    it('remove: a bad target is refused, and the error detail reaches the caller', async () => {
        const id = await target('ike')
        expect(await codeOf(root.admin.remove(id, { transferTo: id }))).toBe('transfer_target_invalid')
        // An options value over 4096 bytes is refused before the delete.
        expect(await codeOf(root.admin.remove(id, { options: { a: 'x'.repeat(5000) } }))).toBe('invalid_request')
        expect((await root.admin.users({ limit: 100 })).users.map((user) => user.id)).toContain(id)
    })

    it('deleteAccount: a dry run, then the account goes and the auth object is signed out', async () => {
        await target('sam')
        const sam = await signedIn('sam')
        expect(await sam.deleteAccount({ dryRun: true })).toEqual({ reassigned: {}, packages: {}, dryRun: true })
        expect(sam.state).toBe('signedIn')
        expect(await sam.deleteAccount({ options: { why: 'moving on' } })).toEqual({ reassigned: {}, packages: {}, dryRun: false })
        expect(sam.state).toBe('signedOut')
        expect(await codeOf(signedIn('sam'))).toBe('invalid_credentials')
    })
})

describe('auth.admin.remove requests (plan offboard, D4)', () => {
    const answer = { reassigned: {}, packages: {}, dryRun: false }

    /** The helpers over a fake bearer call that keeps each request. */
    function recorded(): { helpers: ReturnType<typeof adminHelpers>; requests: RouteRequest[] } {
        const requests: RouteRequest[] = []
        const helpers = adminHelpers(async (request) => {
            requests.push(request)
            return answer
        })
        return { helpers, requests }
    }

    it('remove sends transferTo as a query', async () => {
        const { helpers, requests } = recorded()
        await helpers.remove('u 1', { transferTo: 'u2', dryRun: true, options: { keep: true } })
        expect(requests).toEqual([{ method: 'DELETE', path: '/admin/users/u%201?transferTo=u2&dryRun=true', body: { options: { keep: true } } }])
    })

    it('remove without options sends no query', async () => {
        const { helpers, requests } = recorded()
        expect(await helpers.remove('u1')).toEqual(answer)
        expect(requests).toEqual([{ method: 'DELETE', path: '/admin/users/u1', body: undefined }])
    })

    it('the error detail reaches the caller', async () => {
        const detail = { package: 'mail', reason: 'mail_target_guest', message: 'the heir is a guest' }
        const body = JSON.stringify({ error: { code: 'offboard_refused', message: 'refused', detail } })
        const error = await answerOf(new Response(body, { status: 409 })).catch((caught: unknown) => caught)
        expect(error).toBeInstanceOf(FerrobaseError)
        expect((error as FerrobaseError).code).toBe('offboard_refused')
        expect((error as FerrobaseError).detail).toEqual(detail)
        const plain = await answerOf(new Response(JSON.stringify({ error: { code: 'conflict', message: 'no' } }), { status: 409 })).catch(
            (caught: unknown) => caught
        )
        expect((plain as FerrobaseError).detail).toBeUndefined()
    })

    it('passwordResetLink: a reset token', async () => {
        const id = await target('pia')
        const reset = await root.admin.passwordResetLink(id)
        expect(reset.token.length).toBeGreaterThan(0)
        expect(reset.expiresAt).toBeGreaterThan(0)
        expect(await codeOf(member.admin.passwordResetLink(id))).toBe('forbidden')
    })

    it('resetMfa: the sessions of the user end', async () => {
        await target('mona')
        const mona = await signedIn('mona')
        const id = mona.user?.id ?? ''
        expect(await codeOf(member.admin.resetMfa(id))).toBe('forbidden')
        await root.admin.resetMfa(id)
        expect(await codeOf(mona.listSessions())).toBe('session_ended')
    })

    it('signOut: the sessions of the user end', async () => {
        await target('otis')
        const otis = await signedIn('otis')
        const id = otis.user?.id ?? ''
        expect(await codeOf(member.admin.signOut(id))).toBe('forbidden')
        await root.admin.signOut(id)
        expect(await codeOf(otis.listSessions())).toBe('session_ended')
    })

    it('events: the events of one user', async () => {
        const page = await root.admin.events({ user: memberId, event: 'sign_in' })
        expect(page.events.length).toBeGreaterThan(0)
        expect(page.events.every((event) => event.event === 'sign_in')).toBe(true)
        expect(await codeOf(member.admin.events())).toBe('forbidden')
    })

    it('events: a manager reads a managed member from a time on', async () => {
        await server.createUser('mavis', 'admin')
        const manager = await signedIn('mavis')
        const id = await target('nell')
        await (await signedIn('nell')).signOut()
        await server.advanceClock(1000)
        const since = await server.advanceClock(0)
        await signedIn('nell')
        const all = await manager.admin.events({ user: id })
        expect(all.events.some((event) => event.at < since)).toBe(true)
        const page = await manager.admin.events({ user: id, since })
        expect(page.events.map((event) => event.event)).toContain('sign_in')
        expect(page.events.every((event) => event.user === id && event.at >= since)).toBe(true)
        expect(await codeOf(member.admin.events({ user: id, since }))).toBe('forbidden')
    })

    it('settings and updateSettings: requireMfa', async () => {
        expect(await root.admin.settings()).toEqual({ requireMfa: false })
        expect(await codeOf(member.admin.settings())).toBe('forbidden')
        expect(await root.admin.updateSettings({ requireMfa: false })).toEqual({ requireMfa: false })
        expect(await codeOf(member.admin.updateSettings({ requireMfa: false }))).toBe('forbidden')
    })

    it('providers, setProvider and removeProvider: a github row (plan Task 36)', async () => {
        const args = { kind: 'github', name: 'GitHub', clientId: 'client-gh', clientSecret: 'a client secret', enabled: true } as const
        expect(await codeOf(member.admin.setProvider('gh', args))).toBe('forbidden')
        const set = await root.admin.setProvider('gh', args)
        expect(set).toEqual({ id: 'gh', kind: 'github', name: 'GitHub', issuer: 'https://github.com', clientId: 'client-gh', scopes: '', enabled: true })
        const off = await root.admin.setProvider('gh', { ...args, enabled: false }, { force: true })
        expect(off.enabled).toBe(false)
        expect((await root.admin.providers()).map((row) => row.id)).toEqual(['gh'])
        expect(JSON.stringify(await root.admin.providers())).not.toContain('a client secret')
        expect(await codeOf(member.admin.providers())).toBe('forbidden')
        expect(await codeOf(member.admin.removeProvider('gh'))).toBe('forbidden')
        await root.admin.removeProvider('gh', { force: true })
        expect(await root.admin.providers()).toEqual([])
        expect(await codeOf(root.admin.removeProvider('gh'))).toBe('not_found')
    })
})
