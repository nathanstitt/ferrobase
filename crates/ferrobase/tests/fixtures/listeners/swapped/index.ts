// The server code of `notes` after the swap of the tests W1-W4 (`crates/ferrobase/tests/js_listeners.rs`): a test copies
// it over `packages/notes/server/index.ts`, then sends `SIGHUP`. `notes.hello` greets with `HELLO2` and opens the gate of
// a held call of the old code with `OPEN`; `notes.second` is not defined; `notes.third` is new.
import { kv, listeners } from 'ferrobase:server'

const decoder = new TextDecoder()

listeners.define('notes.hello', {
    port: 7070,
    closeReply: 'BYE closing\r\n',
    async onConnect(ctx) {
        await ctx.write(`HELLO2 ${ctx.peer.address}\r\n`)
    },
    async onFrame(frame, ctx) {
        const line = decoder.decode(frame)
        if (line === 'OPEN') {
            await kv.set('gate', 1)
            await ctx.write('OPENED\r\n')
            return
        }
        if (line === 'QUIT') {
            await ctx.write('BYE\r\n')
            return { close: true }
        }
        await ctx.write('OK\r\n')
    },
})

listeners.define('notes.third', {
    port: 7072,
    async onConnect(ctx) {
        await ctx.write('THIRD\r\n')
    },
    onFrame() {},
})
