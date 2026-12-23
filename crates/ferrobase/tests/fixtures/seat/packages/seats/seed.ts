import { defineSeed } from '@ferrobase/client/seed'

// Each env seeds `ann`. The env `over` seeds three more members: with the cap of 3, the third is one too many.
export default defineSeed(async (ctx) => {
    await ctx.users.create({ email: 'ann@example.test', role: 'member', name: 'Ann', password: 'seed-password' })
    if (ctx.env === 'over') {
        for (const name of ['bob', 'cy', 'dan']) {
            await ctx.users.create({ email: `${name}@example.test`, role: 'member', name, password: 'seed-password' })
        }
    }
})
