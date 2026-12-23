import { createAuth } from '@ferrobase/client/auth'

/** The session of the user: the server keeps the refresh token in an HttpOnly cookie of the page's own origin. */
export const auth = createAuth({ url: globalThis.location.origin })

// A failure that is not of the network (a network failure keeps the state `unknown`, and the next call tries again).
auth.start().catch((cause: unknown) => globalThis.reportError?.(cause))
