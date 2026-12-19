import { defineSeed } from '@ferrobase/client/seed'

// The seed of the drive package (DAV spec section 22), in each environment: Ann, Bob and Carl; Ann's root folder
// `Documents` with the folder `Shared`, which holds three files and has a `reader` share to Bob; and Bob's root folder
// `Bob files`. Carl has no row and no share. Ann has the same values as in the seed of `notes`, which makes her too.
export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', name: 'Ann', role: 'member', password: 'seed-password' })
    const bob = await ctx.users.create({ email: 'bob@example.test', name: 'Bob', role: 'member', password: 'seed-password' })
    await ctx.users.create({ email: 'carl@example.test', name: 'Carl', role: 'member', password: 'seed-password' })

    const documents = ctx.id('documents')
    const shared = ctx.id('shared')
    // A put runs one at a time: each one waits for the one before it. A parent comes before the rows below it.
    await ctx.put('drive/items', { id: documents, name: 'Documents', is_folder: true, owner: ann.id, parent: null })
    await ctx.put('drive/items', { id: shared, name: 'Shared', is_folder: true, owner: ann.id, parent: documents })
    for (const name of ['a.txt', 'b.txt', 'c.pdf']) {
        const stored = await ctx.files.put(await ctx.assets.read(name), { name })
        await ctx.put('drive/items', { id: ctx.id(name), name, is_folder: false, file: stored.id, owner: ann.id, parent: shared })
    }
    await ctx.put('drive/shares', { id: ctx.id('shared-bob'), item: shared, user: bob.id, role: 'reader' })
    await ctx.put('drive/items', { id: ctx.id('bob-files'), name: 'Bob files', is_folder: true, owner: bob.id, parent: null })
})
