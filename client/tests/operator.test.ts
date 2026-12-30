// The module `@ferrobase/client/operator` against `ferrobase-test` (tests/auth-server.ts). A session calls with
// `auth.fetch`, a script with an API token. A run comes from the test route `_test/runs`, as no function makes one yet.

import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { FerrobaseError } from '../src/index.ts'
import {
    createOperator,
    GRANT_REASONS,
    type Operator,
    type OperatorMe,
    type OperatorOptions,
    type OperatorSetting,
    SETTING_ERRORS,
} from '../src/operator.ts'
import { type AuthServer, memoryStorage, PASSWORD, startAuthServer } from './auth-server.ts'

/** The seven groups of a superuser. */
const ALL_GROUPS = ['packages', 'grants', 'backups', 'restore', 'settings:*', 'secrets:*', 'mfa']
/** The life of a step-up proof with the default `auth.stepUpMinutes`, and a little more. */
const STALE_MS = 11 * 60_000

let server: AuthServer
let root: Auth
let rootOperator: Operator
let memberOperator: Operator
let rootId: string
let token: string

beforeAll(async () => {
    server = await startAuthServer({ set: ['auth.roles=owner,member', 'operator.permissions={"member":["backups"]}'] })
    rootId = await server.createUser('root')
    const set = await server.cli(['set-superuser', '--user', rootId, '--on'])
    if (!set.ok) throw new Error(`set-superuser: ${set.error.code}`)
    await server.createUser('mark')
    root = await signedIn('root')
    rootOperator = createOperator({ fetch: root.fetch })
    memberOperator = createOperator({ fetch: (await signedIn('mark')).fetch })
    const made = await server.cli(['api-token', 'create', '--user', rootId, '--scope', 'read', '--scope', 'admin', '--expires-in-days', '1'])
    if (!made.ok || typeof made.result.token !== 'string') throw new Error('no API token')
    token = made.result.token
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

/** A `fetch` with the bearer `bearer`, as a script has. */
function bearerFetch(bearer: string): OperatorOptions['fetch'] {
    return (input, init) => {
        const headers = new Headers(init?.headers)
        headers.set('authorization', `Bearer ${bearer}`)
        return fetch(`${server.url}${input}`, { ...init, headers })
    }
}

/** The entry of `key` in the settings that `operator` reads. */
async function settingOf(operator: Operator, key: string): Promise<OperatorSetting | undefined> {
    return (await operator.settings()).keys.find((each) => each.key === key)
}

/** The FerrobaseError that `work` rejects with. */
async function errorOf(work: Promise<unknown>): Promise<FerrobaseError> {
    try {
        await work
    } catch (error) {
        if (error instanceof FerrobaseError) return error
        throw error
    }
    throw new Error('the call did not fail')
}

async function codeOf(work: Promise<unknown>): Promise<string> {
    return (await errorOf(work)).code
}

/** Writes a run by the test route: a new one, or a change of the run `id`. */
async function testRun(body: object, id?: string): Promise<{ id: string; rev: number }> {
    const path = `/api/ferrobase/v1/operator/_test/runs${id === undefined ? '' : `/${id}`}`
    const response = await root.fetch(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) })
    if (!response.ok) throw new Error(`the test run route answered ${response.status}`)
    return (await response.json()) as { id: string; rev: number }
}

describe('operator', () => {
    it('me gives the groups and the proof', async () => {
        const me = await rootOperator.me()
        expect(me.user).toEqual({ id: rootId, role: 'member', superuser: true })
        expect(new Set(me.groups)).toEqual(new Set(ALL_GROUPS))
        expect(typeof me.stepUp.validUntil).toBe('number')
        expect(me.grant).toBeNull()
        expect((await memberOperator.me()).groups).toEqual(['backups'])
    })

    it('a member is forbidden on packages', async () => {
        expect(await codeOf(memberOperator.packages())).toBe('forbidden')
    })

    it('packages gives the live set, its grants and its operations', async () => {
        const live = await rootOperator.packages()
        expect(typeof live.server.version).toBe('string')
        expect(live.build.server.version).toBe(live.server.version)
        const page = await rootOperator.packageOps({ limit: 1 })
        expect(Array.isArray(page.ops)).toBe(true)
        expect(page).toHaveProperty('next')
        const first = live.packages[0]
        if (first !== undefined) {
            const shown = await rootOperator.packageGrants(first.name)
            expect(shown.package).toBe(first.name)
            expect(shown.grants).toEqual(first.grants.granted)
        }
        expect(await codeOf(rootOperator.packageGrants('@none/here'))).toBe('package_not_installed')
    })

    it('mfa and the backup lists answer', async () => {
        expect(await rootOperator.mfa()).toEqual({ requireMfa: false })
        expect(Array.isArray((await rootOperator.backups('pre-migration')).sets)).toBe(true)
        expect(Array.isArray((await memberOperator.backups()).sets)).toBe(true)
    })

    it('settings shows the api section', async () => {
        const { keys } = await rootOperator.settings()
        const stepUp = keys.find((key) => key.key === 'api.tokenStepUp')
        // A superuser in a session writes it; a token does not.
        expect(stepUp).toMatchObject({ value: 'required', secret: false, writable: true, lock: null })
        const script = createOperator({ fetch: bearerFetch(token) })
        expect(await settingOf(script, 'api.tokenStepUp')).toMatchObject({ writable: false, lock: null })
    })

    it('a grant works for a token, and its reason shows', async () => {
        const grant = await rootOperator.createGrant({ group: 'backups', singleUse: true })
        const script = createOperator({ fetch: bearerFetch(token) })
        const me = await script.withGrant(grant.grant).me()
        expect(me.grant).toEqual({ id: grant.id, group: 'backups', fn: null, expiresAt: grant.expiresAt })
        expect(me.stepUp.validUntil).toBeNull()
        expect((await script.me()).grant).toBeNull()
        await rootOperator.revokeGrant(grant.id)
        const refused = await errorOf(createOperator({ fetch: bearerFetch(token), grant: grant.grant }).me())
        expect(refused.code).toBe('reauth_required')
        expect(refused.reason).toBe('grant_revoked')
        expect(GRANT_REASONS.has('grant_revoked')).toBe(true)
        expect(refused.message).not.toContain(grant.grant)
    })

    it('a grant that no header can hold is not in the error', async () => {
        const script = createOperator({ fetch: bearerFetch(token), grant: 'fb_grant_hidden\nvalue' })
        const refused = await errorOf(script.me())
        expect(refused.code).toBe('invalid_request')
        expect(refused.message).not.toContain('hidden')
    })

    it('a grant with a space is refused, not trimmed', async () => {
        const script = createOperator({ fetch: bearerFetch(token), grant: ' fb_grant_hidden ' })
        const refused = await errorOf(script.me())
        expect(refused.code).toBe('invalid_request')
        expect(refused.message).not.toContain('hidden')
    })

    it('grants lists and revokes', async () => {
        const first = await rootOperator.createGrant({ group: 'restore', fn: 'run', minutes: 1 })
        const second = await rootOperator.createGrant({ group: 'mfa' })
        const listed = await rootOperator.grants()
        expect(new Set(listed.map((grant) => grant.id))).toEqual(new Set([first.id, second.id]))
        expect(listed.find((grant) => grant.id === first.id)).toMatchObject({ group: 'restore', fn: 'run', singleUse: false })
        await rootOperator.revokeGrant(first.id)
        await rootOperator.revokeGrant(second.id)
        expect(await rootOperator.grants()).toEqual([])
        expect(await codeOf(rootOperator.revokeGrant(first.id))).toBe('not_found')
    })

    it('runs: the run, a read with since and the list', async () => {
        expect(await codeOf(rootOperator.run('01J0000000000000000000000'))).toBe('not_found')
        const begun = await testRun({ group: 'backups', fn: 'now', state: 'running' })
        const run = await rootOperator.run(begun.id)
        expect(run).toMatchObject({ id: begun.id, group: 'backups', fn: 'now', state: 'running', rev: 1 })
        const waiting = rootOperator.run(begun.id, { since: run.rev })
        await testRun({ state: 'done' }, begun.id)
        expect(await waiting).toMatchObject({ state: 'done', rev: 2 })
        const page = await rootOperator.runs({ group: 'backups', limit: 1 })
        expect(page.runs.map((each) => each.id)).toEqual([begun.id])
        expect((await rootOperator.runs({ before: begun.id })).runs).toEqual([])
    })

    it('run does not start with an aborted signal', async () => {
        const begun = await testRun({ group: 'backups', fn: 'now' })
        const stop = new AbortController()
        stop.abort()
        await expect(rootOperator.run(begun.id, { since: begun.rev, signal: stop.signal })).rejects.toMatchObject({ name: 'AbortError' })
    })

    it('an answer of another form is invalid_message', async () => {
        const wrong = createOperator({ fetch: async () => new Response('{}', { status: 200 }) })
        const calls = [
            wrong.me(),
            wrong.packages(),
            wrong.packageOps(),
            wrong.packageGrants('notes'),
            wrong.backups(),
            wrong.settings(),
            wrong.mfa(),
            wrong.createGrant({ group: 'mfa' }),
            wrong.grants(),
            wrong.revokeGrant('a'),
            wrong.run('a'),
            wrong.runs(),
            wrong.setSetting('backup.keep', 9),
            wrong.removeSetting('backup.keep'),
            wrong.setRequireMfa(true),
        ]
        expect(await Promise.all(calls.map(codeOf))).toEqual(calls.map(() => 'invalid_message'))
        const text = createOperator({ fetch: async () => new Response('<html>', { status: 502 }) })
        expect(await codeOf(text.me())).toBe('invalid_message')
    })

    it('a superuser writes and removes a setting', async () => {
        await root.reauth({ password: PASSWORD })
        const written = await rootOperator.setSetting('backup.keep', 9)
        expect(written).toEqual({ key: 'backup.keep', value: 9, source: 'database', appliesAt: 'restart', pending: true, dryRun: false })
        const entry = await settingOf(rootOperator, 'backup.keep')
        expect(entry).toMatchObject({ writable: true, lock: null, pending: true, stored: { value: 9, updatedBy: rootId, ignored: false } })
        const removed = await rootOperator.removeSetting('backup.keep')
        expect(removed).toMatchObject({ key: 'backup.keep', removed: true, appliesAt: 'restart', pending: false, dryRun: false })
        expect((await settingOf(rootOperator, 'backup.keep'))?.stored).toBeNull()
    })

    it('a dry run changes nothing', async () => {
        const written = await rootOperator.setSetting('upgrades.auto', 'on', { dryRun: true })
        expect(written).toMatchObject({ key: 'upgrades.auto', value: 'on', dryRun: true })
        expect(await settingOf(rootOperator, 'upgrades.auto')).toMatchObject({ value: 'off', stored: null })
        expect(await rootOperator.removeSetting('backup.keep', { dryRun: true })).toMatchObject({ removed: false, dryRun: true })
        expect(await rootOperator.setRequireMfa(true, { dryRun: true })).toEqual({ requireMfa: true, dryRun: true })
        expect(await rootOperator.mfa()).toEqual({ requireMfa: false })
    })

    it('a deployment value is set_by_deployment', async () => {
        const deployed = await startAuthServer({ set: ['backup.keep=3'] })
        try {
            const id = await deployed.createUser('root')
            const set = await deployed.cli(['set-superuser', '--user', id, '--on'])
            if (!set.ok) throw new Error(`set-superuser: ${set.error.code}`)
            const auth = createAuth({ url: deployed.url, storage: memoryStorage(), plainStorage: memoryStorage() })
            await auth.signIn('root@example.test', PASSWORD)
            const operator = createOperator({ fetch: auth.fetch })
            const refused = await errorOf(operator.setSetting('backup.keep', 9))
            expect(refused.code).toBe('set_by_deployment')
            expect(SETTING_ERRORS.has(refused.code)).toBe(true)
            expect(await codeOf(operator.removeSetting('backup.keep'))).toBe('set_by_deployment')
            expect(await settingOf(operator, 'backup.keep')).toMatchObject({ value: 3, lock: 'deployment', writable: false })
        } finally {
            await deployed.stop()
        }
    })

    it('an unknown key is unknown_setting', async () => {
        expect(await codeOf(rootOperator.setSetting('nope.key', 1))).toBe('unknown_setting')
        // The key is one path segment: a slash in it does not make another route.
        expect(await codeOf(rootOperator.setSetting('nope/key', 1))).toBe('invalid_request')
        expect(await codeOf(rootOperator.setSetting('operator.permissions', '{}'))).toBe('setting_not_writable')
        const bad = await errorOf(rootOperator.setSetting('backup.keep', 'many'))
        expect(bad.code).toBe('invalid_value')
        expect(bad.message).toContain('backup.keep')
    })

    it('the setup question turns automatic upgrades on', async () => {
        const answers = [
            await rootOperator.setSetting('upgrades.auto', 'on'),
            await rootOperator.setSetting('upgrades.window', '02:00-04:00'),
            await rootOperator.setSetting('upgrades.timeZone', 'Europe/Berlin'),
        ]
        expect(answers.map((each) => each.appliesAt)).toEqual(['now', 'now', 'now'])
        expect(await settingOf(rootOperator, 'upgrades.auto')).toMatchObject({ value: 'on', source: 'database', pending: false })
    })

    it('requireMfa is written', async () => {
        expect(await rootOperator.setRequireMfa(true)).toEqual({ requireMfa: true, dryRun: false })
        expect(await rootOperator.mfa()).toEqual({ requireMfa: true })
        // Off again: the tests below sign in with a password only.
        await rootOperator.setRequireMfa(false)
    })

    // Last: it moves the clock of the server past the proof of each session.
    it('a stale proof needs a new step-up for a grant', async () => {
        await server.advanceClock(STALE_MS)
        expect((await rootOperator.me()).stepUp.validUntil).toBeNull()
        expect(await codeOf(rootOperator.createGrant({ group: 'mfa' }))).toBe('reauth_required')
        await root.reauth({ password: PASSWORD })
        const grant = await rootOperator.createGrant({ group: 'mfa' })
        expect(grant.grant.startsWith('fb_grant_')).toBe(true)
    })
})

/** The types that must not compile. `tsc --noEmit` checks them; no test calls this. */
export function rejected(operator: Operator, me: OperatorMe, entry: OperatorSetting): void {
    // @ts-expect-error: each field of a setting is read-only
    entry.lock = null
    // @ts-expect-error: requireMfa is a boolean
    void operator.setRequireMfa('yes')
    // @ts-expect-error: not an operator group
    void operator.createGrant({ group: 'nope' })
    // @ts-expect-error: each type of an answer is read-only
    me.groups = []
}
