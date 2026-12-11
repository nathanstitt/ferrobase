// `@ferrobase/client/auth/native` (1c spec section 25; ruling R-h): the refresh token of a native app in the OS key store
// (Keychain on iOS, Keystore on Android) through `react-native-keychain`, an optional peer of this package. The React
// Native CLI links the module; no Expo is needed.

import { getGenericPassword, resetGenericPassword, setGenericPassword } from 'react-native-keychain'
import { FerrobaseError } from '../protocol.ts'
import type { TokenStorage } from './storage.ts'

/**
 * A {@link TokenStorage} over the OS key store. Each key is its own key-store item: the key is the item's `service`, and
 * the keys of the auth module name the server URL (`ferrobase.refresh.<hash>`), so each server has its own item.
 */
export function secureStorage(): TokenStorage {
    return {
        async get(key) {
            const found = await getGenericPassword({ service: key })
            return found === false ? null : found.password
        },
        async set(key, value) {
            if (value === null) {
                await resetGenericPassword({ service: key })
                return
            }
            if ((await setGenericPassword(key, value, { service: key })) === false) {
                throw new FerrobaseError('storage', 'The OS key store did not keep the value')
            }
        },
    }
}
