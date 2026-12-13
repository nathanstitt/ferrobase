// @ts-check
// The native shell of the dev client, phase 1 (spec 9 of part 5e). It is in the prelude of a native dev bundle, after
// the prelude's own text and before Rolldown's runtime, so it uses nothing of React Native. It makes
// `globalThis.__ferrobase_dev__` from the head line (`var __FERROBASE_DEV__={…};`), with each member of the shell
// contract (`tools/dev-client/types.d.ts`), before the runtime reads it. Frames wait in `queue`; a call of `reload`,
// `load` or `showError` waits in `kept`. Phase 2 (`dev_shell.js`) connects the socket and runs what waited.
(() => {
    /** The most `log` frames that wait for the socket: the oldest goes first. Other frames never go. */
    const LOG_LIMIT = 256;
    const head = globalThis.__FERROBASE_DEV__;

    /** @type {FerrobaseDevShell & FerrobaseNativeShell} */
    const shell = {
        client: head.client,
        session: head.session,
        build: head.build,
        platform: head.platform,
        queue: [],
        kept: [],
        connect: null,
        enqueue(frame) {
            const queue = shell.queue;
            if (frame.t === 'log' && queue.filter((each) => each.t === 'log').length >= LOG_LIMIT) {
                queue.splice(
                    queue.findIndex((each) => each.t === 'log'),
                    1
                );
            }
            queue.push(frame);
        },
        send(frame) {
            shell.enqueue(frame);
        },
        reload(reason) {
            shell.kept.push((connected) => connected.reload(reason));
        },
        load(url) {
            return new Promise((resolve, reject) => {
                shell.kept.push((connected) => {
                    connected.load(url).then(resolve, reject);
                });
            });
        },
        showError(kind, errors) {
            shell.kept.push((connected) => connected.showError(kind, errors));
        },
    };
    globalThis.__ferrobase_dev__ = shell;
})();
