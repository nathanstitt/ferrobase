// The operator functions of an app (README "Operator functions for an app"): typed calls of the routes below
// `/api/ferrobase/v1/operator/`. Each call gives the route's answer, or throws a FerrobaseError with the route's code.
// For a step-up grant that does not pass, `reason` of the error is one of `GRANT_REASONS`.
//
// The module stores and logs no grant text. It keeps the grant of `createOperator` or `withGrant` in memory only, and it
// sends it only in the header `X-Ferrobase-Step-Up`.

import type { BuildIdentity } from './build-identity.ts'
import { FerrobaseError } from './protocol.ts'

export interface OperatorOptions {
    /** A `fetch` that adds a bearer and takes a path of the server: `auth.fetch`, or one with an API token. */
    fetch(input: string, init?: RequestInit): Promise<Response>
    /** The step-up grant of an API token. Each request sends it. */
    grant?: string
}

export type OperatorGroupName = 'packages' | 'grants' | 'backups' | 'restore' | 'mfa' | `settings:${string}` | `secrets:${string}`

/** The `reason` values of a `reauth_required` that a step-up grant, or the lack of one, causes. */
export const GRANT_REASONS: ReadonlySet<string> = new Set([
    'grant_missing',
    'grant_unknown',
    'grant_other_user',
    'grant_other_scope',
    'grant_expired',
    'grant_used',
    'grant_revoked',
    'grant_ended',
    'session_only',
])

/** The answer of `GET me`. Times are in milliseconds. */
export interface OperatorMe {
    readonly user: { readonly id: string; readonly role: string; readonly superuser: boolean }
    readonly groups: readonly OperatorGroupName[]
    /** `validUntil` is the end of the step-up proof of a session; `null` when it is stale, and for an API token. */
    readonly stepUp: { readonly validUntil: number | null }
    /** The scope of the grant of an API token; `null` with no grant. */
    readonly grant: {
        readonly id: string
        readonly group: OperatorGroupName
        readonly fn: string | null
        readonly expiresAt: number
    } | null
}

/** What a package asks for, or has. */
export interface Capabilities {
    readonly fetch: readonly string[]
    readonly sql: boolean
    readonly listen: readonly string[]
}

export interface OperatorPackage {
    readonly name: string
    readonly version: string
    readonly origin: 'app' | 'operator'
    readonly kind: 'js' | 'rust'
    /** Where the package is from. */
    readonly source: Readonly<Record<string, unknown>>
    readonly grants: { readonly asked: Capabilities; readonly granted: Capabilities }
    /** The state of a Rust package; `null` for another package. */
    readonly state: 'active' | 'inactive' | null
}

export interface OperatorPackages {
    readonly packages: readonly OperatorPackage[]
    /** The build of the server code. */
    readonly build: BuildIdentity
    readonly server: { readonly version: string }
}

export interface PackageOp {
    readonly id: string
    readonly kind: 'install' | 'upgrade' | 'downgrade' | 'uninstall' | 'base_set'
    readonly plan: unknown
    readonly state: 'planned' | 'running' | 'done' | 'done_with_errors' | 'failed' | 'interrupted'
    readonly error: unknown
    readonly backup: unknown
    readonly startedAt: number
    readonly endedAt: number | null
    readonly actor: string
    readonly step: string | null
}

export interface PackageGrants {
    readonly package: string
    readonly kind: 'js' | 'rust'
    readonly origin: 'app' | 'operator'
    readonly capabilities: Capabilities
    readonly grants: Capabilities
    readonly grantedBy: 'app' | 'operator' | 'binary'
}

export interface BackupSet {
    readonly id: string
    readonly kind: string
    /** When the set was made, in milliseconds. */
    readonly at: number
    readonly bytes: number
    readonly blobs: number
}

/**
 * Why no caller can write a key: the deployment (a flag, the environment, `.env` or the configuration file) sets it, the
 * supervisor or the plan of a router sets it, or the key is not writable. `null` when there is no lock: an entry can
 * then still have `writable: false`, because this caller cannot write the key.
 */
export type SettingLock = null | 'deployment' | 'supervisor' | 'notAllowed'

/** The value of a key in the database. */
export interface StoredSetting {
    /**
     * `null` for a secret, for a sensitive key that this caller cannot write, and for a row of a gone key that also has a
     * stored secret.
     */
    readonly value: unknown
    readonly updatedAt: number
    readonly updatedBy: string | null
    /**
     * True for a value that the start did not use. `removeSetting` of a caller with the groups of the key removes it, also
     * when `writable` is false (an endpoint key under a secret of the deployment). It stays refused when the deployment
     * sets the key itself, and for a known key that is not on the allowlist.
     */
    readonly ignored: boolean
}

export interface OperatorSetting {
    readonly key: string
    /** `null` for a secret, for a sensitive key that this caller cannot write, and for a row of a gone key. */
    readonly value: unknown
    readonly secret: boolean
    readonly set: boolean
    readonly source: 'flag' | 'supervisor' | 'env' | 'dotenv' | 'file' | 'packageJson' | 'database' | 'default'
    /** True when this caller can write the key. */
    readonly writable: boolean
    readonly lock: SettingLock
    readonly stored: StoredSetting | null
    /** True when a restart is necessary for the stored values. */
    readonly pending: boolean
    readonly appliesAt: 'restart' | 'now'
}

/** The answer of `setSetting`. */
export interface SettingWritten {
    readonly key: string
    /** Not there for a secret. */
    readonly value?: unknown
    /** The source in use after the write. */
    readonly source: OperatorSetting['source']
    readonly appliesAt: 'now' | 'restart'
    readonly pending: boolean
    readonly dryRun: boolean
}

/** The answer of `removeSetting`. */
export interface SettingRemoved extends Omit<SettingWritten, 'value'> {
    /** True when there was a stored value. */
    readonly removed: boolean
}

/** The codes of a refused write of a setting, besides those of each operator call (such as `forbidden`). */
export const SETTING_ERRORS: ReadonlySet<string> = new Set([
    'unknown_setting',
    'setting_not_writable',
    'set_by_deployment',
    'settings_supervised',
    'shard_level_key',
    'package_ops_supervised',
    'invalid_value',
])

/** What the automatic upgrade did to get the old versions back after a failure. */
export type WayBack =
    | { readonly kind: 'notNeeded' }
    | { readonly kind: 'downgraded'; readonly operation: string }
    | { readonly kind: 'manual'; readonly code?: string; readonly preMigrationSet: string | null }
    | { readonly kind: 'notRun'; readonly code: string }

/** The `result` of a run with `fn` `auto_upgrade`. */
export interface AutoUpgradeResult {
    readonly packages: readonly { readonly name: string; readonly from: string; readonly to: string }[]
    /** The id of the package operation; `null` when none started. */
    readonly operation: string | null
    readonly wayBack: WayBack | null
    /** The packages that the upgrade did not take, with the reason of each. */
    readonly leftOut?: readonly { readonly name: string; readonly from: string; readonly to?: string; readonly reason: string }[]
    readonly skipped?: 'set_failed_before'
}

/** The answer of `createGrant`. `grant` is the secret text: the server shows it one time. */
export interface CreatedGrant {
    readonly grant: string
    readonly id: string
    readonly expiresAt: number
}

export interface GrantView {
    readonly id: string
    readonly group: OperatorGroupName
    readonly fn: string | null
    readonly singleUse: boolean
    readonly createdAt: number
    readonly expiresAt: number
}

export interface OperatorRun {
    readonly id: string
    readonly group: OperatorGroupName
    readonly fn: string
    readonly actor: string
    readonly credential: 'session' | 'token' | 'cli' | 'system'
    readonly state: 'queued' | 'running' | 'done' | 'done_with_errors' | 'failed' | 'interrupted'
    readonly step: string | null
    /** 1 at the start, one more after each change. */
    readonly rev: number
    readonly progress: unknown
    /** `null` until the run has one. For `fn` `auto_upgrade`, an {@link AutoUpgradeResult}. */
    readonly result: unknown
    readonly error: string | null
    readonly links: { readonly packageOp: string | null; readonly backupSet: string | null }
    readonly createdAt: number
    readonly updatedAt: number
    readonly endedAt: number | null
}

/** One page of a list. `next` is the `before` of the next page, or `null`. */
export type OperatorPage<K extends string, T> = { readonly [P in K]: readonly T[] } & { readonly next: string | null }

export interface Operator {
    me(): Promise<OperatorMe>
    packages(): Promise<OperatorPackages>
    /** Newest first. */
    packageOps(page?: { before?: string; limit?: number }): Promise<OperatorPage<'ops', PackageOp>>
    packageGrants(name: string): Promise<PackageGrants>
    /** `target` is the default. */
    backups(from?: 'target' | 'pre-migration'): Promise<{ readonly sets: readonly BackupSet[] }>
    settings(): Promise<{ readonly keys: readonly OperatorSetting[] }>
    mfa(): Promise<{ readonly requireMfa: boolean }>
    /**
     * Stores the value of `key` in the database. It needs a step-up, but not with `dryRun`, which does the checks and
     * writes nothing. The value of a secret is a text.
     */
    setSetting(key: string, value: unknown, options?: { dryRun?: boolean }): Promise<SettingWritten>
    /** Removes the stored value of `key`, with the rules of `setSetting`. */
    removeSetting(key: string, options?: { dryRun?: boolean }): Promise<SettingRemoved>
    /** Writes the org setting `requireMfa`. It needs a step-up, but not with `dryRun`. */
    setRequireMfa(on: boolean, options?: { dryRun?: boolean }): Promise<{ readonly requireMfa: boolean; readonly dryRun: boolean }>
    /** A session only, after a step-up (`auth.reauth`). */
    createGrant(args: { group: OperatorGroupName; fn?: string; singleUse?: boolean; minutes?: number }): Promise<CreatedGrant>
    /** The live grants of the user, with no secret. */
    grants(): Promise<readonly GrantView[]>
    revokeGrant(id: string): Promise<void>
    /**
     * The run `id`. With `since`, the server answers when the run has a greater `rev`, or after at most 25 s. An abort
     * of `signal` rejects with an error whose `name` is `AbortError`.
     */
    run(id: string, options?: { since?: number; signal?: AbortSignal }): Promise<OperatorRun>
    /** Newest start first. */
    runs(query?: { group?: string; before?: string; limit?: number }): Promise<OperatorPage<'runs', OperatorRun>>
    /** The same functions, with the step-up grant `grant` on each request. */
    withGrant(grant: string): Operator
}

const BASE = '/api/ferrobase/v1/operator/'

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function malformed(what: string): FerrobaseError {
    return new FerrobaseError('invalid_message', `The server's answer has no valid ${what}`)
}

/** `answer` as `T`, when `valid` holds for it. It checks the outer form only, as the server makes the rows. */
function checked<T>(answer: unknown, what: string, valid: (body: Record<string, unknown>) => boolean): T {
    if (!isObject(answer) || !valid(answer)) throw malformed(what)
    return answer as T
}

function isPage(body: Record<string, unknown>, rows: string): boolean {
    return Array.isArray(body[rows]) && (body.next === null || typeof body.next === 'string')
}

/** The fields of each answer of a write of a setting. */
function isSettingAnswer(body: Record<string, unknown>): boolean {
    return (
        typeof body.key === 'string' &&
        typeof body.source === 'string' &&
        typeof body.appliesAt === 'string' &&
        typeof body.pending === 'boolean' &&
        typeof body.dryRun === 'boolean'
    )
}

/** The body of `response`: `undefined` for a `204`. An error answer throws its FerrobaseError. */
async function answerOf(response: Response): Promise<unknown> {
    if (response.status === 204) return undefined
    const text = await response.text()
    let body: unknown
    try {
        body = JSON.parse(text)
    } catch {
        throw new FerrobaseError('invalid_message', `The server answered ${response.status} with a body that is not JSON`)
    }
    if (response.ok) return body
    const error = isObject(body) && isObject(body.error) ? body.error : null
    if (typeof error?.code !== 'string' || typeof error.message !== 'string') throw malformed('error')
    const reason = typeof error.reason === 'string' ? error.reason : undefined
    throw new FerrobaseError(error.code, error.message, undefined, { reason })
}

/** `path` with the values of `query` that are set. */
function withQuery(path: string, query: Record<string, string | number | undefined>): string {
    const params = new URLSearchParams()
    for (const [name, value] of Object.entries(query)) {
        if (value !== undefined) params.set(name, String(value))
    }
    const text = params.toString()
    return text === '' ? path : `${path}?${text}`
}

/** The error of an aborted call. React Native can have no `DOMException`, so it is an `Error` with the name. */
function abortError(): Error {
    const error = new Error('The operator call was aborted')
    error.name = 'AbortError'
    return error
}

export function createOperator(options: OperatorOptions): Operator {
    async function request(method: string, path: string, body?: object, signal?: AbortSignal): Promise<unknown> {
        const headers: Record<string, string> = {}
        if (body !== undefined) headers['content-type'] = 'application/json'
        if (options.grant !== undefined) {
            // Sent as given: a space is a fault of the caller, so the check below refuses it.
            const grant = options.grant
            // `fetch` puts a value that a header cannot hold into the text of its error. An app can log that text.
            if (!/^[\x21-\x7e]*$/.test(grant)) {
                throw new FerrobaseError('invalid_request', 'The step-up grant has a character that a header cannot hold')
            }
            headers['x-ferrobase-step-up'] = grant
        }
        if (signal?.aborted) throw abortError()
        // Not as a method of `options`: the `fetch` of a browser refuses another `this`.
        const { fetch } = options
        let response: Response
        try {
            response = await fetch(`${BASE}${path}`, {
                method,
                headers,
                body: body === undefined ? undefined : JSON.stringify(body),
                signal,
            })
        } catch (error) {
            // A fetch rejects an abort with the signal's `reason`. The AbortSignal polyfill of React Native has none.
            if (signal?.aborted) throw abortError()
            throw error
        }
        return answerOf(response)
    }
    const get = (path: string, signal?: AbortSignal) => request('GET', path, undefined, signal)

    return {
        async me() {
            return checked<OperatorMe>(
                await get('me'),
                'caller',
                (body) => isObject(body.user) && Array.isArray(body.groups) && isObject(body.stepUp)
            )
        },
        async packages() {
            return checked<OperatorPackages>(
                await get('packages'),
                'package list',
                (body) => Array.isArray(body.packages) && isObject(body.build) && isObject(body.server)
            )
        },
        async packageOps(page = {}) {
            const answer = await get(withQuery('packages/ops', { before: page.before, limit: page.limit }))
            return checked<OperatorPage<'ops', PackageOp>>(answer, 'operation list', (body) => isPage(body, 'ops'))
        },
        async packageGrants(name) {
            return checked<PackageGrants>(
                await get(`packages/${encodeURIComponent(name)}/grants`),
                'package grants',
                (body) => typeof body.package === 'string' && isObject(body.capabilities) && isObject(body.grants)
            )
        },
        async backups(from) {
            const answer = await get(withQuery('backups', { from }))
            return checked<{ sets: BackupSet[] }>(answer, 'backup list', (body) => Array.isArray(body.sets))
        },
        async settings() {
            return checked<{ keys: OperatorSetting[] }>(await get('settings'), 'settings', (body) => Array.isArray(body.keys))
        },
        async mfa() {
            return checked<{ requireMfa: boolean }>(await get('mfa'), 'MFA setting', (body) => typeof body.requireMfa === 'boolean')
        },
        async setSetting(key, value, { dryRun } = {}) {
            const answer = await request('PUT', `settings/${encodeURIComponent(key)}`, { value, dryRun })
            return checked<SettingWritten>(answer, 'setting write', isSettingAnswer)
        },
        async removeSetting(key, { dryRun } = {}) {
            const answer = await request('DELETE', withQuery(`settings/${encodeURIComponent(key)}`, { dryRun: dryRun?.toString() }))
            return checked<SettingRemoved>(
                answer,
                'setting removal',
                (body) => isSettingAnswer(body) && typeof body.removed === 'boolean'
            )
        },
        async setRequireMfa(on, { dryRun } = {}) {
            return checked<{ requireMfa: boolean; dryRun: boolean }>(
                await request('PUT', 'mfa', { requireMfa: on, dryRun }),
                'MFA write',
                (body) => typeof body.requireMfa === 'boolean' && typeof body.dryRun === 'boolean'
            )
        },
        async createGrant(args) {
            return checked<CreatedGrant>(
                await request('POST', 'grants', args),
                'grant',
                (body) => typeof body.grant === 'string' && typeof body.id === 'string' && typeof body.expiresAt === 'number'
            )
        },
        async grants() {
            const answer = await get('grants')
            if (!Array.isArray(answer)) throw malformed('grant list')
            return answer as GrantView[]
        },
        async revokeGrant(id) {
            const answer = await request('DELETE', `grants/${encodeURIComponent(id)}`)
            if (answer !== undefined) throw malformed('revoke')
        },
        async run(id, { since, signal } = {}) {
            const answer = await get(withQuery(`runs/${encodeURIComponent(id)}`, { since }), signal)
            return checked<OperatorRun>(answer, 'run', (body) => typeof body.id === 'string' && typeof body.rev === 'number')
        },
        async runs(query = {}) {
            const answer = await get(withQuery('runs', { group: query.group, before: query.before, limit: query.limit }))
            return checked<OperatorPage<'runs', OperatorRun>>(answer, 'run list', (body) => isPage(body, 'runs'))
        },
        withGrant: (grant) => createOperator({ fetch: options.fetch, grant }),
    }
}
