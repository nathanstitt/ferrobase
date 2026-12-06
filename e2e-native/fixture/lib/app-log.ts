// The app log that the native e2e runner reads. console.error: React Native writes it to the system log in a
// release build (os_log on iOS, logcat on Android).
import { One } from 'one'

type HermesGlobal = { HermesInternal?: { getRuntimeProperties?: () => Record<string, unknown> } }
export const bytecodeVersion = (globalThis as HermesGlobal).HermesInternal?.getRuntimeProperties?.()['Bytecode Version']

export const log = (message: string) => console.error(`[fixture] ${message}`)

let started = false
// One line at each start of a JS context. On an embedded launch, updateId is the `id` of the embedded manifest,
// which build-binaries.sh sets to the bundle id of `ferrobase build-native`.
export function logStart() {
    if (started) return
    started = true
    const u = One.Updates
    log(
        `start updateId=${String(u.updateId)} embedded=${String(u.isEmbeddedLaunch)} ` +
            `runtimeVersion=${String(u.runtimeVersion)} hbc=${String(bytecodeVersion)}`,
    )
}
