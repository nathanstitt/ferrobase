import { defineSeed } from '@ferrobase/client/seed'

export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', role: 'member', name: 'Ann', password: 'seed-password' })
    const titles = new TextDecoder().decode(await ctx.assets.read('seed-titles.txt')).trim()
    // The dates of the clock (plan seed dates, Task 4). The put of n1 stays one line, as tests change the text of its title and
    // of its owner.
    const dates = { due: ctx.clock.at('+1d10m'), start: ctx.clock.dayAt({ months: -3, day: 1 }), anchor: ctx.clock.day }
    await ctx.put('demo/notes', { id: ctx.id('n1'), title: 'first', owner: ann.id, ...dates })
    await ctx.put('demo/notes', { id: ctx.id('n2'), title: titles, owner: ann.id })
    if (ctx.env === 'demo') {
        await ctx.put('demo/notes', { id: ctx.id('n3'), title: 'demo only', owner: ann.id })
    }
})
