import { defineSeed } from '@ferrobase/client/seed'

export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', role: 'member', name: 'Ann', password: 'seed-password' })
    await ctx.put('demo/notes', { id: ctx.id('e1'), title: 'extra', owner: ann.id })
})
