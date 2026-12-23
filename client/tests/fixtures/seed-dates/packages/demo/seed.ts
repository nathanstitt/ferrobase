// The seed takes `at` and `dayAt` from `@ferrobase/client/seed`, so the seed bundle holds its own copy of the module, and
// `ctx.clock` is the anchor.
import { at, dayAt, defineSeed } from '@ferrobase/client/seed'

export default defineSeed(async (ctx) => {
    await ctx.users.create({ email: 'ann@example.test', role: 'member', name: 'Ann', password: 'seed-password' })
    const due = at('+1d10m', ctx.clock)
    const start = dayAt({ months: -3, day: 1 }, ctx.clock)
    await ctx.put('demo/notes', { id: ctx.id('first'), title: 'dated', due, start })
})
