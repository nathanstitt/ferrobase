// The types of the two parts of the dev client (spec 13): the shell (`crates/ferrobase/src/dev/shell.js`, Task 22)
// makes `__ferrobase_dev__`, and the runtime (`crates/ferrobase-build/src/dev/runtime.js`) reads it. Rolldown's own
// runtime module gives the class `DevRuntime` (`rolldown_plugin_hmr-1.3.2/src/runtime/runtime-extra-dev-common.js`);
// its members here have the types of its JSDoc.

/** An error that the page shows (spec 14). */
interface FerrobaseDevError {
    code: string
    message: string
    file?: string
    line?: number
    column?: number
    /** The code frame that the server made (5e, spec 16): at most five lines, `> ` before the line of the error. */
    frame?: string
}

/** The contract between the shell and the runtime. */
interface FerrobaseDevShell {
    /** The id of this page for the server. */
    client: string
    /** The build number of the page. */
    build: number
    /** Sends one frame on the dev socket. */
    send(frame: { t: 'delivered'; file: string } | { t: 'applied'; build: number; result: 'refresh' | 'css' | 'none' | 'reload' }): void
    /** Loads a script by its URL (a patch or a lazy chunk). */
    load(url: string): Promise<unknown>
    /**
     * Reloads the page, except while a build error shows. A call while `applyJs` runs is held: the shell sends `applied`
     * with `reload` first, then reloads.
     */
    reload(reason: string): void
    /** Shows an error of the kind `update`. */
    showError(kind: 'update', errors: FerrobaseDevError[]): void
    /**
     * The runtime gives the shell the function that applies the `js` part of an update (the rules of spec 11). It loads
     * the patch with `load`. `reload`: the runtime already asked for the reload with `reload`.
     */
    applyJs?: (js: { url: string; seq: number; changedIds: string[] }) => Promise<'refresh' | 'none' | 'reload'>
}

interface Window {
    __ferrobase_dev__: FerrobaseDevShell
}

/** The module-graph delta of a payload (`ModuleGraphDelta` of the common runtime). */
interface ModuleGraphDelta {
    ids: string[]
    localCount: number
    edges: number[][]
    bindings?: Record<number, (string[] | null)[]>
    dynamicEdges?: Record<number, number[]>
    stamps?: Record<number, number>
    entries?: number[]
}

/** The hooks that a dev client can install in `DevRuntime`. */
interface DevRuntimeHooks {
    createModuleHotContext(moduleId: string): unknown
    onModuleCacheRemoval(moduleId: string): void
}

/** Rolldown's store of the modules of a page: the graph, the module cache and the factories. */
declare class DevRuntime {
    constructor(clientId: string)
    /** The client id of the page, for the lazy requests. */
    clientId: string
    /** Re-runnable factories from patches and lazy chunks. */
    factories: Map<string, (id: string) => void>
    /** Installed by a dev client; this runtime overrides `createModuleHotContext` instead. */
    hooks: DevRuntimeHooks | null
    registerGraph(delta: ModuleGraphDelta): void
    registerFactory(id: string, fn: (id: string) => void, stamp?: number): void
    registerModule(id: string, exportsHolder?: { exports: unknown }, isCommonJs?: boolean | 0 | 1): void
    getImporters(id: string): string[]
    isEntry(id: string): boolean
    isExecuted(id: string): boolean
    hasFactory(id: string): boolean
    removeModuleCache(id: string): void
    initModule(id: string): unknown
    loadExports(id: string): unknown
    requestLazy(id: string, proxyModuleId: string, isNodeMode?: boolean | 0 | 1): Promise<unknown>
    loadLazyChunk(proxyModuleId: string): Promise<unknown>
    createModuleHotContext(moduleId: string): unknown
}

/** The members of React's refresh runtime (`react-refresh/runtime`) that the dev runtime uses. */
interface RefreshRuntime {
    register(type: unknown, id: string): void
    performReactRefresh(): unknown
    isLikelyComponentType(type: unknown): boolean
    createSignatureFunctionForTransform(): unknown
}

/** The head line of a native dev bundle (`head_line`): `var __FERROBASE_DEV__={…};` (spec 8 of part 5e). */
interface FerrobaseDevHead {
    session: string
    build: number
    platform: string
    client: string
    secret: string
}

/** The level of a `log` frame: the `console` function that the app called. */
type FerrobaseLogLevel = 'log' | 'info' | 'warn' | 'error' | 'debug'

/** A frame that a phone sends on the dev socket (5d spec 13; spec 9 of part 5e). */
type FerrobaseNativeFrame =
    | { t: 'delivered'; file: string }
    | { t: 'applied'; build: number; result: 'refresh' | 'css' | 'none' | 'reload' }
    | { t: 'log'; level: FerrobaseLogLevel; message: string }
    | { t: 'hello'; client: string; session: string; build: number; platform: string; secret: string; fingerprint?: string }

/** A frame of the server to a phone. */
type FerrobaseNativeServerFrame =
    | { t: 'ready'; build: number; error?: { kind: string; errors: FerrobaseDevError[] } }
    | { t: 'update'; build: number; js?: { url: string; seq: number; changedIds: string[] } }
    | { t: 'reload'; build: number; reason: string }
    | { t: 'error'; kind: string; errors: FerrobaseDevError[] }
    | { t: 'clear'; kind: string }
    | { t: 'warn'; message: string }

/** React Native's WebSocket, as the native shell uses it. */
interface FerrobaseNativeSocket {
    send(text: string): void
    onopen: (() => void) | null
    onmessage: ((event: { data: unknown }) => void) | null
    onclose: ((event: { code: number }) => void) | null
}

/** The exception that the native shell gives LogBox (React Native's `ExtendedExceptionData`). */
interface FerrobaseLogBoxException {
    message: string
    originalMessage: string | null
    name: string | null
    componentStack: string | null
    stack: { file?: string; lineNumber?: number; column?: number; methodName: string }[]
    id: number
    isFatal: boolean
    isComponentError: boolean
    /** The shell's tag: the kind of the error and the count of clears of that kind when it was added. */
    extraData?: { ferrobaseDev: { kind: string; clears: number } }
}

/** An entry of LogBox (React Native's `LogBoxLog`), as the native shell reads it. */
interface FerrobaseLogBoxEntry {
    extraData?: unknown
}

/** The parts of React Native that the native shell's `start` takes (stand-ins in a test). */
interface FerrobaseNativeParts {
    DevSettings: { reload(reason?: string): void }
    /** `get('LogBox')` is Android's native LogBox (a dialog that `hide` closes), and null on iOS. */
    TurboModuleRegistry: { get(name: 'LogBox'): { hide(): void } | null }
    LogBox: { addException(error: FerrobaseLogBoxException): void; clearAllLogs(): void }
    /** LogBox's entries (`LogBoxData`): the shell dismisses only its own. */
    LogBoxData: {
        observe(observer: (state: { logs: Iterable<FerrobaseLogBoxEntry>; selectedLogIndex?: number }) => void): { unsubscribe(): void }
        dismiss(entry: FerrobaseLogBoxEntry): void
        /** Shows the entry at `index`; -1 closes the screen. */
        setSelectedLog(index: number): void
    }
    /** React Native's `URL`, for the origin of a payload URL. */
    URL: new (url: string) => { origin: string }
    WebSocket: new (url: string) => FerrobaseNativeSocket
    fetch: (url: string, init: { headers: Record<string, string> }) => Promise<{ ok: boolean; status: number; text(): Promise<string> }>
    setTimeout: (run: () => void, ms: number) => unknown
    /** Ends a timer of `setTimeout`. */
    clearTimeout: (timer: unknown) => void
    /** The dev server of the bundle (`getDevServer().url`). */
    origin: string
    console: Record<FerrobaseLogLevel, (...args: unknown[]) => void>
    /** One's package, for the runtime version of its updates module. */
    one: Record<string, unknown>
}

/** The members that the native shell adds to the shell contract (phase 1 makes them; phase 2 connects). */
interface FerrobaseNativeShell {
    session: string
    platform: string
    /** The frames that wait for the socket. */
    queue: FerrobaseNativeFrame[]
    /** The calls of `reload`, `load` and `showError` before phase 2: phase 2 runs them. */
    kept: ((shell: FerrobaseDevShell & FerrobaseNativeShell) => void)[]
    /** Phase 2's `start`; `null` before phase 2. */
    connect: ((parts: FerrobaseNativeParts) => void) | null
    /** Puts a frame into `queue` (at most 256 `log` frames: the oldest `log` frame goes). */
    enqueue(frame: FerrobaseNativeFrame): void
}

/**
 * The shell. On a phone it also has the members of the native shell (React Native has no `Window`). They are optional
 * here because the web page sets the same global through `Window` (5d); the native shell checks them
 * (`dev_shell.js`, `isNativeShell`). The runtime reads only the contract of `FerrobaseDevShell`.
 */
declare var __ferrobase_dev__: FerrobaseDevShell & Partial<FerrobaseNativeShell>
/** The head line of a native dev bundle. */
declare var __FERROBASE_DEV__: FerrobaseDevHead
/** React Native's `getDevServer()` answer, kept by the native shell for `devServerUrl()` of `@ferrobase/client`. */
declare var __ferrobase_dev_server__: { url: string; bundleLoadedFromServer: boolean } | undefined
/** A Hermes host function that runs a script with its URL; neither device of the facts has it. */
declare var globalEvalWithSourceUrl: ((code: string, url: string) => unknown) | undefined

declare module 'react-native' {
    export const DevSettings: FerrobaseNativeParts['DevSettings']
    export const TurboModuleRegistry: FerrobaseNativeParts['TurboModuleRegistry']
    export const LogBox: FerrobaseNativeParts['LogBox']
}

declare module 'react-native/Libraries/LogBox/Data/LogBoxData' {
    export const observe: FerrobaseNativeParts['LogBoxData']['observe']
    export const dismiss: FerrobaseNativeParts['LogBoxData']['dismiss']
    export const setSelectedLog: FerrobaseNativeParts['LogBoxData']['setSelectedLog']
}

declare module 'react-native/Libraries/Core/Devtools/getDevServer' {
    export default function getDevServer(): { url: string; bundleLoadedFromServer: boolean }
}

declare module 'one' {
    export const createApp: unknown
    /** The `One` object of the package (its `Updates` member is read at run time by `dev_shell.js`). */
    export const One: unknown
}
/**
 * Dev mode only: `@ferrobase/client` calls it when it opens a sync connection; the dev runtime sets it, and reloads the
 * page when an update opened a connection (spec 11, rule 10).
 */
declare var __ferrobase_dev_connection__: (() => void) | undefined
/**
 * React's refresh runtime, which the refresh script of the dev page (`/__ferrobase/dev/refresh.js`) put into React's
 * hook before every chunk; the dev runtime takes it when it starts (spec 22).
 */
declare var __ferrobase_refresh__: RefreshRuntime | undefined
/** The dev runtime of the page: Rolldown's code calls it by this name. */
declare var __rolldown_runtime__: DevRuntime | undefined
/** The registration function of the refresh transform. */
declare var $RefreshReg$: ((type: unknown, name: string) => void) | undefined
/** The signature function of the refresh transform. */
declare var $RefreshSig$: (() => (type: unknown) => unknown) | undefined
