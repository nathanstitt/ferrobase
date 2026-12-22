import type { TokenStorage } from '@ferrobase/client/auth'
import { secureStorage } from '@ferrobase/client/auth/native'
import { Platform } from 'react-native'

/**
 * The store of the refresh token on native: the OS key store (Keychain, Keystore) through `react-native-keychain`. On a
 * platform other than iOS or Android (React Native for Windows or macOS also loads `.native.ts`), `secureStorage` throws
 * when this module loads: the app has no key store there.
 */
export const tokenStorage: TokenStorage | undefined = secureStorage({ platform: Platform.OS })
