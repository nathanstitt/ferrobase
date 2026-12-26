import { defineSeed } from '@ferrobase/client/seed'

// The seed of the contacts package (DAV spec section 22), in each environment: Ann and Bob (the same values as in the
// seed of `drive`); Ann's address books `Ann` and `Shared`, with a `reader` membership of Bob in `Shared`; Bob's address
// book `Bob`.
// - `Ann` holds a 4.0 card with three emails (`PREF=1` on the second) and a `PHOTO`, a 3.0 card from Apple
//   (`type=pref` on its second email), a card with the non-ASCII names `Zoë Ångström`, and the 4.0 group `Team`, whose
//   two `MEMBER` lines name the first and the third card.
// - `Shared` holds one card.
// - `Bob` holds one card and a 3.0 group from Apple (`X-ADDRESSBOOKSERVER-KIND:group`), whose
//   `X-ADDRESSBOOKSERVER-MEMBER` line names that card.
// The texts are the files of `seed-assets/`. The seed does not run the code of `dav`: each card below states the values
// of its index columns, which are the values that `dav` reads from its text (the `email` is the preferred EMAIL in lower
// case, else the first; `org` is the first part of ORG; `givenName` and `familyName` are the second and the first part
// of N). `vcf_mark` is empty, so a first GET finds no changed value and gives the stored bytes. An absent value, and an
// empty part of N, is null, as `dav` stores it.
export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', name: 'Ann', role: 'member', password: 'seed-password' })
    const bob = await ctx.users.create({ email: 'bob@example.test', name: 'Bob', role: 'member', password: 'seed-password' })

    const annBook = ctx.id('ann_book')
    const sharedBook = ctx.id('shared_book')
    const bobBook = ctx.id('bob_book')
    // A put runs one at a time: each one waits for the one before it. A book comes before its members and cards.
    await ctx.put('contacts/books', { id: annBook, owner: ann.id, name: 'Ann', description: null })
    await ctx.put('contacts/books', { id: sharedBook, owner: ann.id, name: 'Shared', description: 'The cards that Ann shares with Bob' })
    await ctx.put('contacts/books', { id: bobBook, owner: bob.id, name: 'Bob', description: null })
    await ctx.put('contacts/members', { id: ctx.id('shared-bob'), book: sharedBook, user: bob.id, role: 'reader' })

    // RFC 6350 texts end each line with CRLF. The asset files have LF, so that an editor or git keeps them as they are;
    // the seed stores the CRLF form.
    const vcf = async (name: string) => new TextDecoder().decode(await ctx.assets.read(name)).replace(/\r?\n/g, '\r\n')
    const none = { given_name: null, family_name: null, email: null, phone: null, org: null, title: null, note: null }
    const card = { kind: 'individual' as const, vcf_mark: '', deleted_at: null, ...none }

    await ctx.put('contacts/cards', {
        ...card,
        id: ctx.id('card_pref'),
        book: annBook,
        vcf: await vcf('card-pref.vcf'),
        dav_name: 'card-pref.vcf',
        uid: '7d1c3a52-5b0e-4f7a-9a64-0c2f1e8b4a11',
        full_name: 'Petra Prefer',
        given_name: 'Petra',
        family_name: 'Prefer',
        // The second EMAIL, which has PREF=1, in lower case.
        email: 'petra@example.test',
        phone: '+49 30 1234567',
        org: 'Example Ltd',
        title: 'Engineer',
        note: 'Three emails. The second is the preferred one.',
    })
    await ctx.put('contacts/cards', {
        ...card,
        id: ctx.id('apple_card'),
        book: annBook,
        vcf: await vcf('apple-card.vcf'),
        dav_name: 'apple-card.vcf',
        uid: '2f6b9e10-8c3d-4a57-b1e2-5d9f7a3c6e22',
        full_name: 'Johnny Appleseed',
        given_name: 'Johnny',
        family_name: 'Appleseed',
        // The second EMAIL, which has type=pref, in lower case.
        email: 'johnny@example.test',
        phone: '+1 555 0100',
        org: 'Orchard Inc.',
        title: 'Gardener',
    })
    await ctx.put('contacts/cards', {
        ...card,
        id: ctx.id('zoe_card'),
        book: annBook,
        vcf: await vcf('zoe.vcf'),
        dav_name: 'zoe.vcf',
        uid: 'c4e8a1f3-6d2b-4e9c-8f70-1a3b5c7d9e33',
        full_name: 'Zoë Ångström',
        given_name: 'Zoë',
        family_name: 'Ångström',
        email: 'zoe@example.test',
    })
    await ctx.put('contacts/cards', {
        ...card,
        id: ctx.id('ann_group'),
        book: annBook,
        vcf: await vcf('team.vcf'),
        dav_name: 'team.vcf',
        uid: '9a0b1c2d-3e4f-4a5b-8c6d-7e8f9a0b1c44',
        kind: 'group',
        full_name: 'Team',
    })
    await ctx.put('contacts/cards', {
        ...card,
        id: ctx.id('shared_card'),
        book: sharedBook,
        vcf: await vcf('shared-card.vcf'),
        dav_name: 'shared-card.vcf',
        uid: '5e6f7a8b-9c0d-4e1f-a2b3-c4d5e6f7a855',
        full_name: 'Sam Shared',
        given_name: 'Sam',
        family_name: 'Shared',
        email: 'sam@example.test',
    })
    await ctx.put('contacts/cards', {
        ...card,
        id: ctx.id('bob_card'),
        book: bobBook,
        vcf: await vcf('bob-card.vcf'),
        dav_name: 'bob-card.vcf',
        uid: '1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d66',
        full_name: 'Dana Driver',
        given_name: 'Dana',
        family_name: 'Driver',
        email: 'dana@example.test',
        phone: '+44 20 7946 0000',
    })
    await ctx.put('contacts/cards', {
        ...card,
        id: ctx.id('bob_group'),
        book: bobBook,
        vcf: await vcf('bob-group.vcf'),
        dav_name: 'bob-group.vcf',
        uid: '8e9f0a1b-2c3d-4e5f-9a6b-7c8d9e0f1a77',
        kind: 'group',
        full_name: 'Friends',
        // N:Friends;;;; — the first part only.
        family_name: 'Friends',
    })
})
