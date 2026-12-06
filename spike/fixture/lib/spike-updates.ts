// Spike 2 (Tasks 4 to 6): log lines that the check scripts read, and the update flow that a Ferrobase app runs at start.
import { One } from 'one'
import { Linking, Platform } from 'react-native'
import { buildLabel } from './build-label'

type HermesGlobal = { HermesInternal?: { getRuntimeProperties?: () => Record<string, unknown> } }
export const bytecodeVersion = (globalThis as HermesGlobal).HermesInternal?.getRuntimeProperties?.()['Bytecode Version']

const join = (dir: string, name: string) => `${dir}${dir.endsWith('/') ? '' : '/'}${name}`

// console.error: React Native writes it to the system log in a release build (os_log on iOS, logcat on Android).
// Task 8: each line also goes to Documents/spike-log.txt with the device time in ms, so a script can read the markers
// from a real phone when its system log cannot be read (iOS: `xcrun devicectl device copy from`).
export const log = (message: string) => {
    console.error(`[spike-upd] ${message}`)
    try {
        const dir = One.FileSystem.getDirectories().documents
        new One.FileSystem.File(join(dir, 'spike-log.txt')).writeSync(`${Date.now()} [spike-upd] ${message}\n`, {
            append: true,
        })
    } catch {}
}

let started = false
export function logStart() {
    if (started) return
    started = true
    const u = One.Updates
    log(
        `start label=${buildLabel} updateId=${u.updateId} embedded=${u.isEmbeddedLaunch} ` +
            `createdAt=${u.createdAt?.toISOString()} runtimeVersion=${u.runtimeVersion} hbc=${String(bytecodeVersion)} ` +
            `bundleId=${String(u.manifest?.metadata?.bundleId ?? '')}`,
    )
}

const urlFile = () => join(One.FileSystem.getDirectories().documents, 'ferrobase-updates-url')

export async function writeUpdatesUrl(url: string) {
    await One.FileSystem.writeFile(urlFile(), url)
}

async function readUpdatesUrl(): Promise<string | undefined> {
    try {
        const file = new One.FileSystem.File(urlFile())
        return file.exists ? (await file.text()).trim() || undefined : undefined
    } catch {
        return undefined
    }
}

const param = (url: string | null | undefined, name: string) => {
    const match = url?.match(new RegExp(`[?&]${name}=([^&]+)`))
    return match ? decodeURIComponent(match[1]) : undefined
}

const errorText = (error: unknown) => {
    const e = error as { code?: string; message?: string }
    return `${e?.code ?? ''} ${e?.message ?? String(error)}`.trim()
}

// Task 5 and 6: at each start the app asks its server which bundle to run. The report is in the URL path:
// <server>/hbc-<bytecode version>/<platform>/<runtimeVersion = fingerprint>/manifest.json. One.Updates maps every
// non-2xx answer to "could not be reached", so a plain fetch of the same URL reads the server's refusal first.
// Returns a text for an "update the app" screen, or undefined.
export async function startUpdateFlow(): Promise<string | undefined> {
    const u = One.Updates
    if (!u.isEnabled) return undefined
    const initial = await Linking.getInitialURL()
    const server = param(initial, 'server')
    if (server) await writeUpdatesUrl(`${server}/hbc-${String(bytecodeVersion)}`)
    if (param(initial, 'damage') && u.updateId && !u.isEmbeddedLaunch) {
        // test hook: overwrite the running update's bundle on disk; the next start must notice it
        const dir = One.FileSystem.getDirectories().applicationSupport
        await One.FileSystem.writeFile(join(dir, `one-updates/${u.updateId}/main.jsbundle`), 'damaged')
        log(`damaged ${u.updateId}`)
        return undefined
    }
    const base = await readUpdatesUrl()
    log(`check-start url=${base ?? '(binary)'}`)
    try {
        if (base) {
            const manifestUrl = `${base}/${Platform.OS}/${u.runtimeVersion}/manifest.json`
            const answer = await fetch(manifestUrl)
            if (answer.status === 426) {
                const body = (await answer.json()) as { error?: string; message?: string }
                log(`update-app status=426 error=${body.error} message=${body.message}`)
                return body.message ?? 'Update the app.'
            }
        }
        const check = await u.check()
        log(`check ${check.type}${check.type === 'available' ? ` id=${check.manifest.id}` : ''}`)
        if (check.type !== 'available') return undefined
        const fetched = await u.fetch()
        log(`fetch ${fetched.type}${fetched.type === 'fetched' ? ` id=${fetched.manifest.id}` : ''}`)
        if (fetched.type !== 'fetched') return undefined
        log('reload')
        await u.reload()
    } catch (error) {
        log(`error ${errorText(error)}`)
    }
    return undefined
}

// Task 4: the button flow of the first spike, with a log line for each step.
export async function takeUpdate(): Promise<string> {
    log('check-start (button)')
    const check = await One.Updates.check()
    log(`check ${check.type}${check.type === 'available' ? ` id=${check.manifest.id}` : ''}`)
    if (check.type !== 'available') return 'none'
    const fetched = await One.Updates.fetch()
    log(`fetch ${fetched.type}`)
    log('reload')
    await One.Updates.reload()
    return 'reloading'
}

export { errorText }
