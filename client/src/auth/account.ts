// The helpers of the routes for passwords, email, invites and setup (1c spec sections 12.2 and 12.3; plan Task 23). The
// auth object gives them its route call, its bearer call and its way to keep a session answer; each helper gives the
// route's answer or throws a FerrobaseError with the route's code.

import { FerrobaseError } from '../protocol.ts'
import type { InviteView, RouteRequest, SetupArgs, SignedIn } from './http.ts'

/**
 * The token of the fragment of a link (`#token=…`), as an app's page reads it from `location.hash`; the leading `#` may
 * be left out. Null when the fragment has no token, or an empty one.
 */
export function tokenFromLocation(hash: string): string | null {
    const token = new URLSearchParams(hash.startsWith('#') ? hash.slice(1) : hash).get('token')
    return token === null || token === '' ? null : token
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/** The answer of R19, checked for the fields that an accept page reads. */
function inviteViewOf(body: unknown): InviteView {
    if (!isObject(body) || typeof body.name !== 'string' || typeof body.signInWith !== 'string' || !Array.isArray(body.providers)) {
        throw new FerrobaseError('invalid_message', "The server's answer has no valid invite")
    }
    return body as unknown as InviteView
}

/** What the auth object gives to the helpers. */
export interface AccountContext {
    /** A call of a route with no bearer. */
    route(request: RouteRequest): Promise<unknown>
    /** A call of a bearer route; `signed_out` with no user. */
    authed(request: RouteRequest): Promise<unknown>
    /** Keeps a sign-in answer (a session, or a pending step) as `signIn` does, and gives it. */
    signedInWith(answer: unknown, began: number): Promise<SignedIn>
    /** The generation of the auth object now: a sign-in or a sign-out raises it. */
    generation(): number
    /**
     * Runs the request of a sign-in, which sets the cookie on web: the refresh and sign-out requests of each tab give
     * way to it (G175, `CookieLock.signIn`).
     */
    signInLock<T>(work: () => Promise<T>): Promise<T>
}

/** The helpers of the auth object for plan Task 23. */
export interface AccountHelpers {
    /** R12: a new password of the user, with a fresh proof (else `reauth_required`; see `reauth`). */
    changePassword(password: string): Promise<void>
    /** R13: a reset mail to `email`. The answer is the same for each address. */
    requestPasswordReset(email: string): Promise<void>
    /** R14: the new password of a reset token. Nobody is signed in. */
    confirmPasswordReset(token: string, password: string): Promise<void>
    /** R15: a verification mail to the user's address. */
    requestEmailVerification(): Promise<void>
    /** R16: the token of a verification mail. */
    confirmEmailVerification(token: string): Promise<void>
    /** R17: a confirmation mail to the new address `email`, with a fresh proof. */
    requestEmailChange(email: string): Promise<void>
    /** R18: the token of the confirmation mail; the address changes. */
    confirmEmailChange(token: string): Promise<void>
    /** R19: what the accept page of an invite shows. */
    inspectInvite(token: string): Promise<InviteView>
    /** R20: the name and the password of the invited user, who is then signed in (or has a pending step). */
    acceptInvite(token: string, name: string, password: string): Promise<SignedIn>
    /**
     * R21: the first superuser, with the token of the setup line; the user is then signed in, or has a pending step
     * `mfa_enrol` when the org requires MFA (as after each first factor).
     */
    setup(args: SetupArgs): Promise<SignedIn>
    /** {@link tokenFromLocation}. */
    tokenFromLocation(hash: string): string | null
}

/** The helpers over `context`. */
export function accountHelpers(context: AccountContext): AccountHelpers {
    const { route, authed } = context
    const post = (path: string, body: unknown): RouteRequest => ({ method: 'POST', path, body })
    return {
        async changePassword(password) {
            await authed(post('/password/change', { password }))
        },
        async requestPasswordReset(email) {
            await route(post('/password/reset/request', { email }))
        },
        async confirmPasswordReset(token, password) {
            await route(post('/password/reset/confirm', { token, password }))
        },
        async requestEmailVerification() {
            await authed(post('/email/verify/request', {}))
        },
        async confirmEmailVerification(token) {
            await route(post('/email/verify/confirm', { token }))
        },
        async requestEmailChange(email) {
            await authed(post('/email/change/request', { email }))
        },
        async confirmEmailChange(token) {
            await route(post('/email/change/confirm', { token }))
        },
        async inspectInvite(token) {
            return inviteViewOf(await route(post('/invite/inspect', { token })))
        },
        async acceptInvite(token, name, password) {
            const began = context.generation()
            return context.signInLock(async () => context.signedInWith(await route(post('/invite/accept', { token, name, password })), began))
        },
        async setup(args) {
            const began = context.generation()
            return context.signInLock(async () => context.signedInWith(await route(post('/setup', args)), began))
        },
        tokenFromLocation,
    }
}
