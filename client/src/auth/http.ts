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

/** The kind of a session: a person's session, an API token, or an impersonation session. */
export type SessionKind = 'user' | 'api_token' | 'impersonation'

/** The session of a session answer. */
export interface SessionView {
    id: string
    kind: SessionKind
    mfa: boolean
    provedAt: number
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
}

/** One event of R11. */
export interface EventRow {
    id: number
    at: number
    event: string
    actor: string | null
    session: string | null
    apiToken: string | null
    ip: string
    userAgent: string
    detail: unknown
}

/** A page of R11: `next` is the `before` of the next page, null at the end. */
export interface EventPage {
    events: EventRow[]
    next: number | null
}

/** One request to a route. */
export interface RouteRequest {
    method: 'GET' | 'POST' | 'PATCH' | 'DELETE'
    /** The path below `/api/auth`, with its query. */
    path: string
    body?: unknown
    bearer?: string
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/**
 * Calls a route of `base` (the server's URL) and gives the parsed body (null for 204). An error answer throws a
 * FerrobaseError with its code; an answer that is not JSON throws `invalid_message`. A failure of the network rejects as
 * `fetch` does (a `TypeError`), so that the caller can tell it from an answer. A request that has no whole answer after
 * `timeoutMs` is aborted, and rejects as a failure of the network too (review of Task 17: a hung request must not hold
 * a caller for ever).
 */
export async function callRoute(fetcher: typeof fetch, base: string, request: RouteRequest, timeoutMs: number): Promise<unknown> {
    const headers: Record<string, string> = {}
    if (request.body !== undefined) headers['content-type'] = 'application/json'
    if (request.bearer !== undefined) headers.authorization = `Bearer ${request.bearer}`
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), timeoutMs)
    try {
        const response = await fetcher(`${base.replace(/\/+$/, '')}/api/auth${request.path}`, {
            method: request.method,
            headers,
            // A browser sends and keeps the refresh cookie (1c spec section 7.2); other clients have none.
            credentials: 'include',
            signal: controller.signal,
            ...(request.body === undefined ? {} : { body: JSON.stringify(request.body) }),
        })
        return await answerOf(response)
    } finally {
        clearTimeout(timer)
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
    throw new FerrobaseError(code, message)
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
