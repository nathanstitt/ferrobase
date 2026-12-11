import { createAuth } from '@ferrobase/client/auth'
import { tokenStorage } from './token-storage'

const location = globalThis.location

/** The server: the page's own origin on the web; on native, the server of the local tests. */
export const serverUrl = location === undefined ? 'http://127.0.0.1:4200' : location.origin

/**
 * The session of the user. `start()` asks the server one time whether the cookie (web) or the stored token (native)
 * still has a session. Until it answers, the state is `unknown`, and `lastUserId` names the user of the last session:
 * the page then opens the offline queue of that user at once.
 */
export const auth = createAuth({ url: serverUrl, storage: tokenStorage })

// A failure that is not of the network (a network failure keeps the state `unknown`, and the next call tries again).
auth.start().catch((cause: unknown) => globalThis.reportError?.(cause))
