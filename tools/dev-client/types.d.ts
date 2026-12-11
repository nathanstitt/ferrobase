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

/** The shell of the page. */
declare var __ferrobase_dev__: FerrobaseDevShell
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
