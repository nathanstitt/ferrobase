// The app shell's use of `@ferrobase/client/updates` (design 5c, section 11), with the module's lines in the app log
// as `[fixture-ota] <line>` (the native e2e runner reads them). At the first start of a JS context the shell reads
// the start link: a link with `server=<url>` (and `channel=<name>`) connects to that server before the gate. The
// runner opens the app with such a link for each flow (e2e-native/run.sh); a test app connects with no question to
// the user, a product app asks first.
import {
    confirmConnect,
    connectUpdates,
    parseConnectLink,
    setUpdatesLog,
    startGate,
    subscribe,
    type UpdateState,
    watchForeground,
} from '@ferrobase/client/updates'
import { useEffect, useState } from 'react'
import { Linking } from 'react-native'
import { runTestHooks } from './ota-test-hooks'

export const otaLog = (line: string) => console.error(`[fixture-ota] ${line}`)
setUpdatesLog(otaLog)

function errorText(error: unknown): string {
    const { code, message } = (error ?? {}) as { code?: unknown; message?: unknown }
    return `code=${typeof code === 'string' ? code : 'none'} message=${typeof message === 'string' ? message : String(error)}`
}

// One gate for each JS context: a screen that mounts the layout again gets the same result.
let gate: Promise<UpdateState> | undefined

async function firstGate(): Promise<UpdateState> {
    const initial = await Linking.getInitialURL()
    await runTestHooks(initial).catch((error: unknown) => otaLog(`test hook error ${errorText(error)}`))
    const link = parseConnectLink(initial)
    if (link) {
        otaLog(`connect server=${link.server} channel=${link.channel ?? 'default'}`)
        // The test app confirms the request with no UI (the runner's link is the test's own). A product app shows the
        // server to the user and calls confirmConnect only after the user agreed (spec 11). The gate below shares the
        // check of connectUpdates; its result is the gate's.
        connectUpdates(confirmConnect(link)).catch((error: unknown) => otaLog(`connect error ${errorText(error)}`))
    }
    return startGate()
}

/** The gate of this JS context, started at the first call. */
function theGate(): Promise<UpdateState> {
    if (!gate) gate = firstGate()
    return gate
}

/** The state of the updates module for the shell: undefined until the gate ends, then each change of the state. */
export function useUpdateGate(): UpdateState | undefined {
    const [state, setState] = useState<UpdateState | undefined>(undefined)
    useEffect(() => {
        const stop = subscribe(setState)
        // The gate first: a foreground event at start then finds its check in flight.
        theGate().then(setState, (error: unknown) => otaLog(`gate error ${errorText(error)}`))
        const stopWatch = watchForeground()
        return () => {
            stop()
            stopWatch()
        }
    }, [])
    return state
}

/** The text of the state for the runner's flows: `ota:<status>` or `ota:refused:<reason>`. */
export function stateText(state: UpdateState | undefined): string {
    if (!state) return 'ota:gate'
    return state.status === 'refused' ? `ota:refused:${state.reason}` : `ota:${state.status}`
}

/** The message of a state whose screens are closed. */
export function stateMessage(state: UpdateState): string {
    switch (state.status) {
        case 'no-server':
            return 'Connect to a server.'
        case 'refused':
            return state.message
        case 'offline':
            return `The update server cannot be reached (${state.code}).`
        case 'staged':
            return 'An update is ready. Restart the app.'
        default:
            return ''
    }
}
