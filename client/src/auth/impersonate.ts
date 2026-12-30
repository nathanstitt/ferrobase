// Impersonation in `@ferrobase/client/auth` (1c spec sections 21 and 25): `impersonate(user)` keeps the superuser's own
// session and puts the impersonation token, in memory only, in front of it; a connection then uses that token.
// `stopImpersonation()` calls R4 with it and goes back to the own session. A reload ends the impersonation for the page:
// the token is never stored. The routes of the own session (`listSessions`, the admin helpers) keep the own token.

import { FerrobaseError } from '../protocol.ts'
import type { RouteRequest, SessionView, UserView } from './http.ts'
import type { AuthStore } from './state.ts'
import { clockOffsetOf } from './token-claims.ts'

/** The answer of R33. */
export interface ImpersonationAnswer {
    accessToken: string
    expiresAt: number
    session: SessionView
    user: UserView
}

/** What the impersonation part needs of `createAuth`. */
export interface ImpersonationContext {
    /** A call of a bearer route with the own session's token. */
    authed(request: RouteRequest): Promise<unknown>
    /** A call of a route with no token of the auth object. */
    route(request: RouteRequest): Promise<unknown>
    /** The number that each sign-in and sign-out raises. */
    generation(): number
    store: AuthStore
}

/** The impersonation part of an `Auth`. */
export interface Impersonation {
    /** R33: starts an impersonation of `user`; a connection of this auth object connects again as the target. */
    impersonate(user: string): Promise<void>
    /** R4 with the impersonation token; the connection connects again with the own session. No new sign-in. */
    stopImpersonation(): Promise<void>
    /** The impersonation token while it is live, else null (an expired one ends here). */
    token(): string | null
    /** The session id of the live impersonation, or null. */
    session(): string | null
    /** Ends the impersonation here, with no request (a sign-out, a close 4003). True when one was live. */
    drop(): boolean
    /** See `AuthLink.onIdentityChange`. */
    onIdentityChange(listener: () => void): () => void
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function answerOf(body: unknown): ImpersonationAnswer {
    if (
        !isObject(body) ||
        typeof body.accessToken !== 'string' ||
        typeof body.expiresAt !== 'number' ||
        !isObject(body.user) ||
        typeof body.user.id !== 'string' ||
        !isObject(body.session) ||
        typeof body.session.id !== 'string'
    ) {
        throw new FerrobaseError('invalid_message', "The server's answer has no valid impersonation answer")
    }
    return body as unknown as ImpersonationAnswer
}

export function impersonation(context: ImpersonationContext): Impersonation {
    let live: ImpersonationAnswer | null = null
    // The server time minus the local time when the impersonation token came: `expiresAt` is on the server clock.
    let liveOffset = 0
    const listeners = new Set<() => void>()

    // The listeners run in a later microtask: a connection that ends a close of its own (4003) is done with it first.
    function changed() {
        queueMicrotask(() => {
            for (const listener of [...listeners]) {
                try {
                    listener()
                } catch (error) {
                    globalThis.reportError?.(error)
                }
            }
        })
    }

    function drop(): boolean {
        if (live === null) return false
        live = null
        context.store.update({ impersonating: null })
        changed()
        return true
    }

    return {
        async impersonate(user) {
            const began = context.generation()
            const answer = answerOf(await context.authed({ method: 'POST', path: '/impersonate', body: { user } }))
            // A sign-out or another sign-in that came while the request ran wins: the server ends the session with the
            // actor's session, and this answer is dropped.
            if (began !== context.generation()) {
                throw new FerrobaseError('signed_out', 'A sign-out or another sign-in came while the impersonation started')
            }
            live = answer
            liveOffset = clockOffsetOf(answer.accessToken, Date.now())
            context.store.update({ impersonating: answer.user })
            changed()
        },
        async stopImpersonation() {
            const ending = live
            if (ending === null) return
            drop()
            // No cookie (review 31, item 1): in a browser the cookie is the superuser's own session, which goes on.
            await context.route({ method: 'POST', path: '/sign-out', body: {}, bearer: ending.accessToken, credentials: 'omit' })
        },
        token() {
            if (live === null) return null
            if (live.expiresAt <= Date.now() + liveOffset) {
                drop()
                return null
            }
            return live.accessToken
        },
        session: () => live?.session.id ?? null,
        drop,
        onIdentityChange(listener) {
            listeners.add(listener)
            return () => {
                listeners.delete(listener)
            }
        },
    }
}
