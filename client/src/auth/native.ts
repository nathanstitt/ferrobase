// `@ferrobase/client/auth/native` (1c spec section 25; ruling R-h): the refresh token of a native app in the OS key store
// (Keychain on iOS, Keystore on Android) through `react-native-keychain`, an optional peer of this package. The React
// Native CLI links the module; no Expo is needed.

import { ACCESSIBLE, getGenericPassword, getSecurityLevel, resetGenericPassword, SECURITY_LEVEL, setGenericPassword } from 'react-native-keychain'
import { FerrobaseError } from '../protocol.ts'
import type { TokenStorage } from './storage.ts'

/** The part of React Native's `Linking` that {@link systemBrowser} uses. */
export interface LinkingLike {
    openURL(url: string): Promise<unknown>
}

/**
 * The `open` of `auth.startProvider` in a native app: the URL goes to the system browser through `Linking.openURL`
 * (1c spec section 20.4; RFC 8252 requires an external user agent, never a web view). Give React Native's `Linking`:
 * `auth.startProvider('google', 'sign_in', { open: systemBrowser(Linking) })`. This package does not import React
 * Native itself. The app gets the return URL (`auth.urls.oauthReturnNative`) as a deep link and gives it to
 * `auth.finishProvider`.
 */
export function systemBrowser(linking: LinkingLike): (url: string) => Promise<void> {
    return async (url) => {
        await linking.openURL(url)
    }
}

/** The options of {@link secureStorage}. */
export interface SecureStorageOptions {
    /**
     * The platform of the app: give React Native's `Platform.OS` (`secureStorage({ platform: Platform.OS })`). This
     * package does not import React Native itself. A value other than `ios` or `android` throws. On iOS the storage never
     * calls `getSecurityLevel` of `react-native-keychain`: the module's spec names it on each platform, but its iOS module
     * (11.0.0) lacks it, and the call ends the app (G46).
     */
    platform: string
    /** Gets the warning when the device has no secure hardware for the key (Android). Default: `console.warn`. */
    onWarning?: (message: string) => void
}

/**
 * A {@link TokenStorage} over the OS key store. Each key is its own key-store item: the key is the item's `service`, and
 * the keys of the auth module name the server URL (`ferrobase.refresh.<hash>`), so each server has its own item.
 *
 * The item can be read only on this device, after its first unlock (iOS: `AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY`; it does
 * not go into a backup that another device restores). On Android the key is in the secure hardware where the device has
 * it (`SECURE_HARDWARE`); else the item takes the best level of the device, and one warning goes to `onWarning`
 * (review of Task 18). A `platform` that is not `ios` or `android` throws: the key store is only on these.
 */
export function secureStorage(options: SecureStorageOptions): TokenStorage {
    // A JavaScript caller can give no options at all.
    const platform: unknown = options?.platform
    if (platform !== 'ios' && platform !== 'android') {
        throw new FerrobaseError('storage', `secureStorage needs the platform 'ios' or 'android' (Platform.OS), not ${String(platform)}`)
    }
    const warn = options.onWarning ?? ((message: string) => globalThis.console?.warn(message))
    // The security level of the writes, read one time: undefined on iOS (no levels, and no method: G46). A read that
    // fails is not kept: the next write reads it again (review of Task 19).
    let level: Promise<SECURITY_LEVEL | undefined> | null = platform === 'ios' ? Promise.resolve(undefined) : null
    const securityLevel = () => {
        level ??= getSecurityLevel().then(
            (best) => {
                if (best === null) return undefined
                if (best !== SECURITY_LEVEL.SECURE_HARDWARE) {
                    warn(`The key store of this device has no SECURE_HARDWARE level; the refresh token is kept at the level ${best}`)
                }
                return best
            },
            (error: unknown) => {
                level = null
                throw error
            }
        )
        return level
    }
    // The end of the last call of each key that runs. The key store does not order the calls: on Android a delete that
    // runs during a read makes the read throw (G141).
    const last = new Map<string, Promise<void>>()
    const inKeyOrder = <T>(key: string, call: () => Promise<T>): Promise<T> => {
        const run = (last.get(key) ?? Promise.resolve()).then(call)
        const forget = () => {
            if (last.get(key) === end) last.delete(key)
        }
        // A failure is the caller's (`run`); the next call of the key runs after it too.
        const end: Promise<void> = run.then(forget, forget)
        last.set(key, end)
        return run
    }
    return {
        get: (key) =>
            inKeyOrder(key, async () => {
                const found = await getGenericPassword({ service: key })
                return found === false ? null : found.password
            }),
        set: (key, value) =>
            inKeyOrder(key, async () => {
                if (value === null) {
                    await resetGenericPassword({ service: key })
                    return
                }
                const stored = await setGenericPassword(key, value, {
                    service: key,
                    accessible: ACCESSIBLE.AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY,
                    securityLevel: await securityLevel(),
                })
                if (stored === false) {
                    throw new FerrobaseError('storage', 'The OS key store did not keep the value')
                }
            }),
    }
}
