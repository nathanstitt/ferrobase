// `@ferrobase/client/updates` for React Native: one module of the core (updates-core.ts) with One's `Updates` object,
// One's file API (the documents directory, as the launcher reads the URL file there), the clock, React Native's
// AppState for the foreground, and the Hermes bytecode version. The client's tsc does not check this file (it has no
// `one`); example/tsconfig.updates.json checks it against One's types. The web file is updates.ts.
import { One } from 'one'
import { AppState } from 'react-native'
import { createUpdates, type UpdatesDeps } from './updates-core.ts'

export {
    CHECK_GATE_MS,
    CHECK_INTERVAL_MS,
    confirmConnect,
    type ConnectOptions,
    type ConnectRequest,
    DEFAULT_CHANNEL,
    MAX_MESSAGE_LENGTH,
    RETRY_MS,
    type Manifest,
    type NativeUpdates,
    opensScreens,
    parseConnectLink,
    type RefusalReason,
    type Running,
    STATE_FILE,
    type Updates,
    type UpdatesDeps,
    UpdatesError,
    type UpdateState,
    URL_FILE,
} from './updates-core.ts'

type HermesGlobal = { HermesInternal?: { getRuntimeProperties?: () => Record<string, unknown> } }

/** The bytecode version of the Hermes engine that runs this bundle; undefined with no Hermes. */
function hermesBytecodeVersion(): number | undefined {
    const value = (globalThis as HermesGlobal).HermesInternal?.getRuntimeProperties?.()['Bytecode Version']
    const version = typeof value === 'string' ? Number(value) : value
    return typeof version === 'number' && Number.isInteger(version) ? version : undefined
}

function path(name: string): string {
    const dir = One.FileSystem.getDirectories().documents
    return `${dir}${dir.endsWith('/') ? '' : '/'}${name}`
}

const updatesApi = One.Updates

// A release binary writes only errors to the system log (os_log, logcat), and the device steps read these lines
// there. A binary with no updates (a debug build) logs at the plain level, so that its dev tools show no error.
const write = updatesApi.isEnabled ? console.error : console.log
let sink: ((line: string) => void) | undefined
const log = (line: string) => (sink ? sink(line) : write(`[ferrobase-updates] ${line}`))

/** Sends each line of the module to `writeLine` (the app's own log) in place of `[ferrobase-updates] <line>`; undefined restores that. */
export function setUpdatesLog(writeLine: ((line: string) => void) | undefined): void {
    sink = writeLine
}

const deps: UpdatesDeps = {
    native: updatesApi,
    async readFile(name) {
        try {
            const file = new One.FileSystem.File(path(name))
            return file.exists ? await file.text() : undefined
        } catch (error) {
            // As the launcher reads it: a file that cannot be read is no file.
            log(`read ${name} failed: ${error instanceof Error ? error.message : String(error)}`)
            return undefined
        }
    },
    writeFile: (name, text) => One.FileSystem.writeFile(path(name), text),
    bytecodeVersion: hermesBytecodeVersion(),
    // Review 18, item 4: a monotonic clock. React Native's performance.now() reads the host's steady clock, so a change
    // of the wall clock does not move it and cannot stop the checks. Review 19, item 3: on Android that clock does not
    // count the time while the phone sleeps (uptime), so the core also reads the wall clock: an interval has passed
    // when either clock moved forward by it, and a wall clock that steps back is ignored.
    now: () => performance.now(),
    wallNow: () => Date.now(),
    log,
    timer(ms, fire) {
        const handle = setTimeout(fire, ms)
        return () => clearTimeout(handle)
    },
    onForeground(listener) {
        const subscription = AppState.addEventListener('change', (state) => {
            if (state === 'active') listener()
        })
        return () => subscription.remove()
    },
}

const updates = createUpdates(deps)

export const connectUpdates = updates.connectUpdates
export const checkUpdates = updates.checkUpdates
export const checkAfterStale = updates.checkAfterStale
export const applyUpdate = updates.applyUpdate
export const disconnectUpdates = updates.disconnectUpdates
export const startGate = updates.startGate
export const subscribe = updates.subscribe
export const updateState = updates.state
export const watchForeground = updates.watchForeground
export const running = updates.running
