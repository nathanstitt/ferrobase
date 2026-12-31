// The state of an `Auth` (1c spec section 25) and its listeners: each change of one or more fields at once reports one
// time.

import type { PendingAnswer, SessionView, UserView } from './http.ts'

/**
 * `unknown` until the first refresh answers; `pending` while a pending step waits for its code; `signingOut` from the
 * first step of a sign-out until its local part ends (no token is given then, and a new `connect` is refused).
 */
export type AuthState = 'unknown' | 'signedOut' | 'pending' | 'signedIn' | 'signingOut'

/** The fields that a listener sees. */
export interface AuthFields {
    state: AuthState
    user: UserView | null
    session: SessionView | null
    pending: PendingAnswer | null
    lastUserId: string | null
    /** The target of a live impersonation (1c spec section 21), or null. */
    impersonating: UserView | null
    /** True while a sign-in on web waits for the refresh lock (G175): at most `SIGN_IN_STEAL_MS`. */
    signInWaiting: boolean
}

export interface AuthStore {
    readonly fields: Readonly<AuthFields>
    /** Sets the fields of `patch`; when one of them changed, calls each listener one time. */
    update(patch: Partial<AuthFields>): void
    subscribe(listener: () => void): () => void
}

export function createAuthStore(): AuthStore {
    let fields: AuthFields = { state: 'unknown', user: null, session: null, pending: null, lastUserId: null, impersonating: null, signInWaiting: false }
    const listeners = new Set<() => void>()
    return {
        get fields() {
            return fields
        },
        update(patch) {
            const next = { ...fields, ...patch }
            const keys = Object.keys(next) as (keyof AuthFields)[]
            if (keys.every((key) => next[key] === fields[key])) {
                return
            }
            fields = next
            for (const listener of [...listeners]) {
                try {
                    listener()
                } catch (error) {
                    // A listener is the app's code: its failure must not stop the others or the auth step.
                    globalThis.reportError?.(error)
                }
            }
        },
        subscribe(listener) {
            listeners.add(listener)
            return () => {
                listeners.delete(listener)
            }
        },
    }
}
