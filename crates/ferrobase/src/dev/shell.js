// @ts-check
// The shell part of the dev client (spec 13), served at `/__ferrobase/dev/client.js`. The page loads it before the
// entry. It makes `window.__ferrobase_dev__` (the contract in `tools/dev-client/types.d.ts`), keeps the dev socket,
// shows the overlay, swaps the stylesheet and reloads the page. It works with no bundle: a start whose first build
// failed gives a page with this shell only.
(() => {
    /**
     * An error as the server sends it (spec 14).
     * @typedef {{ code: string, message: string, file?: string, line?: number, column?: number, source?: { line: number, text: string }[] }} PageError
     */
    /**
     * A frame of the server.
     * @typedef {{ t: 'ready', build: number, error?: { kind: string, errors: PageError[] } }
     *   | { t: 'update', build: number, js?: { url: string, seq: number, changedIds: string[] }, css?: { href: string } }
     *   | { t: 'reload', build: number, reason: string }
     *   | { t: 'error', kind: string, errors: PageError[] }
     *   | { t: 'clear', kind: string }} ServerFrame
     */

    const meta = document.querySelector('meta[name="ferrobase-dev"]');
    const content = meta?.getAttribute('content') ?? '';
    const space = content.lastIndexOf(' ');
    const session = content.slice(0, space);
    const firstBuild = Number(content.slice(space + 1));

    /** The kinds of error that cover the page: the code on the page is older than the source. */
    const covering = ['build', 'backend'];

    /** The close code of a socket whose page fell behind (`CLOSE_BEHIND` of the server): the page loads again. */
    const CLOSE_BEHIND = 4001;
    /** The key in `sessionStorage` of the build numbers for which this tab reloaded. */
    const RELOADED = 'ferrobase-dev-reloaded';

    /** @type {WebSocket | null} */
    let socket = null;
    /** The frames run one after the other: a stylesheet loads before the next frame runs. */
    let queue = Promise.resolve();
    /**
     * While `applyJs` runs, a reload that the runtime asks for waits here: the shell sends `applied` first, then
     * reloads (ruling after Task 28). `undefined`: no update runs; `null`: an update runs and asked for no reload.
     * @type {string | null | undefined}
     */
    let heldReload = undefined;
    /**
     * A reload that came while an error covered the page (spec 11, "A reload in these rules"): the page waits, and the
     * next message that is no error reloads it in its place.
     * @type {(() => void) | null}
     */
    let waitingReload = null;

    /** @returns {boolean} True when an error covers the page: a reload then waits (`waitingReload`). */
    function covered() {
        const shown = overlayKind();
        return shown !== null && covering.includes(shown);
    }

    /** @param {string} reason */
    function reloadNow(reason) {
        if (covered()) {
            waitingReload = () => reloadNow(reason);
            return;
        }
        console.info('[ferrobase dev] reload: ' + reason);
        location.reload();
    }

    /** @type {FerrobaseDevShell} */
    const shell = {
        client: crypto.randomUUID(),
        build: firstBuild,
        send(frame) {
            if (socket && socket.readyState === WebSocket.OPEN) {
                socket.send(JSON.stringify(frame));
            }
        },
        load(url) {
            return import(url);
        },
        reload(reason) {
            if (heldReload === null) {
                heldReload = reason;
            } else if (heldReload === undefined) {
                reloadNow(reason);
            }
        },
        showError(kind, errors) {
            showOverlay(kind, errors);
        },
    };
    window.__ferrobase_dev__ = shell;

    /**
     * Reloads the page for the `reload` frame of `build`, at most once for each build of a session: a server whose page
     * and sockets do not agree on the build would else make the page reload with no end (review of Task 22). The key
     * has the session: a `ferrobase dev` that starts again counts its builds from 1 again (review of Task 23).
     * @param {number} build
     * @param {string} reason
     */
    function reloadFor(build, reason) {
        if (covered()) {
            waitingReload = () => reloadFor(build, reason);
            return;
        }
        /** @type {unknown} */
        let seen = [];
        try {
            seen = JSON.parse(sessionStorage.getItem(RELOADED) ?? '[]');
        } catch {
            seen = [];
        }
        const key = session + ' ' + build;
        const builds = Array.isArray(seen) ? seen.filter((each) => typeof each === 'string') : [];
        if (builds.includes(key)) {
            showOverlay('update', [
                {
                    code: 'reload_loop',
                    message: 'The server asked again for a reload for build ' + build + ' (' + reason + '). Reload the page by hand.',
                },
            ]);
            return;
        }
        builds.push(key);
        sessionStorage.setItem(RELOADED, JSON.stringify(builds.slice(-50)));
        console.info('[ferrobase dev] reload: ' + reason);
        location.reload();
    }

    /** @returns {string | null} The kind of the overlay that shows, if one shows. */
    function overlayKind() {
        return document.getElementById('ferrobase-dev-overlay')?.getAttribute('data-kind') ?? null;
    }

    function removeOverlay() {
        document.getElementById('ferrobase-dev-overlay')?.remove();
    }

    /**
     * Makes an element with a text, written as text.
     * @param {string} tag
     * @param {string} text
     * @param {string} style
     * @returns {HTMLElement}
     */
    function element(tag, text, style) {
        const made = document.createElement(tag);
        made.textContent = text;
        made.setAttribute('style', style);
        return made;
    }

    /**
     * Shows the errors of one kind. The kinds `build` and `backend` cover the page and have no close button; `schema`
     * and `update` are a bar with a close button. Each text is written as text, never as HTML.
     * @param {string} kind
     * @param {PageError[]} errors
     */
    function showOverlay(kind, errors) {
        removeOverlay();
        const host = document.createElement('div');
        host.id = 'ferrobase-dev-overlay';
        host.setAttribute('data-kind', kind);
        const root = host.attachShadow({ mode: 'open' });
        const covers = covering.includes(kind);
        const box = document.createElement('div');
        box.setAttribute(
            'style',
            covers
                ? 'position:fixed;inset:0;z-index:2147483647;overflow:auto;background:rgba(20,20,20,0.95);color:#eee;font:14px/1.5 monospace;padding:24px'
                : 'position:fixed;left:0;right:0;bottom:0;z-index:2147483647;max-height:40vh;overflow:auto;background:#3a2a00;color:#fff;font:13px/1.4 monospace;padding:12px'
        );
        box.append(element('div', kind + ' error', 'font-weight:bold;margin-bottom:12px;text-transform:uppercase'));
        if (!covers) {
            const close = element('button', 'Close', 'position:absolute;top:8px;right:8px');
            close.addEventListener('click', removeOverlay);
            box.append(close);
        }
        for (const error of errors) {
            const item = document.createElement('div');
            item.setAttribute('data-code', error.code);
            item.setAttribute('style', 'margin-bottom:16px');
            item.append(element('div', error.code + ': ' + error.message, 'color:#ff8080'));
            if (error.file) {
                item.append(element('div', error.file + ':' + (error.line ?? 0) + ':' + (error.column ?? 0), 'color:#aaa'));
            }
            for (const line of error.source ?? []) {
                const row = element('div', String(line.line).padStart(5) + ' | ' + line.text, 'white-space:pre');
                row.setAttribute('data-line', String(line.line));
                if (line.line === error.line) {
                    row.style.background = 'rgba(255,80,80,0.25)';
                }
                item.append(row);
            }
            box.append(item);
        }
        root.append(box);
        (document.body ?? document.documentElement).append(host);
    }

    /**
     * Loads the new stylesheet, then removes the old one: a new class is never on the page with no rule.
     * @param {string} href
     * @returns {Promise<void>}
     */
    function swapStylesheet(href) {
        const old = Array.from(document.querySelectorAll('link[data-ferrobase-dev]'));
        const link = document.createElement('link');
        link.rel = 'stylesheet';
        link.href = href;
        link.setAttribute('data-ferrobase-dev', '');
        return new Promise((resolve) => {
            const done = () => {
                for (const each of old) {
                    each.remove();
                }
                resolve();
            };
            link.addEventListener('load', done, { once: true });
            link.addEventListener('error', done, { once: true });
            document.head.append(link);
        });
    }

    /**
     * Tells the page what it did with a frame.
     * @param {number} build
     * @param {'refresh' | 'css' | 'none' | 'reload'} result
     */
    function applied(build, result) {
        shell.send({ t: 'applied', build, result });
        window.dispatchEvent(new CustomEvent('ferrobase:dev', { detail: { build, result } }));
    }

    /** @param {ServerFrame} frame */
    async function run(frame) {
        const stillCovered = frame.t === 'error' || (frame.t === 'ready' && frame.error && covering.includes(frame.error.kind));
        if (waitingReload !== null && !stillCovered) {
            const reload = waitingReload;
            waitingReload = null;
            removeOverlay();
            // The frame goes with the page: an update or a reload is answered first, so the server hears its result.
            if (frame.t === 'update' || frame.t === 'reload') {
                shell.send({ t: 'applied', build: frame.build, result: 'reload' });
                shell.build = frame.build;
            }
            reload();
            return;
        }
        switch (frame.t) {
            case 'ready':
                // A socket that connected again keeps the client id: the server kept the page's state when no build
                // happened in the gap, and answered `reload` when one did (spec D34).
                // The error that `ready` carries is the whole truth now: with none, an overlay that shows is old (the
                // error was fixed while the socket was away).
                if (frame.error) {
                    showOverlay(frame.error.kind, frame.error.errors);
                } else {
                    removeOverlay();
                }
                return;
            case 'reload':
                shell.send({ t: 'applied', build: frame.build, result: 'reload' });
                shell.build = frame.build;
                reloadFor(frame.build, frame.reason);
                return;
            case 'update': {
                removeOverlay();
                /** @type {'refresh' | 'css' | 'none' | 'reload'} */
                let result = 'none';
                if (frame.css) {
                    await swapStylesheet(frame.css.href);
                    result = 'css';
                }
                // The runtime asks for each reload with `shell.reload`; the shell holds it until `applied` is sent, so
                // the server hears the result before the page goes.
                /** @type {string | null} */
                let reason = null;
                if (frame.js) {
                    const apply = shell.applyJs;
                    if (apply) {
                        heldReload = null;
                        try {
                            result = await apply(frame.js);
                            reason = heldReload;
                        } catch (error) {
                            // A runtime that failed keeps the reload that it asked for; with none, the failure is the
                            // reason (review 29): the page must not stay with a half applied update.
                            const message = error instanceof Error ? error.message : String(error);
                            reason = heldReload ?? 'the update failed: ' + message;
                        } finally {
                            heldReload = undefined;
                        }
                    } else {
                        reason = 'the page has no runtime that applies JavaScript';
                    }
                }
                if (reason !== null) {
                    result = 'reload';
                } else if (result === 'reload') {
                    reason = 'the runtime gave the result reload';
                }
                shell.build = frame.build;
                applied(frame.build, result);
                if (reason !== null) {
                    reloadNow(reason);
                }
                return;
            }
            case 'error':
                showOverlay(frame.kind, frame.errors);
                return;
            case 'clear':
                if (overlayKind() === frame.kind) {
                    removeOverlay();
                }
                return;
        }
    }

    function connect() {
        const opened = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/__ferrobase/dev/ws');
        socket = opened;
        opened.addEventListener('open', () => {
            opened.send(JSON.stringify({ t: 'hello', client: shell.client, session, build: shell.build }));
        });
        opened.addEventListener('message', (event) => {
            /** @type {ServerFrame} */
            const frame = JSON.parse(String(event.data));
            queue = queue.then(() => run(frame)).catch((error) => {
                console.error('[ferrobase dev]', error);
            });
        });
        opened.addEventListener('close', (event) => {
            if (socket !== opened) {
                return;
            }
            socket = null;
            if (event.code === CLOSE_BEHIND) {
                // The page fell behind the frames of the server: it cannot know what it missed.
                location.reload();
                return;
            }
            // The page connects again with the same client id (spec D34).
            setTimeout(connect, 1000);
        });
    }

    // The browser closed the socket with 1001 when it put the page into the back-forward cache, and the server dropped
    // the page's state then: a page restored from that cache loads again.
    window.addEventListener('pageshow', (event) => {
        if (event.persisted) {
            location.reload();
        }
    });

    connect();
})();
