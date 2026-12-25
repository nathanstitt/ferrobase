// The build that a test server starts with (`--prebuilt`). It imports nothing of `@playwright/test`, so that a unit test
// of Node can load it.
import { realpathSync } from 'node:fs'

/**
 * The build that a test server of `app` starts with: `FERROBASE_PREBUILT`, or none. The global setup and
 * `ferrobase test e2e` also set `FERROBASE_PREBUILT_APP` to the realpath of the app of the build: an `app` with another
 * realpath then throws, so that a server never serves the build of another app. With no `FERROBASE_PREBUILT_APP` (a
 * `FERROBASE_PREBUILT` set by hand), the build is used for any app.
 */
export function prebuiltFor(app: string, env: NodeJS.ProcessEnv = process.env): string | undefined {
    const prebuilt = env.FERROBASE_PREBUILT || undefined
    const builtApp = env.FERROBASE_PREBUILT_APP || undefined
    if (prebuilt === undefined || builtApp === undefined) return prebuilt
    let given: string
    try {
        given = realpathSync(app)
    } catch (error) {
        const reason = error instanceof Error ? error.message : String(error)
        throw new Error(`@ferrobase/playwright: cannot read the app directory ${app}: ${reason}`)
    }
    if (given !== builtApp) {
        throw new Error(
            `@ferrobase/playwright: FERROBASE_PREBUILT is a build of the app ${builtApp}, not of ${given}. ` +
                'A run builds one app: give each project the same app, or run the other app in its own run.'
        )
    }
    return prebuilt
}
