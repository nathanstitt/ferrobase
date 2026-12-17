import { defineSeed } from '@ferrobase/client/seed'

// The seed of the example app: one user and three notes. The `dev` environment adds ten more, so that a developer
// sees a list that fills a page. The seed does no work at its top level; the work is in the function below.
export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({
        email: 'ann@example.test',
        name: 'Ann',
        role: 'member',
        password: 'seed-password',
    })
    const titles = ['First note', 'Second note', 'Third note']
    if (ctx.env === 'dev') {
        for (let number = 4; number <= 13; number++) titles.push(`Note number ${number}`)
    }
    // A put runs one at a time: each one waits for the one before it.
    for (const [index, title] of titles.entries()) {
        await ctx.put('notes/notes', { id: ctx.id(`note-${index + 1}`), title, private: false, owner: ann.id })
    }
})
