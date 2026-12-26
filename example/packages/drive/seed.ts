import { defineSeed } from '@ferrobase/client/seed'

// The seed of the drive package (DAV spec section 22), in each environment: Ann, Bob and Carl; Ann's root folder
// `Documents` with the folder `Shared`, which holds three files and has a `reader` share to Bob; and Bob's root folder
// `Bob files`. Carl has no row and no share. Ann has the same values as in the seed of `notes`, which makes her too.
// The CPU time of a hook call of this seed, against the record and commit limits of 100 ms (measured 2026-12-24 on a
// loaded machine, 30 runs): p50 at most 0.2 ms and maximum 0.9 ms with a release build, p50 at most 1.3 ms and maximum
// 2.7 ms with a debug build. Each put writes one row, so a smaller batch is not possible.
export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', name: 'Ann', role: 'member', password: 'seed-password' })
    const bob = await ctx.users.create({ email: 'bob@example.test', name: 'Bob', role: 'member', password: 'seed-password' })
    await ctx.users.create({ email: 'carl@example.test', name: 'Carl', role: 'member', password: 'seed-password' })

    const documents = ctx.id('documents')
    const shared = ctx.id('shared')
    // A put runs one at a time: each one waits for the one before it. A parent comes before the rows below it.
    await ctx.put('drive/items', { id: documents, name: 'Documents', is_folder: true, owner: ann.id, parent: null })
    await ctx.put('drive/items', { id: shared, name: 'Shared', is_folder: true, owner: ann.id, parent: documents })
    // Each file claims its type: the files service finds no type in the bytes of a text file, and DAV gives the stored type
    // as `getcontenttype`.
    const files: [string, string][] = [['a.txt', 'text/plain'], ['b.txt', 'text/plain'], ['c.pdf', 'application/pdf']]
    for (const [name, type] of files) {
        const stored = await ctx.files.put(await ctx.assets.read(name), { name, type })
        await ctx.put('drive/items', { id: ctx.id(name), name, is_folder: false, file: stored.id, owner: ann.id, parent: shared })
    }
    await ctx.put('drive/shares', { id: ctx.id('shared-bob'), item: shared, user: bob.id, role: 'reader' })
    await ctx.put('drive/items', { id: ctx.id('bob-files'), name: 'Bob files', is_folder: true, owner: bob.id, parent: null })
})
