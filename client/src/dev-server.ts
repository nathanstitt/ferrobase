// The dev server that a debug bundle came from. On the web and in Node there is no such server to ask: the page's own
// origin is the app's business, so `devServerUrl()` is always null. `dev-server.native.ts` has the real answer; the
// bundler picks it for a native build.
import type { DevServerUrl } from './bundle-origin.ts'

export { type DevServerUrl, fromBundleOrigin } from './bundle-origin.ts'

/**
 * The dev server that this bundle came from: always null on the web and in Node. The type is the one of the native
 * file, so a caller (`devServerUrl()?.ws`) type-checks for both.
 */
export function devServerUrl(): DevServerUrl | null {
    return null
}
