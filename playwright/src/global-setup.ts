// The global setup of `defineFerrobaseConfig`: one web build of the app for the whole run, so that each test server
// starts with `--prebuilt` and builds nothing. With `FERROBASE_PREBUILT` set (by `ferrobase test e2e`, or by hand) it
// does nothing. `FERROBASE_PREBUILT_APP` names the app of the build, for the check of each start (prebuilt.ts). It
// imports only the types of `@playwright/test` (see index.ts).
import { spawn } from 'node:child_process'
import { mkdtemp, realpath, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import type { FullConfig } from '@playwright/test'

/** The `ferrobase` option of a project, when it has one: only the fields that the build reads. */
function optionOf(use: object): { app?: string; binary?: string } {
    const option: unknown = Reflect.get(use, 'ferrobase')
    if (typeof option !== 'object' || option === null) return {}
    const app: unknown = Reflect.get(option, 'app')
    const binary: unknown = Reflect.get(option, 'binary')
    return { app: typeof app === 'string' ? app : undefined, binary: typeof binary === 'string' ? binary : undefined }
}

/** Runs `binary args` with its stderr on the stderr of the runner; a failure rejects with the exit code or signal. */
function run(binary: string, args: string[]): Promise<void> {
    return new Promise((resolve, reject) => {
        const child = spawn(binary, args, { stdio: ['ignore', 'ignore', 'inherit'] })
        child.once('error', (error) => reject(new Error(`cannot run ${binary}: ${error.message}`)))
        child.once('close', (code, signal) => {
            if (code === 0) resolve()
            else reject(new Error(`${binary} ${args.join(' ')} failed (code ${code}, signal ${signal})`))
        })
    })
}

/**
 * Builds the app of the projects into a private temporary directory (0700) and sets `FERROBASE_PREBUILT` to the build
 * and `FERROBASE_PREBUILT_APP` to the realpath of the app, which the workers inherit. The result is the teardown: it
 * removes the directory. A run has one app: projects that name two apps (or two binaries) are refused.
 */
export default async function globalSetup(config: FullConfig): Promise<(() => Promise<void>) | undefined> {
    if (process.env.FERROBASE_PREBUILT) return undefined
    const apps = new Set<string>()
    const binaries = new Set<string>()
    for (const project of config.projects) {
        const option = optionOf(project.use)
        const app = option.app ?? process.env.FERROBASE_APP
        if (app !== undefined) apps.add(app)
        binaries.add(option.binary ?? process.env.FERROBASE_BIN ?? 'ferrobase')
    }
    if (apps.size > 1) throw new Error(`@ferrobase/playwright: a run builds one app, and the projects name ${[...apps].join(', ')}`)
    if (binaries.size > 1) {
        throw new Error(`@ferrobase/playwright: a run uses one binary, and the projects name ${[...binaries].join(', ')}`)
    }
    const [app] = apps
    const [binary] = binaries
    if (app === undefined || binary === undefined) return undefined
    // The app of the build, for the check of each start (prebuilt.ts): a server of another app is refused.
    const builtApp = await realpath(app)
    // mkdtemp makes the directory with the mode 0700.
    const dir = await mkdtemp(join(tmpdir(), 'ferrobase-e2e-build-'))
    const web = join(dir, 'web')
    try {
        await run(binary, ['build', '--app', app, '--out', web])
    } catch (error) {
        await rm(dir, { recursive: true, force: true })
        throw error
    }
    process.env.FERROBASE_PREBUILT = web
    process.env.FERROBASE_PREBUILT_APP = builtApp
    return async () => {
        Reflect.deleteProperty(process.env, 'FERROBASE_PREBUILT')
        Reflect.deleteProperty(process.env, 'FERROBASE_PREBUILT_APP')
        await rm(dir, { recursive: true, force: true })
    }
}
