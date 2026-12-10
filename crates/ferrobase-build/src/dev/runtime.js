// @ts-check
// The runtime part of the dev client, first version (fact U1 of part 5d). Rolldown adds this text to its runtime
// module, after the class `DevRuntime` (fact R7). Task 14 replaces this file; Task 28 adds the walk of spec 11.
//
// The page sets `globalThis.__ferrobase_dev__ = { client, send(frame) }` before the entry runs (the shell). This
// file uses no `window` and no `document`.

/** @type {any} */
const ferrobaseDevGlobal = globalThis;

// A module of a library can run before the preamble (its chunk is imported by the entry): the refresh transform
// calls these two globals at its top level, so they must exist. The preamble replaces them.
ferrobaseDevGlobal.$RefreshReg$ ??= () => {};
ferrobaseDevGlobal.$RefreshSig$ ??= () => (/** @type {unknown} */ type) => type;

class FerrobaseDevRuntime extends DevRuntime {
    /**
     * The module whose `$RefreshReg$` calls come now: set by the dev footer, cleared by each `registerModule`.
     * @type {string | null}
     */
    currentModule = null;

    /**
     * The modules whose last run registered a component.
     * @type {Set<string>}
     */
    componentModules = new Set();

    /**
     * React's refresh runtime, set by the preamble.
     * @type {any}
     */
    refresh = null;

    /**
     * @param {string} id
     * @param {{ exports: any }} [exportsHolder]
     * @param {boolean | 0 | 1} [isCommonJs]
     */
    registerModule(id, exportsHolder, isCommonJs) {
        this.currentModule = null;
        this.componentModules.delete(id);
        super.registerModule(id, exportsHolder, isCommonJs);
    }

    /**
     * @param {string} moduleId
     */
    createModuleHotContext(moduleId) {
        const runtime = this;
        return {
            data: {},
            accept() {},
            dispose() {},
            invalidate() {
                ferrobaseDevGlobal.location.reload();
            },
            ferrobaseEnd() {
                runtime.currentModule = moduleId;
            },
        };
    }

    /**
     * `$RefreshReg$` of the preamble: a component of the current module.
     * @param {unknown} type
     * @param {string} name
     */
    refreshRegister(type, name) {
        if (this.currentModule === null || this.refresh === null) return;
        this.refresh.register(type, this.currentModule + ' ' + name);
        this.componentModules.add(this.currentModule);
    }

    /**
     * @param {string} proxyModuleId
     */
    loadLazyChunk(proxyModuleId) {
        return import(
            '/__ferrobase/dev/lazy?id=' + encodeURIComponent(proxyModuleId) + '&client=' + encodeURIComponent(this.clientId)
        );
    }

    /**
     * The server adds a call of this at the end of each patch and lazy chunk (fact R10).
     * @param {string} file
     */
    payloadDelivered(file) {
        ferrobaseDevGlobal.__ferrobase_dev__.send({ t: 'delivered', file });
    }

    /**
     * Applies the JavaScript part of an `update`. This first version runs each changed component module again and
     * reloads the page for any other changed module that the page ran (no walk yet).
     * @param {{ url: string, seq: number, changedIds: string[] }} js
     * @returns {Promise<'refresh' | 'reload'>}
     */
    async applyUpdate(js) {
        await import(js.url);
        const executed = js.changedIds.filter((id) => this.isExecuted(id));
        if (executed.some((id) => !this.componentModules.has(id)) || this.refresh === null) {
            ferrobaseDevGlobal.location.reload();
            return 'reload';
        }
        for (const id of executed) {
            this.removeModuleCache(id);
            this.initModule(id);
        }
        this.refresh.performReactRefresh();
        return 'refresh';
    }
}

ferrobaseDevGlobal.__rolldown_runtime__ ??= new FerrobaseDevRuntime(ferrobaseDevGlobal.__ferrobase_dev__?.client ?? 'no-page');
