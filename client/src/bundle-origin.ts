/** The two addresses of a dev server: the HTTP origin and the sync socket. */
export interface DevServerUrl {
    http: string
    ws: string
}

// scheme "://" authority, then an optional path, query or fragment. The authority has no `@`: a user part is refused.
const ORIGIN = /^(https?):\/\/([^/?#@\s]+)(?:[/?#].*)?$/
// A name or an IPv4 address, or an IPv6 address in brackets, then an optional port.
const AUTHORITY = /^(?:\[[0-9a-fA-F:.]+\]|[A-Za-z0-9.-]+)(?::\d{1,5})?$/

/**
 * The two URLs of a bundle origin: `http://10.0.2.2:8081/` gives `http://10.0.2.2:8081` and `ws://10.0.2.2:8081/ws`.
 * Null for a text that is no http(s) URL and for a URL with a user part. It does not use `URL`: React Native's `URL`
 * does not implement its parts.
 */
export function fromBundleOrigin(url: string): DevServerUrl | null {
    const found = ORIGIN.exec(url)
    const scheme = found?.[1]
    const authority = found?.[2]
    if (scheme === undefined || authority === undefined || !AUTHORITY.test(authority)) return null
    const socket = scheme === 'https' ? 'wss' : 'ws'
    return { http: `${scheme}://${authority}`, ws: `${socket}://${authority}/ws` }
}
