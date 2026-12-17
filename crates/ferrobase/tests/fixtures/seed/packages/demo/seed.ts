import { defineSeed } from '@ferrobase/client/seed'

export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', role: 'member', name: 'Ann', password: 'seed-password' })
    const titles = new TextDecoder().decode(await ctx.assets.read('seed-titles.txt')).trim()
    await ctx.put('demo/notes', { id: ctx.id('n1'), title: 'first', owner: ann.id })
    await ctx.put('demo/notes', { id: ctx.id('n2'), title: titles, owner: ann.id })
    if (ctx.env === 'demo') {
        await ctx.put('demo/notes', { id: ctx.id('n3'), title: 'demo only', owner: ann.id })
    }
})
