// @ts-check
// The runtime part of the dev client (spec 13). Rolldown adds this text to its runtime module, after the class
// `DevRuntime` (fact R7), so the text has no import and no export. It uses no `window` and no `document`: it reaches
// the page only through the shell, `globalThis.__ferrobase_dev__` (the contract in `tools/dev-client/types.d.ts`),
// which the shell makes before the entry runs. Part 5e gives the runtime another shell.
//
// The runtime registers the modules, gives the hot contexts, asks the shell for lazy chunks, reports each payload that
// ran, and applies the `js` part of an update by the Fast Refresh rules of spec 11 (`applyJs`, which the shell calls).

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
 * @typedef {{ accepts: (((exports: unknown) => void) | undefined)[], component: boolean }} Before
 */

/**
 * What one run gives (rules 7 to 9): the component boundaries whose exports are no longer all components or have
 * other names (the walk goes on from them, rule 8), or the error of a module that threw.
 * @typedef {{ walkOn: string[] } | { error: unknown }} Ran
 */

/**
 * The text of a value that was thrown.
 * @param {unknown} error
 * @returns {string}
 */
function thrownMessage(error) {
    return error instanceof Error ? error.message : String(error);
}

/**
 * The reason of the reload for an update that reaches a stale module.
 * @param {string} id
 * @returns {string}
 */
function staleReason(id) {
    return id + ' did not run again after an update that threw';
}

class FerrobaseDevRuntime extends DevRuntime {
    /**
     * The hot context of each module id.
     * @type {Map<string, FerrobaseHotContext>}
     */
    contexts = new Map();

    /**
     * React's refresh runtime, which the preamble gives. `null`: Fast Refresh is off, and no module is a component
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
     * The modules that an update removed from the module cache and did not run again, because a boundary before them
     * threw (rule 9). The page has no current code for them: an update that reaches one reloads the page, so that no
     * change of it is skipped in silence (ruling after Task 28). A new run of the module takes it out.
     * @type {Set<string>}
     */
    stale = new Set();

    /** The `seq` of the last update of this page (rule 1). */
    lastSeq = 0;

    /** The sync connections that `@ferrobase/client` opened during the runs of the current update (rule 10). */
    connectionsOpened = 0;

    /** @param {string} clientId */
    constructor(clientId) {
        super(clientId);
        this.shell.applyJs = (js) => this.applyJs(js);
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
        this.currentModule = null;
        this.componentModules.delete(id);
        this.stale.delete(id);
        const context = this.contexts.get(id);
        if (context !== undefined) {
            context.accepts = [];
        }
        super.registerModule(id, exportsHolder, isCommonJs);
    }

    /**
     * The preamble gives React's refresh runtime (spec 9). `$RefreshReg$` of the refresh transform then reaches
     * `refreshRegister` of this runtime.
     * @param {RefreshRuntime} runtime
     */
    setRefresh(runtime) {
        this.refresh = runtime;
        globalThis.$RefreshReg$ = (type, name) => this.refreshRegister(type, name);
    }

    /**
     * `$RefreshReg$` of the refresh transform: a component of the current module. With no current module (a module
     * with no dev footer, as a module of `node_modules`) it does nothing.
     * @param {unknown} type
     * @param {string} name
     */
    refreshRegister(type, name) {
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
        if (seq !== this.lastSeq + 1) {
            return this.reloadFor('the update ' + seq + ' does not follow the update ' + this.lastSeq);
        }
        this.lastSeq = seq;
        try {
            await this.shell.load(url);
        } catch (error) {
            return this.reloadFor('the patch ' + url + ' did not load: ' + thrownMessage(error));
        }
        const stale = changedIds.find((id) => this.stale.has(id));
        if (stale !== undefined) {
            return this.reloadFor(staleReason(stale));
        }
        let starts = changedIds.filter((id) => this.isExecuted(id));
        if (starts.length === 0) {
            return 'none';
        }
        /** The modules that ran in this update. */
        const done = new Set();
        /** The component boundaries that ran and that the walk goes on from (rule 8). */
        let passed = new Set();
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
                if (this.isBoundary(id)) {
                    boundaries.push(id);
                    continue;
                }
            }
            if (this.isEntry(id)) {
                return { reload: 'the update of ' + id + ' reaches the entry, and no module took it' };
            }
            const all = this.getImporters(id);
            const stale = all.find((importer) => this.stale.has(importer));
            if (stale !== undefined) {
                return { reload: staleReason(stale) };
            }
            const importers = all.filter((importer) => this.isExecuted(importer));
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
            before.set(id, { accepts: this.contexts.get(id)?.accepts ?? [], component: this.componentModules.has(id) });
        }
        for (const id of plan.boundaries) {
            names.set(id, Object.keys(this.exportsOf(id)));
        }
        this.ended.clear();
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
                    accept?.(exports);
                }
            }
        } catch (error) {
            this.putBack(before);
            for (const id of plan.updates) {
                if (!this.isExecuted(id)) {
                    this.stale.add(id);
                }
            }
            return { error };
        }
        const walkOn = plan.boundaries.filter((id) => {
            if (this.acceptsItself(id) || before.get(id)?.component !== true) {
                return false;
            }
            // The names are a set (ruling after Task 29): a new order of the same exports is no change.
            const now = new Set(Object.keys(this.exportsOf(id)));
            const was = new Set(names.get(id) ?? []);
            return !this.isComponentBoundary(id) || now.size !== was.size || [...now].some((name) => !was.has(name));
        });
        return { walkOn };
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
