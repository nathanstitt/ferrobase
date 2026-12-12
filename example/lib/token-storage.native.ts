import type { TokenStorage } from '@ferrobase/client/auth'
import { secureStorage } from '@ferrobase/client/auth/native'

/** The store of the refresh token on native: the OS key store (Keychain, Keystore) through `react-native-keychain`. */
export const tokenStorage: TokenStorage | undefined = secureStorage()
