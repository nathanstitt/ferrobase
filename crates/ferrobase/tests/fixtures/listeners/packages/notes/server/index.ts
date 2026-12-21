// The listeners of the tests of JS listeners (`crates/ferrobase/tests/js_listeners.rs`). `notes.hello` greets with the
// address of the peer, signs in with `AUTH <token>`, holds a call at `HOLD` until the code after a swap
// (`tests/fixtures/listeners/swapped/index.ts`) opens the gate, and ends at `QUIT`; `notes.second` is a second name to
// bind; it greets with `SECOND`.
import { kv, listeners } from 'ferrobase:server'

const decoder = new TextDecoder()

listeners.define('notes.hello', {
    port: 7070,
    closeReply: 'BYE closing\r\n',
    async onConnect(ctx) {
        await ctx.write(`HELLO ${ctx.peer.address}\r\n`)
    },
    async onFrame(frame, ctx) {
        const line = decoder.decode(frame)
        if (line.startsWith('AUTH ')) {
            try {
                const user = await ctx.authenticate(line.slice('AUTH '.length))
                await ctx.write(`OK ${user.id}\r\n`)
            } catch {
                await ctx.write('NO\r\n')
            }
            return
        }
        if (line === 'HOLD') {
            await ctx.write('HOLDING\r\n')
            // The gate of a busy call: `OPEN` of the code after the swap sets the key. The timers of the tests are held,
            // so the loop reads again with no pause; each read gives the thread to other calls.
            while ((await kv.get('gate')) === null) {}
            await ctx.write('RELEASED\r\n')
            return
        }
        if (line === 'QUIT') {
            await ctx.write('BYE\r\n')
            return { close: true }
        }
        await ctx.write('OK\r\n')
    },
})

listeners.define('notes.second', {
    port: 7071,
    async onConnect(ctx) {
        await ctx.write('SECOND\r\n')
    },
    onFrame() {},
})
