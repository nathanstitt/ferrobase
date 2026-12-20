// A small line protocol on a TCP port (spec section 7): the listener `notes.hello` greets, signs a client in with
// `AUTH <token>` (an API token or an access token), and ends at `QUIT`. A listener accepts nothing until the operator binds
// it (`listeners.bind`, for example `notes.hello=127.0.0.1:7000/plain`); `ferrobase dev` and `ferrobase test-server` bind
// it on 127.0.0.1 with a free port.
import { listeners } from 'ferrobase:server'

listeners.define<{ greeted: boolean }>('notes.hello', {
    port: 7000,
    closeReply: 'BYE\r\n',
    async onConnect(ctx) {
        await ctx.write('HELLO\r\n')
        return { state: { greeted: true } }
    },
    async onFrame(frame, ctx) {
        const line = new TextDecoder().decode(frame)
        if (line.startsWith('AUTH ')) {
            const user = await ctx.authenticate(line.slice(5))
            await ctx.write(`OK ${user.id}\r\n`)
            return
        }
        if (line === 'QUIT') {
            await ctx.write('BYE\r\n')
            return { close: true }
        }
        await ctx.write('ERR\r\n')
    },
})
