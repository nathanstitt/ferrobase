// The app log that the native e2e runner reads. console.error: React Native writes it to the system log in a
// release build (os_log on iOS, logcat on Android).
import { One } from 'one'

type HermesGlobal = { HermesInternal?: { getRuntimeProperties?: () => Record<string, unknown> } }
export const bytecodeVersion = (globalThis as HermesGlobal).HermesInternal?.getRuntimeProperties?.()['Bytecode Version']

export const log = (message: string) => console.error(`[fixture] ${message}`)

// A name that no build defines: the native build's fallback define (`process.env` → `{}`) makes it `undefined`,
// where a missing `process` would throw. Ferrobase warns about it (`env_not_public`); the runner expects that warning.
export const unsetEnv = String(process.env.FIXTURE_NOT_SET)

// The identity of the bundle that runs: e2e-native/run.sh gives each build a new value, which the build inlines into
// the code (a public env value), and checks the value in the start line. An app copy that runs another bundle logs
// another value. A build without the value (build-binaries.sh) logs `undefined`.
// The flow files-save also names the saved file with it (app/files.tsx), so the runner finds this run's file.
export const buildNonce = String(process.env.FERROBASE_PUBLIC_E2E_NONCE)

// The bundles of the flow `ota` (e2e-native/run.sh, Task 20): the label names the bundle in the start line (E, A, B,
// …; `undefined` in the other builds), and the fail mode makes app/_layout.tsx throw or hang before the root layout.
const buildLabel = String(process.env.FERROBASE_PUBLIC_E2E_LABEL)
export const failMode = String(process.env.FERROBASE_PUBLIC_E2E_FAIL)

let started = false
// One line at each start of a JS context. On an embedded launch, updateId is the `id` of the embedded manifest: the
// update id of the bundle (`ferrobase ota embed`, in build-binaries.sh and in the copy of run.sh). `at` is the
// device's clock in ms: the dev runner compares it with the time of the bundle request on the server (fact N5).
export function logStart() {
    if (started) return
    started = true
    const u = One.Updates
    log(
        `start updateId=${String(u.updateId)} embedded=${String(u.isEmbeddedLaunch)} ` +
            `runtimeVersion=${String(u.runtimeVersion)} hbc=${String(bytecodeVersion)} at=${Date.now()} ` +
            `nonce=${buildNonce} label=${buildLabel}`,
    )
    log(`env FIXTURE_NOT_SET=${unsetEnv}`)
}
