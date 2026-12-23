// `@ferrobase/client/updates` for the web (and each target with no React Native): a web app has no OTA updates, so
// each function answers `disabled` or does nothing. The native file is updates.native.ts; both export the same names.
import type { ConnectOptions, Running, UpdateState } from './updates-core.ts'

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

const DISABLED: UpdateState = { status: 'disabled' }

export const connectUpdates = (_options: ConnectOptions): Promise<UpdateState> => Promise.resolve(DISABLED)
export const checkUpdates = (): Promise<UpdateState> => Promise.resolve(DISABLED)
export const checkAfterStale = (): Promise<UpdateState> => Promise.resolve(DISABLED)
export const startGate = (): Promise<UpdateState> => Promise.resolve(DISABLED)
export const applyUpdate = (): Promise<void> => Promise.resolve()
export const disconnectUpdates = (): Promise<void> => Promise.resolve()
export const updateState = (): UpdateState => DISABLED
export const subscribe = (_listener: (state: UpdateState) => void): (() => void) => () => {}
export const watchForeground = (): (() => void) => () => {}
export const running: Running = { updateId: '', embedded: false, fingerprint: '', bytecodeVersion: 0 }
export const setUpdatesLog = (_writeLine: ((line: string) => void) | undefined): void => {}
