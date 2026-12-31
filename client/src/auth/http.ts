// The routes of `/api/auth` (1c spec section 12): the shapes of their answers, and one request function that turns an
// error answer into a FerrobaseError with the route's code.

import { FerrobaseError } from '../protocol.ts'

/** The user of a session answer (1c spec section 12). */
export interface UserView {
    id: string
    name: string
    email: string | null
    username: string | null
    role: string
    superuser: boolean
    emailVerified: boolean
}

/**
 * The kind of a session: a person's session, an API token, an impersonation session, or a session that a package route
 * started.
 */
export type SessionKind = 'user' | 'api_token' | 'impersonation' | 'package'

/**
 * The session of a session answer. `package` and `reason` are those of a session of kind `package` (the package that
 * started it, and why); `null` for each other kind.
 */
export interface SessionView {
    id: string
    kind: SessionKind
    mfa: boolean
    provedAt: number
    package: string | null
    reason: string | null
}

/** A pending step (1c spec section 19.1): the next call gives its token and a code. */
export interface PendingAnswer {
    token: string
    purpose: 'mfa_verify' | 'mfa_enrol'
    expiresAt: number
}

/** The session answer of R2 and R3. `refreshToken` is absent for a browser: the cookie holds it. */
export interface SessionAnswer {
    accessToken: string
    expiresAt: number
    refreshToken?: string
    user: UserView
    /** The server's tag of the user: the kept writes of a connection are filed by it. It identifies the account: do not log it. */
    userTag?: string | null
    session: SessionView
}

/** What `signIn` gives: a session, or a pending step. */
export type SignedIn = { session: SessionAnswer } | { pending: PendingAnswer }

/** R1: what a sign-in page shows. */
export interface AuthConfig {
    signInWith: string
    otp: boolean
    passwordMinLength: number
    providers: { id: string; kind: string; name: string }[]
    setupRequired: boolean
}

/** R19: what the accept page of an invite shows. */
export interface InviteView {
    email: string | null
    name: string
    signInWith: 'email' | 'username'
    username: string | null
    providers: { id: string; kind: string; name: string }[]
}

/** The body of R21: the first superuser. `id` is a ULID that the client makes (`newId()`). */
export interface SetupArgs {
    token: string
    id: string
    email: string
    name: string
    password: string
    username?: string
}

/**
 * The proof of R8: a password, and for a user with TOTP one of a TOTP code and a recovery code (spec 19.3; later
 * tasks add the other first factors).
 */
export interface ReauthProof {
    password: string
    totp?: string
    recoveryCode?: string
}

/** A provider identity linked to the user (R6, R37 `link`). `id` is the id of R38, not the provider's subject. */
export interface IdentityView {
    id: string
    provider: string
    createdAt: number
}

/** The answer of R8. */
export interface Proof {
    provedAt: number
    validUntil: number
}

/** One live session of R9. */
export interface SessionRow {
    id: string
    current: boolean
    kind: string
    method: string
    createdAt: number
    lastUsedAt: number
    userAgent: string
    ip: string
    mfa: boolean
    /** The package of a session of kind `package`; `null` for each other kind. */
    package: string | null
    /** The reason of a session of kind `package`; `null` for each other kind. */
    reason: string | null
}

// The types of the auth event log are in the leaf module `events.ts` (server code reads them from there).
export type { AuthEventName, EventFilter, EventPage, EventRow } from './events.ts'

/** The second factor of R24: a TOTP code, or one recovery code. */
export type SecondFactor = { code: string } | { recoveryCode: string }

/** The answer of R25: the new secret, as base32 and as an `otpauth://` URL. Show it one time. */
export interface MfaEnrolment {
    secret: string
    otpauthUrl: string
}

/** The answer of R26: the recovery codes (show them one time), and with a pending step the session. */
export interface MfaConfirmed {
    recoveryCodes: string[]
    session?: SessionAnswer
    /**
     * With a pending step: why this client did not keep the session that the server gave (a store failed: `storage`; a
     * sign-out or another sign-in came: `signed_out`). The second factor is on and `recoveryCodes` are valid.
     */
    sessionError?: FerrobaseError
}

/** The answer of R22: the id of the code and its end. It is the same for each address. */
export interface OtpIssued {
    otpId: string
    expiresAt: number
}

/** A scope of an API token (1c spec section 22). */
export type Scope = 'read' | 'write' | 'admin'

/** One live API token of R29. It never holds the secret. */
export interface ApiTokenRow {
    id: string
    name: string
    scopes: Scope[]
    createdAt: number
    /** Null for "never". */
    expiresAt: number | null
    lastUsedAt: number | null
}

/** The answer of R30. `token` is shown this one time. */
export interface CreatedApiToken {
    token: string
    id: string
    name: string
    scopes: Scope[]
    /** Null for "never". */
    expiresAt: number | null
}

/** One user of R39. */
export interface AdminUserRow {
    id: string
    name: string
    email: string | null
    username: string | null
    role: string
    superuser: boolean
    disabled: boolean
    emailVerified: boolean
    state: 'invited' | 'active' | 'disabled' | 'deleted' | 'package'
    mfaEnrolled: boolean
    lastSignInAt: number | null
}

/** A page of R39: `next` is the `after` of the next page, null at the end. */
export interface AdminUserPage {
    users: AdminUserRow[]
    next: string | null
}

/** The body of R40. `id` is a ULID that the client makes (`newId()`). */
export interface InviteArgs {
    id: string
    email: string
    name?: string
    username?: string
    role: string
    sendMail?: boolean
}

/** Whether R41 or R45 sends its mail, and to which address (the user's address does not change). */
export interface SendMail {
    sendMail?: boolean
    sendTo?: string
}

/** An invite token of R40 and R41. `link` is null when the app set no URL template. */
export interface IssuedInvite {
    token: string
    link: string | null
    expiresAt: number
}

/** A reset token of R45. */
export type IssuedReset = IssuedInvite

/** The answer of R40. */
export interface Invited {
    user: UserView
    invite: IssuedInvite
}

/** The org settings of R49 and R50. */
export interface OrgSettings {
    requireMfa: boolean
}

/** A provider row of R51 and R52, with no secret. */
export interface ProviderRow {
    id: string
    kind: 'oidc' | 'github'
    name: string
    issuer: string
    clientId: string
    scopes: string
    enabled: boolean
}

/** The body of R52. A field that is left out keeps its stored value, but `name` and `enabled` are required. */
export interface ProviderArgs {
    kind: 'oidc' | 'github'
    name: string
    /** Required for `oidc`; for `github` absent or `https://github.com`. */
    issuer?: string
    clientId: string
    /** Stored encrypted; the variable of the environment wins over it. */
    clientSecret?: string
    /** Apple's team id and key id (the secret is then the team's key). */
    apple?: { teamId: string; keyId: string }
    scopes?: string
    enabled: boolean
}

/** `force`: R52 and R53 may end the only sign-in method of a user (1c spec section 20.2). */
export interface ProviderForce {
    force?: boolean
}

/** The choices of a user delete (plan offboard, D4, C1, C5). `options` goes to the offboard of each package unread, at
 * most 4096 bytes of JSON; `dryRun` runs the delete and rolls it back, and gives the counts. */
export interface DeleteOptions {
    options?: Record<string, unknown>
    dryRun?: boolean
}

/** The answer of a user delete (plan offboard, C2): the rows given to the new owner for each collection address
 * (`<package>/<collection>.<field>`), and the counts of each package's offboard. */
export interface DeleteResult {
    reassigned: Record<string, number>
    packages: Record<string, Record<string, number>>
    dryRun: boolean
}

/** One request to a route. */
export interface RouteRequest {
    method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'
    /** The path below `/api/auth`, or below `/api/push` when `api` is `push`, with its query. */
    path: string
    body?: unknown
    bearer?: string
    /** `omit`: the request does not send the refresh cookie (the stop of an impersonation). The default sends it. */
    credentials?: 'omit'
    /** `push`: the request goes to `/api/push<path>` in place of `/api/auth<path>`. */
    api?: 'push'
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/**
 * The first field of `body` that a session answer must have and that is missing or of the wrong type (`accessToken`,
 * `expiresAt`, `refreshToken`, `user.id`, `session.id`), or null when `body` is a session answer. It names the field only:
 * a session answer holds live tokens, so no message prints the value.
 */
export function sessionAnswerProblem(body: unknown): string | null {
    if (!isObject(body)) return 'the answer'
    if (typeof body.accessToken !== 'string') return 'accessToken'
    if (typeof body.expiresAt !== 'number') return 'expiresAt'
    if (!(body.refreshToken === undefined || typeof body.refreshToken === 'string')) return 'refreshToken'
    if (!isObject(body.user) || typeof body.user.id !== 'string') return 'user.id'
    if (!(body.userTag === undefined || body.userTag === null || typeof body.userTag === 'string')) return 'userTag'
    if (!isObject(body.session) || typeof body.session.id !== 'string') return 'session.id'
    return null
}

/** True when `body` has the fields of a session answer that the client reads ({@link sessionAnswerProblem}). */
export function isSessionAnswer(body: unknown): body is SessionAnswer {
    return sessionAnswerProblem(body) === null
}

/**
 * Calls a route of `base` (the server's URL) and gives the parsed body (null for 204). An error answer throws a
 * FerrobaseError with its code; an answer that is not JSON throws `invalid_message`. A failure of the network rejects as
 * `fetch` does (a `TypeError`), so that the caller can tell it from an answer. A request that has no whole answer after
 * `timeoutMs` is aborted, and rejects as a failure of the network too (review of Task 17: a hung request must not hold
 * a caller for ever).
 *
 * An abort of `signal` aborts the request too. The call then rejects at once as a failure of the network, also when the
 * `fetch` of the app does not stop at the abort: an answer that comes after it is dropped.
 */
export async function callRoute(fetcher: typeof fetch, base: string, request: RouteRequest, timeoutMs: number, signal?: AbortSignal): Promise<unknown> {
    const headers: Record<string, string> = {}
    // Each request but a GET needs the JSON type, also with no body (1c spec section 11.1, check 1: the CSRF guard).
    if (request.body !== undefined || request.method !== 'GET') headers['content-type'] = 'application/json'
    if (request.bearer !== undefined) headers.authorization = `Bearer ${request.bearer}`
    const aborted = () => new TypeError('The request was aborted')
    if (signal?.aborted) throw aborted()
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), timeoutMs)
    let stop: (error: Error) => void = () => {}
    const stopped = new Promise<never>((_resolve, reject) => {
        stop = reject
    })
    // The abort can come after the call ended: then nothing waits for `stopped`.
    stopped.catch(() => undefined)
    const abort = () => {
        controller.abort()
        stop(aborted())
    }
    signal?.addEventListener('abort', abort, { once: true })
    try {
        const answer = (async () => {
            const response = await fetcher(`${base.replace(/\/+$/, '')}/api/${request.api ?? 'auth'}${request.path}`, {
                method: request.method,
                headers,
                // A browser sends and keeps the refresh cookie (1c spec section 7.2); other clients have none.
                credentials: request.credentials ?? 'include',
                signal: controller.signal,
                ...(request.body === undefined ? {} : { body: JSON.stringify(request.body) }),
            })
            return answerOf(response)
        })()
        // The answer of a request that `stopped` won is not read by anyone.
        answer.catch(() => undefined)
        return await Promise.race([answer, stopped])
    } finally {
        clearTimeout(timer)
        signal?.removeEventListener('abort', abort)
    }
}

/** The body of `response`, or the FerrobaseError of its error answer. */
export async function answerOf(response: Response): Promise<unknown> {
    if (response.status === 204) return null
    const text = await response.text()
    let body: unknown
    try {
        body = text === '' ? null : JSON.parse(text)
    } catch {
        throw new FerrobaseError('invalid_message', `The server answered ${response.status} with a body that is not JSON`)
    }
    if (response.ok) return body
    const error = isObject(body) && isObject(body.error) ? body.error : null
    const code = typeof error?.code === 'string' ? error.code : 'invalid_message'
    const message = typeof error?.message === 'string' ? error.message : `The server answered ${response.status}`
    // The `detail` of an offboard refusal or a reassign conflict tells the caller what to fix (plan offboard, D3, C3).
    const detail = isObject(error?.detail) ? error.detail : undefined
    throw new FerrobaseError(code, message, undefined, detail === undefined ? undefined : { detail })
}

/** The code of an error answer of `response`, or null when it is not one. The body stays unread. */
export async function errorCodeOf(response: Response): Promise<string | null> {
    if (response.ok) return null
    try {
        await answerOf(response.clone())
    } catch (error) {
        if (error instanceof FerrobaseError) return error.code
    }
    return null
}
