// @ts-check
// The runtime part of the dev client (spec 13). Rolldown adds this text to its runtime module, after the class
// `DevRuntime` (fact R7), so the text has no import and no export. It uses no `window` and no `document`: it reaches
// the page only through the shell, `globalThis.__ferrobase_dev__` (the contract in `tools/dev-client/types.d.ts`),
// which the shell makes before the entry runs. Part 5e gives the runtime another shell.
//
// The runtime registers the modules, gives the hot contexts, asks the shell for lazy chunks, reports each payload that
// ran, and applies the `js` part of an update by the Fast Refresh rules of spec 11 (`applyJs`, which the shell calls).

// The refresh transform calls these two globals at the top level of each module, so they must exist also with no
// refresh script (no Fast Refresh). The refresh script sets `$RefreshSig$` before this runs; `setRefresh` replaces
// `$RefreshReg$`.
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
     * One entry for each call of `accept` in the last run of the module: its function, or `undefined` for a call with
     * none. A call with other arguments (a list of dependencies) is not supported, and is not recorded.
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

    /**
     * The module takes its own updates (spec 11, rule 4). A function gets the exports of the run that replaces this
     * run.
     * @param {(exports: unknown) => void} [fn]
     * @param {unknown[]} rest
     */
    accept(fn, ...rest) {
        if (rest.length === 0 && (fn === undefined || typeof fn === 'function')) {
            this.accepts.push(fn);
        }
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
     * The dev footer calls this at the end of each module of app and package source (spec 9), after the last statement
     * of the source and before the `$RefreshReg$` calls of the module (fact F3): the module is the current module.
     */
    ferrobaseEnd() {
        this.runtime.takeRefresh();
        this.runtime.currentModule = this.id;
        this.runtime.ended.add(this.id);
    }
}

/**
 * What one walk gives (spec 11, rules 5 and 6): every module that the walk passed, and of those the boundaries. Or the
 * reason for a reload.
 * @typedef {{ updates: string[], boundaries: string[] } | { reload: string }} Plan
 */

/**
 * What one module was before an update removed it. A run that throws puts it back (rule 9), so that the next update
 * finds the same boundaries.
 * @typedef {{ accepts: (((exports: unknown) => void) | undefined)[], component: boolean, boundary: boolean }} Before
 */

/**
 * What one run gives (rules 7 to 9): the component boundaries whose exports are no longer all components or have
 * other names (the walk goes on from them, rule 8) and the first error of an `accept` function, or the error of a module
 * that threw.
 * @typedef {{ walkOn: string[], acceptError: { error: unknown } | null } | { error: unknown }} Ran
 */

/**
 * The text of a value that was thrown.
 * @param {unknown} error
 * @returns {string}
 */
function thrownMessage(error) {
    return error instanceof Error ? error.message : String(error);
}

class FerrobaseDevRuntime extends DevRuntime {
    /**
     * The hot context of each module id.
     * @type {Map<string, FerrobaseHotContext>}
     */
    contexts = new Map();

    /**
     * React's refresh runtime, which the refresh script of the page gives. `null`: Fast Refresh is off, and no module is a component
     * module.
     * @type {RefreshRuntime | null}
     */
    refresh = null;

    /**
     * The module whose `$RefreshReg$` calls come now (spec 11, "Which module a component belongs to"): set by the dev
     * footer of the module, cleared by each `registerModule`.
     * @type {string | null}
     */
    currentModule = null;

    /**
     * The modules whose last run registered a component.
     * @type {Set<string>}
     */
    componentModules = new Set();

    /**
     * The modules whose dev footer ran during the run of an update: their run came to its end.
     * @type {Set<string>}
     */
    ended = new Set();

    /**
     * Whether the boundaries of an update run now: `started` and `finished` then record each module.
     * @type {boolean}
     */
    running = false;

    /**
     * The modules whose factory started during the run of an update (`registerModule`), also a module that the update
     * imports for the first time and a module with no dev footer.
     * @type {Set<string>}
     */
    started = new Set();

    /**
     * The modules whose `initModule` returned during the run of an update: their factory came to its end.
     * @type {Set<string>}
     */
    finished = new Set();

    /**
     * The modules of an update that threw whose run did not come to its end (rule 9, ruling of review 29): the module
     * that threw, half run, and each module that the throw kept from running. Each value says whether the module was a
     * boundary before that update. The next update starts its walk from these modules too and runs them again; a module
     * leaves the set only when a run of it came to its end.
     * @type {Map<string, boolean>}
     */
    pending = new Map();

    /** The `seq` of the last update of this page (rule 1). */
    lastSeq = 0;

    /** The sync connections that `@ferrobase/client` opened during the runs of the current update (rule 10). */
    connectionsOpened = 0;

    /** @param {string} clientId */
    constructor(clientId) {
        super(clientId);
        this.shell.applyJs = (js) => this.applyJs(js);
        // The refresh runtime is read when it is first needed (`takeRefresh`), not here: the refresh script of the web
        // page sets it before every chunk (spec 22), and a native host sets it in a preamble that runs after this chunk
        // started (ruling for part 5e). `$RefreshReg$` exists from now on, so a registration reaches `refreshRegister`.
        globalThis.$RefreshReg$ = (type, name) => this.refreshRegister(type, name);
        // `@ferrobase/client` calls this when it opens a socket. Only a call during the runs of an update counts:
        // `applyJs` sets the count to 0 before them.
        globalThis.__ferrobase_dev_connection__ = () => {
            this.connectionsOpened += 1;
        };
    }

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
     * Each module calls this before its own statements (fact R9): a new run starts, so it has no current module, no
     * component and no `accept` call yet.
     * @param {string} id
     * @param {{ exports: unknown }} [exportsHolder]
     * @param {boolean | 0 | 1} [isCommonJs]
     */
    registerModule(id, exportsHolder, isCommonJs) {
        if (this.running) {
            this.started.add(id);
        }
        this.currentModule = null;
        this.componentModules.delete(id);
        const context = this.contexts.get(id);
        if (context !== undefined) {
            context.accepts = [];
        }
        super.registerModule(id, exportsHolder, isCommonJs);
    }

    /**
     * Each factory runs each of its static imports through this (Rolldown's HMR finalizer), so a module whose call
     * returned came to its end.
     * @param {string} id
     * @returns {unknown}
     */
    initModule(id) {
        const exports = super.initModule(id);
        if (this.running) {
            this.finished.add(id);
        }
        return exports;
    }

    /**
     * Takes React's refresh runtime: `takeRefresh` calls it with the runtime that the refresh script of the page (or a
     * native preamble) kept (spec 22). `$RefreshReg$` of the refresh transform reaches `refreshRegister` of this runtime.
     * @param {RefreshRuntime} runtime
     */
    setRefresh(runtime) {
        this.refresh = runtime;
        globalThis.$RefreshReg$ = (type, name) => this.refreshRegister(type, name);
    }

    /**
     * Takes React's refresh runtime from `globalThis.__ferrobase_refresh__` the first time that it is there: at the
     * first `refreshRegister`, `ferrobaseEnd` or `applyJs` (ruling for part 5e).
     */
    takeRefresh() {
        const refresh = globalThis.__ferrobase_refresh__;
        if (this.refresh === null && refresh !== undefined) {
            this.setRefresh(refresh);
        }
    }

    /**
     * `$RefreshReg$` of the refresh transform: a component of the current module. With no current module (a module
     * with no dev footer, as a module of `node_modules`) it does nothing.
     * @param {unknown} type
     * @param {string} name
     */
    refreshRegister(type, name) {
        this.takeRefresh();
        if (this.currentModule === null || this.refresh === null) {
            return;
        }
        this.refresh.register(type, this.currentModule + ' ' + name);
        this.componentModules.add(this.currentModule);
    }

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

    /**
     * Applies the `js` part of an `update` by rules 1 to 11 of spec 11. The shell calls it through `shell.applyJs`.
     * `reload`: the runtime asked the shell for the reload. `none`: no module ran (rule 3), or a module threw (rule 9).
     * @param {{ url: string, seq: number, changedIds: string[] }} js
     * @returns {Promise<'refresh' | 'none' | 'reload'>}
     */
    async applyJs({ url, seq, changedIds }) {
        this.takeRefresh();
        if (seq !== this.lastSeq + 1) {
            return this.reloadFor('the update ' + seq + ' does not follow the update ' + this.lastSeq);
        }
        this.lastSeq = seq;
        try {
            await this.shell.load(url);
        } catch (error) {
            return this.reloadFor('the patch ' + url + ' did not load: ' + thrownMessage(error));
        }
        // The modules that an update that threw left pending run again (rule 9): the walk starts from them too. The
        // changed ids go last, so the walk takes them first.
        const changed = changedIds.filter((id) => this.isExecuted(id) && !this.pending.has(id));
        // A style module (a CSS entry) goes last of all, so that the walk runs it first: the components that use its
        // classes run after it, also when it is pending from an update that threw and this update names no CSS. The sort
        // is stable: the other modules keep their order.
        let starts = [...this.pending.keys(), ...changed].sort((a, b) => Number(a.endsWith('.css')) - Number(b.endsWith('.css')));
        if (starts.length === 0) {
            return 'none';
        }
        /** The modules that ran in this update. */
        const done = new Set();
        /** The component boundaries that ran and that the walk goes on from (rule 8). */
        let passed = new Set();
        /**
         * The first error of an `accept` function: it shows after the refresh.
         * @type {{ error: unknown } | null}
         */
        let acceptError = null;
        this.connectionsOpened = 0;
        for (;;) {
            const plan = this.walk(starts, done, passed);
            if ('reload' in plan) {
                return this.reloadFor(plan.reload);
            }
            const missing = plan.updates.find((id) => !this.hasFactory(id));
            if (missing !== undefined) {
                return this.reloadFor('the page has no factory for ' + missing);
            }
            const ran = this.run(plan);
            if ('error' in ran) {
                this.shell.showError('update', [{ code: 'update_threw', message: thrownMessage(ran.error) }]);
                return 'none';
            }
            acceptError ??= ran.acceptError;
            for (const id of plan.updates) {
                done.add(id);
            }
            if (ran.walkOn.length === 0) {
                break;
            }
            starts = ran.walkOn;
            passed = new Set(ran.walkOn);
        }
        if (this.connectionsOpened > 0) {
            return this.reloadFor('the update opened a sync connection');
        }
        this.refresh?.performReactRefresh();
        if (acceptError !== null) {
            // The modules ran to their end; only an `accept` function threw (review 29).
            this.shell.showError('update', [{ code: 'accept_threw', message: thrownMessage(acceptError.error) }]);
        }
        return 'refresh';
    }

    /**
     * Asks the shell for a reload.
     * @param {string} reason
     * @returns {'reload'}
     */
    reloadFor(reason) {
        this.shell.reload(reason);
        return 'reload';
    }

    /**
     * The walk of rules 4 and 5, up from each module of `starts`. A module of `done` ran in this update with its new
     * code and imports: the walk stops there. A module of `passed` is no boundary and does not run again (rule 8).
     * @param {string[]} starts
     * @param {Set<string>} done
     * @param {Set<string>} passed
     * @returns {Plan}
     */
    walk(starts, done, passed) {
        /** @type {Set<string>} */
        const updates = new Set();
        /** @type {string[]} */
        const boundaries = [];
        /** @type {{ id: string, chain: string[] }[]} */
        const stack = starts.map((id) => ({ id, chain: [] }));
        for (let item = stack.pop(); item !== undefined; item = stack.pop()) {
            const { id, chain } = item;
            if (!passed.has(id)) {
                if (done.has(id) || updates.has(id)) {
                    continue;
                }
                updates.add(id);
                // A pending module is the boundary that it was before the update that threw: a half run gives no
                // exports to judge by.
                if (this.pending.get(id) ?? this.isBoundary(id)) {
                    boundaries.push(id);
                    continue;
                }
            }
            if (this.isEntry(id)) {
                return { reload: 'the update of ' + id + ' reaches the entry, and no module took it' };
            }
            // A pending importer is out of the module cache, and it runs again in this update.
            const importers = this.getImporters(id).filter((importer) => this.isExecuted(importer) || this.pending.has(importer));
            if (importers.length === 0) {
                return { reload: 'no module that the page ran took the update of ' + id };
            }
            const next = [...chain, id];
            for (const importer of importers) {
                if (next.includes(importer)) {
                    return { reload: 'the update of ' + id + ' reaches a cycle of imports' };
                }
                stack.push({ id: importer, chain: next });
            }
        }
        return { updates: [...updates], boundaries };
    }

    /**
     * Rule 4: the module called `accept` with no argument or with one function in its last run, or it is a component
     * module whose exports are all components.
     * @param {string} id
     * @returns {boolean}
     */
    isBoundary(id) {
        return this.acceptsItself(id) || this.isComponentBoundary(id);
    }

    /**
     * @param {string} id
     * @returns {boolean}
     */
    acceptsItself(id) {
        return (this.contexts.get(id)?.accepts.length ?? 0) > 0;
    }

    /**
     * A component module of its last run, with at least one export, and each export is a component.
     * @param {string} id
     * @returns {boolean}
     */
    isComponentBoundary(id) {
        const refresh = this.refresh;
        if (refresh === null || !this.componentModules.has(id)) {
            return false;
        }
        const exports = this.exportsOf(id);
        const names = Object.keys(exports);
        try {
            return names.length > 0 && names.every((name) => refresh.isLikelyComponentType(exports[name]));
        } catch {
            // An export that cannot be read (its module threw before the value was set) is no component.
            return false;
        }
    }

    /**
     * The exports of a module that ran.
     * @param {string} id
     * @returns {Record<string, unknown>}
     */
    exportsOf(id) {
        if (!this.isExecuted(id)) {
            return {};
        }
        const exports = this.loadExports(id);
        return typeof exports === 'object' && exports !== null ? /** @type {Record<string, unknown>} */ (exports) : {};
    }

    /**
     * Rules 7 to 9 for one plan: each module of the update set leaves the module cache (its `dispose` functions run),
     * then each boundary runs, its imports first, and the `accept` function of its last run gets the new exports.
     * @param {{ updates: string[], boundaries: string[] }} plan
     * @returns {Ran}
     */
    run(plan) {
        /** @type {Map<string, Before>} */
        const before = new Map();
        /** @type {Map<string, string[]>} */
        const names = new Map();
        for (const id of plan.updates) {
            before.set(id, {
                accepts: this.contexts.get(id)?.accepts ?? [],
                component: this.componentModules.has(id),
                boundary: this.pending.get(id) ?? this.isBoundary(id),
            });
        }
        for (const id of plan.boundaries) {
            // A pending module that is out of the module cache has no names to compare (rule 8 judges it by its exports
            // only).
            if (this.isExecuted(id)) {
                names.set(id, Object.keys(this.exportsOf(id)));
            }
        }
        this.ended.clear();
        this.started.clear();
        this.finished.clear();
        /** @type {{ error: unknown } | null} */
        let acceptError = null;
        this.running = true;
        try {
            for (const id of plan.updates) {
                const context = this.contexts.get(id);
                if (context !== undefined) {
                    const disposers = context.disposers;
                    context.disposers = [];
                    for (const dispose of disposers) {
                        dispose(context.data);
                    }
                }
                this.removeModuleCache(id);
            }
            for (const id of plan.boundaries) {
                this.initModule(id);
                const exports = this.loadExports(id);
                for (const accept of before.get(id)?.accepts ?? []) {
                    // The module ran to its end: an `accept` function that throws holds off no other boundary and no
                    // refresh (review 29); its error shows after the refresh.
                    try {
                        accept?.(exports);
                    } catch (error) {
                        acceptError ??= { error };
                    }
                }
            }
        } catch (error) {
            this.putBack(before);
            // Each module whose run did not come to its end runs again in the next update (rule 9, review 29).
            for (const [id, was] of before) {
                if (this.ended.has(id)) {
                    this.pending.delete(id);
                } else {
                    this.pending.set(id, was.boundary);
                }
            }
            // A module that the update imported for the first time and whose run did not end (review 30): its half run
            // leaves the module cache, so no importer uses it, and the next update runs it again.
            for (const id of this.started) {
                if (!before.has(id) && !this.finished.has(id)) {
                    this.removeModuleCache(id);
                    this.pending.set(id, false);
                }
            }
            return { error };
        } finally {
            this.running = false;
        }
        for (const id of plan.updates) {
            this.pending.delete(id);
        }
        const walkOn = plan.boundaries.filter((id) => {
            if (this.acceptsItself(id) || before.get(id)?.component !== true) {
                return false;
            }
            // The names are a set (ruling after Task 29): a new order of the same exports is no change.
            if (!this.isComponentBoundary(id)) {
                return true;
            }
            const known = names.get(id);
            if (known === undefined) {
                return false;
            }
            const now = new Set(Object.keys(this.exportsOf(id)));
            const was = new Set(known);
            return now.size !== was.size || [...now].some((name) => !was.has(name));
        });
        return { walkOn, acceptError };
    }

    /**
     * Rule 9: a run threw. Each module whose run did not come to its end gets back what it was, so the next update
     * finds the same boundaries and runs it again.
     * @param {Map<string, Before>} before
     */
    putBack(before) {
        for (const [id, was] of before) {
            if (this.ended.has(id)) {
                continue;
            }
            const context = this.contexts.get(id);
            if (context !== undefined) {
                context.accepts = was.accepts;
            }
            if (was.component) {
                this.componentModules.add(id);
            }
        }
    }
}

globalThis.__rolldown_runtime__ ??= new FerrobaseDevRuntime(globalThis.__ferrobase_dev__.client);
