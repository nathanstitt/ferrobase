// The listeners of the tests of JS listeners (`crates/ferrobase/tests/js_listeners.rs`). `notes.hello` greets with the
// address of the peer, signs in with `AUTH <token>`, and ends at `QUIT`; `notes.second` is a second name to bind; it greets with `SECOND`.
import { listeners } from 'ferrobase:server'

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
