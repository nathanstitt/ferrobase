// @ts-check
// The runtime part of the dev client (spec 13). Rolldown adds this text to its runtime module, after the class
// `DevRuntime` (fact R7), so the text has no import and no export. It uses no `window` and no `document`: it reaches
// the page only through the shell, `globalThis.__ferrobase_dev__` (the contract in `tools/dev-client/types.d.ts`),
// which the shell makes before the entry runs. Part 5e gives the runtime another shell.
//
// Stage 1: each change of JavaScript reloads the page, so the runtime only registers the modules, gives the hot
// contexts, asks the shell for lazy chunks and reports each payload that ran. Task 28 adds the rules of spec 11.

// A module of a library can run before the preamble (its chunk is imported by the entry): the refresh transform
// calls these two globals at its top level, so they must exist. The preamble replaces them (`$RefreshReg$` through
// `setRefresh`).
globalThis.$RefreshReg$ ??= () => {};
globalThis.$RefreshSig$ ??= () => (type) => type;

/** The `import.meta.hot` of one module. The runtime keeps one for each module id, so `data` lives across runs. */
class FerrobaseHotContext {
    /**
     * Data that a module keeps for its next run.
     * @type {Record<string, unknown>}
     */
    data = {};

    /**
     * One entry for each call of `accept`: its function, or `undefined` for a call with none.
     * @type {(((exports: unknown) => void) | undefined)[]}
     */
    accepts = [];

    /**
     * The functions that `dispose` got.
     * @type {((data: Record<string, unknown>) => void)[]}
     */
    disposers = [];

    /**
     * @param {string} id
     * @param {FerrobaseDevRuntime} runtime
     */
    constructor(id, runtime) {
        this.id = id;
        this.runtime = runtime;
    }

    /** @param {(exports: unknown) => void} [fn] */
    accept(fn) {
        this.accepts.push(fn);
    }

    /** @param {(data: Record<string, unknown>) => void} fn */
    dispose(fn) {
        this.disposers.push(fn);
    }

    /** The module cannot take this update: the page loads again. */
    invalidate() {
        this.runtime.shell.reload('invalidate ' + this.id);
    }

    /**
     * The dev footer calls this at the end of each module of app and package source (spec 9). Task 28 gives it its
     * effect (the current module of spec 11).
     */
    ferrobaseEnd() {}
}

class FerrobaseDevRuntime extends DevRuntime {
    /**
     * The hot context of each module id.
     * @type {Map<string, FerrobaseHotContext>}
     */
    contexts = new Map();

    /**
     * React's refresh runtime, which the preamble gives. Task 28 uses it.
     * @type {unknown}
     */
    refresh = null;

    /** The shell of the page, read at each call. */
    get shell() {
        return globalThis.__ferrobase_dev__;
    }

    /**
     * @param {string} moduleId
     * @returns {FerrobaseHotContext}
     */
    createModuleHotContext(moduleId) {
        let context = this.contexts.get(moduleId);
        if (context === undefined) {
            context = new FerrobaseHotContext(moduleId, this);
            this.contexts.set(moduleId, context);
        }
        return context;
    }

    /**
     * The preamble gives React's refresh runtime (spec 9). `$RefreshReg$` of the refresh transform then reaches
     * `refreshRegister` of this runtime.
     * @param {unknown} runtime
     */
    setRefresh(runtime) {
        this.refresh = runtime;
        globalThis.$RefreshReg$ = (type, name) => this.refreshRegister(type, name);
    }

    /**
     * `$RefreshReg$` of the refresh transform, after `setRefresh`. Stage 1 registers no component: each change of
     * JavaScript reloads the page. Task 28 gives it its effect.
     * @param {unknown} type
     * @param {string} name
     */
    refreshRegister(type, name) {}

    /**
     * The dev server answers the lazy path with the modules of `proxyModuleId` that this page does not hold (spec 9,
     * "Routes").
     * @param {string} proxyModuleId
     * @returns {Promise<unknown>}
     */
    loadLazyChunk(proxyModuleId) {
        return this.shell.load('/__ferrobase/dev/lazy?id=' + encodeURIComponent(proxyModuleId) + '&client=' + encodeURIComponent(this.clientId));
    }

    /**
     * The server adds a call of this at the end of each patch and lazy chunk (fact R10).
     * @param {string} file
     */
    payloadDelivered(file) {
        this.shell.send({ t: 'delivered', file });
    }
}

globalThis.__rolldown_runtime__ ??= new FerrobaseDevRuntime(globalThis.__ferrobase_dev__.client);
