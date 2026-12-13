import { type DevServerUrl, fromBundleOrigin } from './bundle-origin.ts'

export { type DevServerUrl, fromBundleOrigin }

// Defined by the bundler: true in a debug bundle, false in a production bundle.
declare const __DEV__: boolean

/** What the native dev shell keeps of React Native's `getDevServer()`, in `globalThis.__ferrobase_dev_server__`. */
interface DevServerAnswer {
    url: string
    bundleLoadedFromServer: boolean
}

/**
 * The dev server that this bundle came from, or null in a production bundle and for an embedded bundle.
 *
 * The answer is React Native's `getDevServer()`, which the dev shell (the module that the dev entry imports before the
 * app) calls and keeps on `globalThis`. The client does not import React Native itself: a client that is linked into an
 * app (`link:`) resolves its imports from its own directory, where there is no React Native. The lookup is inside
 * `if (__DEV__)`, so the production build, which defines `__DEV__` as false, drops the branch with the name.
 */
export function devServerUrl(): DevServerUrl | null {
    if (__DEV__) {
        const answer = (globalThis as { __ferrobase_dev_server__?: DevServerAnswer }).__ferrobase_dev_server__
        return answer?.bundleLoadedFromServer === true ? fromBundleOrigin(answer.url) : null
    }
    return null
}
