// The payload of an access token, read with no check (the server checks each token): whose session it is (`sid`), and
// when the server issued it (`iat`), which tells how far the local clock is from the server clock.

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/** The claims in the payload of a JWT, or null when the text is not a JWT with a JSON object payload. */
export function claimsOf(token: string): Record<string, unknown> | null {
    const payload = token.split('.')[1]
    if (payload === undefined) return null
    try {
        const base64 = payload.replace(/-/g, '+').replace(/_/g, '/')
        const claims: unknown = JSON.parse(atob(base64.padEnd(base64.length + ((4 - (base64.length % 4)) % 4), '=')))
        return isObject(claims) ? claims : null
    } catch {
        return null
    }
}

/** The session id (`sid`) of an access token, or null when the text is not a JWT with one. */
export function sessionOfToken(token: string): string | null {
    const sid = claimsOf(token)?.sid
    return typeof sid === 'string' ? sid : null
}

/**
 * The server time minus the local time, in ms, from an access token that came just now: the end of its `iat` second (the
 * server cuts the time of issue down to the second, so it issued the token before `(iat + 1) * 1000`) minus `now`. The
 * `expiresAt` of a token is on the server clock, so the client judges it at `Date.now() + offset`: a browser whose clock
 * is far from the server's (a test server on a seed clock, a wrong device clock) neither takes a fresh token for ended
 * nor keeps an ended one. The start of the second would make a token whose life is the margin live until a local
 * millisecond passed. The delay of the answer still makes the offset smaller by that delay. A token with no numeric
 * `iat` gives 0: the local clock judges, as before.
 */
export function clockOffsetOf(token: string, now: number): number {
    const iat = claimsOf(token)?.iat
    return typeof iat === 'number' && Number.isFinite(iat) ? (iat + 1) * 1000 - now : 0
}
