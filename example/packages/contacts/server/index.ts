import { hooks, registries, reject } from 'ferrobase:server'

// The entry of the DAV package: it serves the rows of `contacts/books` as CardDAV address books and the rows of
// `contacts/cards` as their cards, at `/dav/card/...` and at the alias `/contacts` (DAV spec sections 9.3 and 22). The
// index columns of a card are the values that DAV reads from its text; the web screen reads them.
registries.provide('dav.addressbooks', {
    name: 'contacts',
    aliases: ['/contacts'],
    // A card that DAV builds from the index is a 4.0 card.
    versions: ['4.0', '3.0'],
    parent: {
        collection: 'contacts/books',
        owner: 'owner',
        members: { collection: 'contacts/members', parent: 'book', user: 'user' },
        name: 'name',
        description: 'description',
        deletedAt: 'deleted_at',
    },
    objects: {
        collection: 'contacts/cards',
        parent: 'book',
        raw: 'vcf',
        mark: 'vcf_mark',
        href: 'dav_name',
        deletedAt: 'deleted_at',
        modified: 'updated',
        index: {
            uid: 'uid',
            fullName: 'full_name',
            givenName: 'given_name',
            familyName: 'family_name',
            email: 'email',
            phone: 'phone',
            org: 'org',
            title: 'title',
            note: 'note',
            kind: 'kind',
        },
    },
})

// The time of the last write of a card (the `REV` of a text that DAV builds from the index).
hooks.before('contacts/cards', 'create', ({ record }) => {
    record.updated = Date.now()
})

hooks.before('contacts/cards', 'update', ({ record }) => {
    record.updated = Date.now()
})

// A member may update the own members row (the update rule is the one of `calendar`). The rules cannot say more: a
// field rule has no `exists`. So:
// - `book` and `user` never change on an update, also for the owner. Else a user could add a membership to an own book
//   and then move it to a book of another user, where the update rule passes on both rows (`user` is the writer).
// - Only the owner of the book changes `role`. Else a `reader` could make itself a `writer`.
// - With no `old` row (a row that the user cannot read) the guard cannot find the book: it refuses each of the three
//   values. An update after an insert of the row in one write gets the row of the insert as `old`.
const refuseMemberChange = (field: string) =>
    reject('contacts_member_owner_only', 'Only the owner of the book changes the role of a membership; its book and user stay', { field })

hooks.guard('contacts/members', 'update', async ({ user, values, old, db }) => {
    for (const field of ['book', 'user'] as const) {
        if (values[field] !== undefined && (old === null || values[field] !== old[field])) throw refuseMemberChange(field)
    }
    if (values.role === undefined || (old !== null && values.role === old.role)) return
    if (old === null) throw refuseMemberChange('role')
    const book = await db.get('contacts/books', old.book)
    if (book === null || book.owner !== user.id) throw refuseMemberChange('role')
})
