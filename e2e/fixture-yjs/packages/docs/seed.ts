// The seed of `ferrobase test-server` for e2e/yjs-refused.spec.ts: one user and one document with no content. The server
// gives the `yjs` field its document id.
import { defineSeed } from '@ferrobase/client/seed'

export default defineSeed(async (ctx) => {
    await ctx.users.create({ email: 'alice@example.test', name: 'Alice', role: 'member', password: 'alice example password 1' })
    await ctx.put('docs/docs', { id: ctx.id('doc'), title: 'Seeded' })
})
