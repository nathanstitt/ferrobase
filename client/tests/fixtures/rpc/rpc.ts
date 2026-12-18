// The function that the call tests (tests/rpc.test.ts) run on the real server. tests/global-setup.ts copies this file to
// `packages/notes/server/rpc.ts` of the app copy and imports it from the server code of the package.
import { rpc } from 'ferrobase:server'

/** Makes a note for the caller: its write goes through the rules of the caller. */
export const add = rpc.define('notes.add', async (args: { title: string }, ctx) => {
    const made = await ctx.db.create('notes/notes', { title: args.title, private: false, owner: ctx.user.id })
    return { id: made.id }
})
