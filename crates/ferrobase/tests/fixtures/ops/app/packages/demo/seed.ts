import { defineSeed } from '@ferrobase/client/seed'

export default defineSeed(async (ctx) => {
    await ctx.put('demo/notes', { id: ctx.id('n1'), title: 'first' })
})
