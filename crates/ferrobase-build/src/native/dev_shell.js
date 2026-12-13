// @ts-check
// The native shell of the dev client, phase 2 (spec 9 of part 5e): the module `virtual:ferrobase-dev-native-shell`, which
// the native entry imports after React Native's set-up and before the routes. It opens the dev socket with React
// Native's `WebSocket`, sends `hello` and the frames that waited (phase 1, `dev_shell_head.js`), sends each `console`
// call as a `log` frame, loads a payload with the session secret, shows an error in LogBox, and reloads with
// `DevSettings.reload()`. `start` takes React Native's parts as one argument, so a test gives stand-ins.
import { DevSettings, LogBox, TurboModuleRegistry } from 'react-native';
import getDevServer from 'react-native/Libraries/Core/Devtools/getDevServer';
import * as LogBoxData from 'react-native/Libraries/LogBox/Data/LogBoxData';
// The `One` object (`Updates` is a member of it): the namespace of `one` has no `Updates` member in a bundle (Task 36).
import { One } from 'one';

/** The one delay before a new socket after a lost one (the 5d shell has the same one). */
const RECONNECT_MS = 1000;
/** The longest wait for a patch (the fetch and its run), in ms. */
const LOAD_MS = 10000;
/** The close code of a socket whose client fell behind the frames of the server (`CLOSE_BEHIND`): the app reloads. */
const CLOSE_BEHIND = 4001;
/** The close code of a `hello` whose secret is not the server's: the dev server started again. */
const CLOSE_SECRET = 4003;
/** The most characters of the message of a `log` frame. */
const MESSAGE_LIMIT = 4096;
/** @type {FerrobaseLogLevel[]} */
const LEVELS = ['log', 'info', 'warn', 'error', 'debug'];

/**
 * The runtime version of One's updates module, when it gives a text.
 * @param {Record<string, unknown>} one
 * @returns {string | undefined}
 */
function readFingerprint(one) {
    try {
        const updates = /** @type {{ runtimeVersion?: unknown } | undefined} */ (one['Updates']);
        const version = updates?.runtimeVersion;
        return typeof version === 'string' ? version : undefined;
    } catch {
        return undefined;
    }
}

/**
 * The text of one argument of a `console` call.
 * @param {unknown} value
 * @returns {string}
 */
function text(value) {
    if (typeof value === 'string') {
        return value;
    }
    if (value instanceof Error) {
        return value.stack ?? value.message;
    }
    if (value !== null && typeof value === 'object') {
        try {
            return JSON.stringify(value);
        } catch {
            return String(value);
        }
    }
    return String(value);
}

/**
 * The first `MESSAGE_LIMIT` code points of `message`. A cut by UTF-16 unit can split a surrogate pair, and the server
 * refuses a frame with a lone surrogate (Review 13). The walk stops at the limit, so a long text costs little.
 * @param {string} message
 * @returns {string}
 */
function cut(message) {
    if (message.length <= MESSAGE_LIMIT) {
        return message;
    }
    let end = 0;
    let count = 0;
    for (const point of message) {
        if (count === MESSAGE_LIMIT) {
            break;
        }
        end += point.length;
        count += 1;
    }
    return message.slice(0, end);
}

/** The message of a syntax entry when the error has none: LogBox's pattern needs some text there. */
const NO_MESSAGE = 'the error has no message';

/**
 * Each line break that ends a line for LogBox's pattern, with the white space around it. Made from a string with the
 * escapes doubled: the build of the shell writes ` ` in a regular expression literal as the character itself,
 * which ends the line of the literal.
 */
const LINE_BREAK = new RegExp('\\s*(?:\\r\\n|[\\n\\r\\u2028\\u2029])\\s*', 'g');

/**
 * The message `text` on one line, with no `: `. LogBox's pattern of a syntax error (`parseLogBoxException`) reads
 * `SyntaxError: <file>: <message> (<line>:<column>)` from the first line, and the file is all up to the last `: `: so the
 * message keeps a no-break space after each colon, which looks the same. Each line break that ends a line for the
 * pattern (`\r\n`, `\n`, `\r`, U+2028, U+2029) becomes a space (Review 16), and an empty message is `NO_MESSAGE`. Only
 * for the message: the file stays as it is.
 * @param {string} text
 * @returns {string}
 */
function oneLine(text) {
    const line = text.replace(LINE_BREAK, ' ').replace(/: /g, ': ').trim();
    return line.length > 0 ? line : NO_MESSAGE;
}

/**
 * The text of a build or backend error for LogBox (spec 16): the form of a Metro syntax error with the server's code
 * frame, `SyntaxError: <file>: <message> (<line>:<column>)`, then a blank line, then the frame; one more line when there
 * are more errors. An error with no file or no line has the form of a transform error, which LogBox also shows as a
 * syntax screen, with the message only.
 * @param {FerrobaseDevError[]} errors
 * @returns {string}
 */
function syntaxText(errors) {
    const first = errors[0];
    const more = errors.length - 1;
    const after = more > 0 ? '\nand ' + more + (more === 1 ? ' more error' : ' more errors') : '';
    if (!first) {
        return 'TransformError the build failed';
    }
    if (first.file === undefined || first.line === undefined) {
        return 'TransformError ' + first.message + after;
    }
    const message = oneLine(first.message);
    const frame = first.frame && first.frame.length > 0 ? first.frame : message;
    return (
        'SyntaxError: ' + first.file + ': ' + message + ' (' + first.line + ':' + (first.column ?? 1) + ')\n\n' + frame + after
    );
}

/**
 * The origin of the URL `url`, or `null` when it does not parse.
 * @param {FerrobaseNativeParts} parts
 * @param {string} url
 * @returns {string | null}
 */
function originOf(parts, url) {
    try {
        return new parts.URL(url).origin;
    } catch {
        return null;
    }
}

/**
 * The tag that the shell gave a LogBox entry (`extraData.ferrobaseDev`), or `null` for an entry of the app.
 * @param {FerrobaseLogBoxEntry} entry
 * @returns {{ kind: string, clears: number } | null}
 */
function shellTag(entry) {
    const data = entry.extraData;
    if (data === null || typeof data !== 'object' || !('ferrobaseDev' in data)) {
        return null;
    }
    const tag = data.ferrobaseDev;
    if (tag === null || typeof tag !== 'object' || !('kind' in tag) || !('clears' in tag)) {
        return null;
    }
    return typeof tag.kind === 'string' && typeof tag.clears === 'number' ? { kind: tag.kind, clears: tag.clears } : null;
}

/**
 * Whether `shell` has the members that phase 1 makes.
 * @param {FerrobaseDevShell & Partial<FerrobaseNativeShell>} shell
 * @returns {shell is FerrobaseDevShell & FerrobaseNativeShell}
 */
function isNativeShell(shell) {
    return (
        typeof shell.session === 'string' &&
        typeof shell.platform === 'string' &&
        Array.isArray(shell.queue) &&
        Array.isArray(shell.kept) &&
        typeof shell.enqueue === 'function'
    );
}

/**
 * The shell that phase 1 made.
 * @returns {FerrobaseDevShell & FerrobaseNativeShell}
 */
function nativeShell() {
    const shell = globalThis.__ferrobase_dev__;
    if (!isNativeShell(shell)) {
        throw new Error('the native shell has no phase 1: the prelude of the bundle has no dev_shell_head.js');
    }
    return shell;
}

/**
 * Connects the shell of phase 1 with React Native's parts.
 * @param {FerrobaseNativeParts} parts
 */
function start(parts) {
    const head = globalThis.__FERROBASE_DEV__;
    const shell = nativeShell();
    const origin = parts.origin.replace(/\/+$/, '');
    const queued = shell.enqueue;
    /** @type {FerrobaseNativeSocket | null} */
    let socket = null;
    let open = false;
    /** A close with `CLOSE_SECRET` came: the shell reloads one time and opens no new socket. */
    let stopped = false;
    /** A `console` call while a frame is sent (a socket that logs) gives no second frame. */
    let sending = false;
    /** @type {Set<number>} The builds for which the shell reloaded. */
    const reloaded = new Set();
    /** The frames run one after the other: an `update` waits for its patch before the next frame runs. */
    let frames = Promise.resolve();
    /**
     * While `applyJs` runs, a reload that the runtime asks for waits here: the shell sends `applied` first, then
     * reloads (as the web shell). `undefined`: no update runs; `null`: an update runs and asked for no reload.
     * @type {string | null | undefined}
     */
    let heldReload = undefined;
    /** The origin of the bundle: `load` fetches from it only, so the secret goes nowhere else. */
    const ownOrigin = originOf(parts, origin + '/');
    /** The console's own `warn`, before the shell wraps it: a line of the shell is no `log` frame. */
    const warn = parts.console.warn;
    /**
     * The clears of each kind of error, by kind. Each LogBox entry that the shell adds carries its kind and the count of
     * clears of that kind at its time, so a `clear` finds the shell's own entries, also one that LogBox adds later.
     * @type {Map<string, number>}
     */
    const clears = new Map();
    /** @type {Iterable<FerrobaseLogBoxEntry>} The entries of LogBox now. */
    let entries = [];
    /** The index of the entry that LogBox shows, or -1. */
    let selected = -1;

    /**
     * Dismisses each entry of the shell whose kind was cleared after it was added. The app's own entries stay. When the
     * entry that shows goes, LogBox closes it, as its own dismiss button does (a syntax entry has no such button).
     */
    function dismissCleared() {
        const all = Array.from(entries);
        const shownBefore = selected;
        let shown = false;
        let before = 0;
        for (const [index, entry] of all.entries()) {
            const tag = shellTag(entry);
            if (tag && tag.clears < (clears.get(tag.kind) ?? 0)) {
                parts.LogBoxData.dismiss(entry);
                shown = shown || index === shownBefore;
                if (index < shownBefore) {
                    before += 1;
                }
            }
        }
        if (shown) {
            selected = -1;
            parts.LogBoxData.setSelectedLog(-1);
        } else if (before > 0) {
            // LogBox's `dismiss` keeps the index: the entry that showed is now `before` places earlier (Review 16).
            selected = shownBefore - before;
            parts.LogBoxData.setSelectedLog(selected);
        }
    }

    parts.LogBoxData.observe((state) => {
        entries = state.logs;
        selected = typeof state.selectedLogIndex === 'number' ? state.selectedLogIndex : -1;
        dismissCleared();
    });

    /**
     * Reloads the app one time for the build `build`.
     * @param {number} build
     * @param {string} reason
     */
    function reloadFor(build, reason) {
        if (reloaded.has(build)) {
            return;
        }
        reloaded.add(build);
        reloadNow(reason);
    }

    /**
     * Reloads the app. Android shows the LogBox screen in a dialog of its own, and LogBox closes it in a `setTimeout`,
     * which a reload in this turn never lets run: the dialog would stay over the app that loads again (a black screen).
     * So the shell closes it first. iOS has the module `RCTLogBox` with the same `hide`. A throw of `hide` must never
     * stop the reload: the app would stay on the old code.
     * @param {string} reason
     */
    function reloadNow(reason) {
        try {
            parts.TurboModuleRegistry.get('LogBox')?.hide();
        } catch {
            // The reload below is the point; a dialog that stays is the smaller harm.
        }
        parts.DevSettings.reload(reason);
    }

    /** @param {FerrobaseNativeFrame} frame */
    function send(frame) {
        if (socket && open) {
            sending = true;
            try {
                socket.send(JSON.stringify(frame));
            } finally {
                sending = false;
            }
        } else {
            queued(frame);
        }
    }

    /**
     * @param {string} kind
     * @param {FerrobaseDevError[]} errors
     */
    function showError(kind, errors) {
        const first = errors[0];
        const tag = { ferrobaseDev: { kind, clears: clears.get(kind) ?? 0 } };
        if (kind === 'schema') {
            // Spec 16: a pending schema is one warning with the differences and the command, not a LogBox screen. The
            // console's own `warn`: the server has the text already, so no `log` frame.
            for (const error of errors) {
                warn.call(parts.console, '[ferrobase dev] ' + error.message);
            }
            return;
        }
        if (kind === 'build' || kind === 'backend') {
            // Spec 16: the form of a Metro syntax error, which LogBox shows as a screen that cannot be closed.
            const text = syntaxText(errors);
            parts.LogBox.addException({
                message: text,
                originalMessage: text,
                name: 'SyntaxError',
                componentStack: null,
                stack: [],
                id: -1,
                isFatal: true,
                isComponentError: false,
                extraData: tag,
            });
            return;
        }
        const message = first ? first.message : kind + ' error';
        parts.LogBox.addException({
            message,
            originalMessage: message,
            name: kind + ' error',
            componentStack: null,
            stack: [],
            id: 0,
            isFatal: false,
            isComponentError: false,
            extraData: tag,
        });
    }

    /**
     * Removes the LogBox entries of the kind `kind` that the shell added.
     * @param {string} kind
     */
    function clear(kind) {
        clears.set(kind, (clears.get(kind) ?? 0) + 1);
        dismissCleared();
    }

    /** @param {string} url */
    function load(url) {
        // Review 11, item 3: only a path of the bundle's origin. `origin + url` with a user part (`@host`), a second
        // slash, a back slash or a whole URL could name another host, which would get the secret.
        const full = origin + url;
        const own = url.startsWith('/') && !url.startsWith('//') && !url.includes('\\') && originOf(parts, full) === ownOrigin;
        if (!own || ownOrigin === null) {
            return Promise.reject(new Error('load refused: ' + url + ' is not a path of the origin of the bundle'));
        }
        // A fetch that hangs would stop the chain of frames for ever: after `LOAD_MS` the load fails, the update ends with a
        // reload, and a patch that comes later is not run.
        let late = false;
        /** @type {unknown} */
        let timer;
        const limit = new Promise((_, reject) => {
            timer = parts.setTimeout(() => {
                late = true;
                reject(new Error('load timed out after ' + LOAD_MS + ' ms ' + full));
            }, LOAD_MS);
        });
        const loaded = parts
            .fetch(full, { headers: { 'X-Ferrobase-Dev-Secret': head.secret } })
            .then((answer) => {
                if (!answer.ok) {
                    throw new Error('load ' + answer.status + ' ' + full);
                }
                return answer.text();
            })
            .then((code) => {
                if (late) {
                    return undefined;
                }
                const withUrl = globalThis.globalEvalWithSourceUrl;
                if (withUrl) {
                    return withUrl(code, full);
                }
                return (0, eval)(code + '\n//# sourceURL=' + full);
            });
        // The limit ends with the load, whatever its end: no timer stays for each patch.
        return Promise.race([loaded, limit]).finally(() => parts.clearTimeout(timer));
    }

    /**
     * The `js` part of an `update`: the runtime loads the patch and runs the rules of spec 11. The runtime asks for each
     * reload with `shell.reload`, which is held until `applied` is sent, so the server hears the result before the app goes.
     * @param {Extract<FerrobaseNativeServerFrame, { t: 'update' }>} frame
     * @returns {Promise<void>}
     */
    async function applyUpdate(frame) {
        /** @type {'refresh' | 'none' | 'reload'} */
        let result = 'none';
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
                    // A runtime that failed keeps the reload that it asked for; with none, the failure is the reason: the app
                    // must not stay with a half applied update.
                    const message = error instanceof Error ? error.message : String(error);
                    reason = heldReload ?? 'the update failed: ' + message;
                } finally {
                    heldReload = undefined;
                }
            } else {
                reason = 'the app has no runtime that applies JavaScript';
            }
        }
        if (reason !== null) {
            result = 'reload';
        } else if (result === 'reload') {
            reason = 'the runtime gave the result reload';
        }
        shell.build = frame.build;
        try {
            send({ t: 'applied', build: frame.build, result });
        } finally {
            // A socket that throws (it is closing) must not keep the app on the old code.
            if (reason !== null) {
                reloadFor(frame.build, reason);
            }
        }
    }

    /** @param {FerrobaseNativeServerFrame} frame */
    function run(frame) {
        switch (frame.t) {
            case 'ready':
                if (frame.error) {
                    showError(frame.error.kind, frame.error.errors);
                }
                return;
            case 'reload':
                clear('build');
                clear('backend');
                try {
                    send({ t: 'applied', build: frame.build, result: 'reload' });
                } finally {
                    shell.build = frame.build;
                    reloadFor(frame.build, frame.reason);
                }
                return;
            case 'update':
                // A good build: its errors are gone, also the error of a module that threw in an update before (the web
                // shell's `removeOverlay()` clears each kind).
                clear('build');
                clear('backend');
                clear('update');
                return applyUpdate(frame);
            case 'error':
                showError(frame.kind, frame.errors);
                return;
            case 'clear':
                clear(frame.kind);
                return;
            case 'warn':
                // The server's own warning (the debug binary has another fingerprint). `console.warn` shows it in the
                // console and in LogBox, and the wrapper above sends it back as a `log` frame like any other call.
                parts.console.warn(frame.message);
                return;
        }
    }

    function connect() {
        const opened = new parts.WebSocket(origin.replace(/^http/, 'ws') + '/__ferrobase/dev/ws');
        socket = opened;
        opened.onopen = () => {
            if (socket !== opened) {
                return;
            }
            open = true;
            /** @type {Extract<FerrobaseNativeFrame, { t: 'hello' }>} */
            const hello = {
                t: 'hello',
                client: shell.client,
                session: shell.session,
                build: shell.build,
                platform: shell.platform,
                secret: head.secret,
            };
            const fingerprint = readFingerprint(parts.one);
            if (fingerprint !== undefined) {
                hello.fingerprint = fingerprint;
            }
            send(hello);
            for (const frame of shell.queue.splice(0)) {
                send(frame);
            }
        };
        opened.onmessage = (event) => {
            /** @type {FerrobaseNativeServerFrame} */
            let frame;
            try {
                frame = JSON.parse(String(event.data));
            } catch (error) {
                // A frame that is not JSON is dropped; the socket goes on.
                warn.call(parts.console, '[ferrobase dev] a frame of the server is not JSON:', String(event.data).slice(0, 200), String(error));
                return;
            }
            frames = frames.then(() => run(frame)).catch((error) => {
                warn.call(parts.console, '[ferrobase dev] a frame failed:', String(error));
            });
        };
        opened.onclose = (event) => {
            if (socket !== opened || stopped) {
                return;
            }
            socket = null;
            open = false;
            if (event.code === CLOSE_SECRET) {
                // The bundle is of an earlier start of the dev server: the new bundle has the new secret.
                stopped = true;
                shell.reload('secret');
                return;
            }
            if (event.code === CLOSE_BEHIND) {
                // The client fell behind the frames of the server and cannot know what it missed (as the 5d shell).
                stopped = true;
                reloadNow('behind');
                return;
            }
            // The same client id (5d ruling D34).
            parts.setTimeout(connect, RECONNECT_MS);
        };
    }

    shell.send = send;
    shell.load = load;
    shell.showError = showError;
    shell.reload = (reason) => {
        if (heldReload === null) {
            heldReload = reason;
        } else if (heldReload === undefined) {
            reloadFor(shell.build, reason);
        }
    };
    for (const level of LEVELS) {
        const first = parts.console[level];
        parts.console[level] = (...args) => {
            first.apply(parts.console, args);
            if (sending) {
                return;
            }
            send({ t: 'log', level, message: cut(args.map(text).join(' ')) });
        };
    }
    connect();
    for (const call of shell.kept.splice(0)) {
        call(shell);
    }
}

globalThis.__ferrobase_dev__.connect = start;
const server = getDevServer();
// What `devServerUrl()` of `@ferrobase/client` reads. The client does not import React Native: a client that an app links
// (`link:`) resolves its imports from its own directory, which has no React Native.
globalThis.__ferrobase_dev_server__ = { url: server.url, bundleLoadedFromServer: server.bundleLoadedFromServer };
start({
    DevSettings,
    LogBox,
    TurboModuleRegistry,
    LogBoxData,
    URL: /** @type {FerrobaseNativeParts['URL']} */ (/** @type {unknown} */ (globalThis.URL)),
    WebSocket: /** @type {FerrobaseNativeParts['WebSocket']} */ (/** @type {unknown} */ (globalThis.WebSocket)),
    fetch: /** @type {FerrobaseNativeParts['fetch']} */ (/** @type {unknown} */ (globalThis.fetch)),
    setTimeout: (run, ms) => globalThis.setTimeout(run, ms),
    clearTimeout: (timer) => globalThis.clearTimeout(/** @type {ReturnType<typeof globalThis.setTimeout>} */ (timer)),
    origin: server.url,
    console: /** @type {FerrobaseNativeParts['console']} */ (/** @type {unknown} */ (console)),
    one: /** @type {Record<string, unknown>} */ (/** @type {unknown} */ (One)),
});
