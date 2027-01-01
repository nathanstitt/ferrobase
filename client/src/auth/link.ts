// What a connection needs of an `Auth` beyond its public members (1c spec section 25): a token for a `hello`, and the
// news of a close 4003. In its own module, so that the connection does not load the auth module.

/**
 * Why the connection asks for a token: before a `hello`, after the server refused the last one (close 4002), or before
 * the `hello` of an attempt that `reconnectNow` started.
 */
export type TokenReason = 'connect' | 'refused' | 'now'

/** The private side of an `Auth`, for `connect`. */
export interface AuthLink {
    /**
     * A token for the next `hello`, or null when no user is signed in. `refused` makes a new one (a refresh). A live
     * token in memory comes at once (not a promise), so that the socket opens at once.
     */
    tokenFor(reason: TokenReason): string | null | Promise<string | null>
    /**
     * False when `sid`, the session of the token that a socket sent in its `hello`, is neither the own session nor the
     * live impersonation: a close 4002 or 4003 of that socket then ends the socket only. True for a null `sid` (a token
     * with no session id) and with no own session, as an unknown session counts as the current one.
     */
    isCurrent(sid: string | null): boolean
    /**
     * The server ended the session `sid` (close 4003, or a second 4002): `signedOut`, with no listener and `lastUserId`
     * kept. When `sid` is that of the live impersonation, only the impersonation ends. Nothing when `sid` is not null and
     * is neither: a later sign-in replaced that session.
     */
    sessionEnded(sid: string | null): Promise<void>
    /**
     * Calls `listener`, before the state is `signedOut`, when a refresh gave the session of another user (G131). The
     * connection then stops: its pending requests end with `user_changed`. The result ends the listening.
     */
    onUserChanged(listener: () => void): () => void
    /**
     * The user of an offline queue: the signed-in user, else `lastUserId`. While the read of `lastUserId` from the plain
     * storage has not ended, a promise of the value after it (an offline cold start: the app may call `connect` at once).
     */
    queueUser(): string | null | Promise<string | null>
    /**
     * Calls `listener` (in a later microtask) when the token of a connection changes its user: at `impersonate` and
     * `stopImpersonation` (1c spec section 25). The connection then connects again with the new token. The result ends
     * the listening.
     */
    onIdentityChange(listener: () => void): () => void
    /**
     * The server ended the session `sid` of the connection (close 4003). When that is the live impersonation (or `sid`
     * is null while one is live), the impersonation ends here and true comes back, so that the connection connects again
     * with the own session. Else false.
     */
    impersonationEnded(sid: string | null): boolean
}

const links = new WeakMap<object, AuthLink>()

/** Gives `auth` its private side. `createAuth` calls it. */
export function setAuthLink(auth: object, link: AuthLink): void {
    links.set(auth, link)
}

/** The private side of `auth`, or undefined for an object that `createAuth` did not make. */
export function authLinkOf(auth: object): AuthLink | undefined {
    return links.get(auth)
}
