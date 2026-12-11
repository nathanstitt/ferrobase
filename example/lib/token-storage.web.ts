import type { TokenStorage } from '@ferrobase/client/auth'

/**
 * The store of the refresh token on the web: none. The server keeps the refresh token in an HttpOnly cookie, and the
 * access token stays in memory (1c spec section 25). `token-storage.native.ts` is the native one.
 */
export const tokenStorage: TokenStorage | undefined = undefined
