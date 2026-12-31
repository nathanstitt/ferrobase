// The helpers of the routes for MFA, email OTP and API tokens (1c spec sections 12.3 to 12.5; plan Task 29). The auth
// object gives them its route call, its bearer call, its way to keep a sign-in answer and its pending step; each helper
// gives the route's answer or throws a FerrobaseError with the route's code.

import { FerrobaseError } from '../protocol.ts'
import type { AccountContext } from './account.ts'
import type {
    ApiTokenRow,
    CreatedApiToken,
    MfaConfirmed,
    MfaEnrolment,
    OtpIssued,
    PendingAnswer,
    RouteRequest,
    Scope,
    SecondFactor,
    SessionAnswer,
    SignedIn,
} from './http.ts'
import { underCookieLock } from './refresh.ts'

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function malformed(what: string): FerrobaseError {
    return new FerrobaseError('invalid_message', `The server's answer has no valid ${what}`)
}

/** The recovery codes of an answer of R26 or R28. */
function recoveryCodesOf(body: unknown): string[] {
    if (!isObject(body) || !Array.isArray(body.recoveryCodes) || !body.recoveryCodes.every((code) => typeof code === 'string')) {
        throw malformed('recovery codes')
    }
    return body.recoveryCodes as string[]
}

/** What the auth object gives to the helpers of this module. */
export interface MfaContext extends AccountContext {
    /** The pending step of the last sign-in, while the state is `pending`. */
    pending(): PendingAnswer | null
    /** The pending step `step` ended on the server (`pending_expired`): the state is then `signedOut`. */
    pendingEnded(step: PendingAnswer): void
}

/** The helpers of the auth object for plan Task 29, but `admin`. */
export interface MfaHelpers {
    /** R24: the second factor of the pending step `mfa_verify` (`auth.pending`); the user is then signed in. */
    verifyMfa(proof: SecondFactor): Promise<SessionAnswer>
    /**
     * R25: a new TOTP secret. With the pending step `mfa_enrol` (`auth.pending`) for it; else for the signed-in user,
     * with a fresh proof (else `reauth_required`).
     */
    startMfaEnrol(): Promise<MfaEnrolment>
    /**
     * R26: the first code of the new secret. With the pending step `mfa_enrol`: the user is then signed in, and the
     * answer has the session; else (a signed-in user, with a fresh proof) the recovery codes only. When the server took the
     * code but this client cannot keep the session, the call still gives the codes, with `sessionError` in place of
     * `session`, and the state is `signedOut`; the second factor is on. As after a `signIn` whose store failed, the
     * session stays live on the server until it ends: when the refresh token was written (or the web cookie was set),
     * a later refresh can still sign the user in.
     */
    confirmMfaEnrol(code: string): Promise<MfaConfirmed>
    /** R27: the user's TOTP enrolment goes, with a fresh proof. */
    disableMfa(): Promise<void>
    /** R28: a new set of recovery codes, with a fresh proof; the old set goes. */
    newRecoveryCodes(): Promise<string[]>
    /** R22: a code by mail to `email`. The answer is the same for each address. */
    requestOtp(email: string): Promise<OtpIssued>
    /** R23: the sign-in with the code of R22: a session (`signedIn`), or a pending step (`pending`). */
    verifyOtp(otpId: string, code: string): Promise<SignedIn>
    /** R29: the user's live API tokens. */
    listApiTokens(): Promise<ApiTokenRow[]>
    /** R30: a new API token, with a fresh proof. `expiresInDays: null` is "never". Its `token` is shown this one time. */
    createApiToken(args: { name: string; scopes: Scope[]; expiresInDays: number | null }): Promise<CreatedApiToken>
    /** R31: revokes one of the user's API tokens. */
    revokeApiToken(id: string): Promise<void>
    /** R32: revokes each of the user's API tokens. */
    revokeAllApiTokens(): Promise<void>
}

/** The helpers over `context`. */
export function mfaHelpers(context: MfaContext): MfaHelpers {
    const { route, authed } = context
    const post = (path: string, body: unknown): RouteRequest => ({ method: 'POST', path, body })

    // The pending step of `purpose`, or `pending_expired` when the auth object has none.
    function pendingOf(purpose: PendingAnswer['purpose']): PendingAnswer {
        const step = context.pending()
        if (step === null || step.purpose !== purpose) {
            throw new FerrobaseError('pending_expired', `No pending step ${purpose} waits`)
        }
        return step
    }

    // A route of the pending step `step`: `pending_expired` ends the step here too.
    async function withPending(step: PendingAnswer, request: RouteRequest): Promise<unknown> {
        try {
            return await route(request)
        } catch (error) {
            if (error instanceof FerrobaseError && error.code === 'pending_expired') context.pendingEnded(step)
            throw error
        }
    }

    // The session of a sign-in answer, kept as `signIn` keeps it.
    async function sessionOf(answer: unknown, began: number): Promise<SessionAnswer> {
        const signed = await context.signedInWith(answer, began)
        if (!('session' in signed)) throw malformed('session answer')
        return signed.session
    }

    // The pending step `mfa_enrol` while the state is `pending` with it; else null (the signed-in user's own enrolment).
    const enrolStep = () => (context.pending()?.purpose === 'mfa_enrol' ? context.pending() : null)

    return {
        async verifyMfa(proof) {
            const step = pendingOf('mfa_verify')
            const began = context.generation()
            return underCookieLock(async () => sessionOf(await withPending(step, post('/mfa/verify', { pending: step.token, ...proof })), began))
        },
        async startMfaEnrol() {
            const step = enrolStep()
            const answer = step === null ? await authed(post('/mfa/enrol/start', {})) : await withPending(step, post('/mfa/enrol/start', { pending: step.token }))
            if (!isObject(answer) || typeof answer.secret !== 'string' || typeof answer.otpauthUrl !== 'string') throw malformed('enrolment')
            return { secret: answer.secret, otpauthUrl: answer.otpauthUrl }
        },
        async confirmMfaEnrol(code) {
            const step = enrolStep()
            if (step === null) {
                return { recoveryCodes: recoveryCodesOf(await authed(post('/mfa/enrol/confirm', { code }))) }
            }
            const began = context.generation()
            return underCookieLock(async (): Promise<MfaConfirmed> => {
                const answer = await withPending(step, post('/mfa/enrol/confirm', { pending: step.token, code }))
                let recoveryCodes: string[]
                try {
                    recoveryCodes = recoveryCodesOf(answer)
                } catch (error) {
                    // The server used the pending step also when its answer is malformed.
                    context.pendingEnded(step)
                    throw error
                }
                // The server turned the second factor on and made the codes, which it never shows again. So the codes go
                // to the caller also when this client cannot keep the session (a store failed, or a sign-out came).
                try {
                    return { recoveryCodes, session: await sessionOf(answer, began) }
                } catch (error) {
                    // The server used the pending step: it cannot sign the user in any more.
                    context.pendingEnded(step)
                    // The auth object's own failures are FerrobaseErrors; a raw error here can only come from the app's
                    // store.
                    const sessionError =
                        error instanceof FerrobaseError
                            ? error
                            : new FerrobaseError('storage', `The session cannot be kept: ${error instanceof Error ? error.message : String(error)}`)
                    return { recoveryCodes, sessionError }
                }
            })
        },
        async disableMfa() {
            await authed(post('/mfa/disable', {}))
        },
        async newRecoveryCodes() {
            return recoveryCodesOf(await authed(post('/mfa/recovery-codes', {})))
        },
        async requestOtp(email) {
            const answer = await route(post('/otp/request', { email }))
            if (!isObject(answer) || typeof answer.otpId !== 'string' || typeof answer.expiresAt !== 'number') throw malformed('OTP answer')
            return { otpId: answer.otpId, expiresAt: answer.expiresAt }
        },
        async verifyOtp(otpId, code) {
            const began = context.generation()
            return underCookieLock(async () => context.signedInWith(await route(post('/otp/verify', { otpId, code })), began))
        },
        async listApiTokens() {
            const answer = await authed({ method: 'GET', path: '/tokens' })
            if (!isObject(answer) || !Array.isArray(answer.tokens)) throw malformed('token list')
            return answer.tokens as ApiTokenRow[]
        },
        async createApiToken(args) {
            const answer = await authed(post('/tokens', args))
            if (!isObject(answer) || typeof answer.token !== 'string' || typeof answer.id !== 'string') throw malformed('API token')
            return answer as unknown as CreatedApiToken
        },
        async revokeApiToken(id) {
            await authed({ method: 'DELETE', path: `/tokens/${encodeURIComponent(id)}` })
        },
        async revokeAllApiTokens() {
            await authed({ method: 'POST', path: '/tokens/revoke-all' })
        },
    }
}
