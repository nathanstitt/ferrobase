// @ts-check
// The native shell of the dev client, phase 2 (spec 9 of part 5e): the module `virtual:ferrobase-dev-native-shell`, which
// the native entry imports after React Native's set-up and before the routes. It opens the dev socket with React
// Native's `WebSocket`, sends `hello` and the frames that waited (phase 1, `dev_shell_head.js`), sends each `console`
// call as a `log` frame, loads a payload with the session secret, shows an error in LogBox, and reloads with
// `DevSettings.reload()`. `start` takes React Native's parts as one argument, so a test gives stand-ins.
import { DevSettings, LogBox } from 'react-native';
import getDevServer from 'react-native/Libraries/Core/Devtools/getDevServer';
import * as One from 'one';

/** The one delay before a new socket after a lost one (the 5d shell has the same one). */
const RECONNECT_MS = 1000;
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
        });
    }

    /** @param {string} url */
    function load(url) {
        const full = origin + url;
        return parts
            .fetch(full, { headers: { 'X-Ferrobase-Dev-Secret': head.secret } })
            .then((answer) => {
                if (!answer.ok) {
                    throw new Error('load ' + answer.status + ' ' + full);
                }
                return answer.text();
            })
            .then((code) => {
                const withUrl = globalThis.globalEvalWithSourceUrl;
                if (withUrl) {
                    return withUrl(code, full);
                }
                return (0, eval)(code + '\n//# sourceURL=' + full);
            });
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
                send({ t: 'applied', build: frame.build, result: 'reload' });
                shell.build = frame.build;
                reloadFor(frame.build, frame.reason);
                return;
            case 'update':
                // Stage 1: each update is a reload.
                send({ t: 'applied', build: frame.build, result: 'reload' });
                shell.build = frame.build;
                reloadFor(frame.build, 'update');
                return;
            case 'error':
                showError(frame.kind, frame.errors);
                return;
            case 'clear':
                parts.LogBox.clearAllLogs();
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
            const frame = JSON.parse(String(event.data));
            run(frame);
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
            // The same client id (5d ruling D34).
            parts.setTimeout(connect, RECONNECT_MS);
        };
    }

    shell.send = send;
    shell.load = load;
    shell.showError = showError;
    shell.reload = (reason) => reloadFor(shell.build, reason);
    for (const level of LEVELS) {
        const first = parts.console[level];
        parts.console[level] = (...args) => {
            first.apply(parts.console, args);
            if (sending) {
                return;
            }
            send({ t: 'log', level, message: args.map(text).join(' ').slice(0, MESSAGE_LIMIT) });
        };
    }
    connect();
    for (const call of shell.kept.splice(0)) {
        call(shell);
    }
}

globalThis.__ferrobase_dev__.connect = start;
start({
    DevSettings,
    LogBox,
    WebSocket: /** @type {FerrobaseNativeParts['WebSocket']} */ (/** @type {unknown} */ (globalThis.WebSocket)),
    fetch: /** @type {FerrobaseNativeParts['fetch']} */ (/** @type {unknown} */ (globalThis.fetch)),
    setTimeout: (run, ms) => globalThis.setTimeout(run, ms),
    origin: getDevServer().url,
    console: /** @type {FerrobaseNativeParts['console']} */ (/** @type {unknown} */ (console)),
    one: /** @type {Record<string, unknown>} */ (/** @type {unknown} */ (One)),
});
