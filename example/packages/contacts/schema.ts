import { and, collection, date, defineSchema, enumOf, eq, exists, or, relation, type RuleExpr, text, user } from '@ferrobase/client/schema'

// The address books of the example app (DAV spec section 22), which the DAV package serves through its
// `dav.addressbooks` entry. The owner reads and changes a book. A member reads it; a member with the role `writer` also
// creates, changes and deletes its cards. So the seed has a shared book that is read-only.
//
// The three collections name each other in their rules. Each rule has the return type `RuleExpr`, so that TypeScript
// does not need the type of one constant to infer the type of the other.

const books = collection({
    fields: {
        owner: relation('users', { required: true, onDelete: 'cascade' }),
        name: text({ required: true }),
        description: text(),
        // The time of a soft delete; empty for a live book.
        deleted_at: date(),
    },
    indexes: [{ fields: ['owner'] }],
    rules: {
        read: (book): RuleExpr => or(eq(book.owner, user.id), exists(members, (member) => and(eq(member.book, book.id), eq(member.user, user.id)))),
        // On an update both the stored row and the new row must pass (README, "Rules"): the owner cannot give a book to
        // another user.
        create: (book): RuleExpr => eq(book.owner, user.id),
        update: (book): RuleExpr => eq(book.owner, user.id),
        delete: (book): RuleExpr => eq(book.owner, user.id),
    },
})

const members = collection({
    fields: {
        book: relation('books', { required: true, onDelete: 'cascade' }),
        user: relation('users', { required: true, onDelete: 'cascade' }),
        role: enumOf(['reader', 'writer'], { required: true }),
    },
    indexes: [{ fields: ['book', 'user'], unique: true }, { fields: ['user'] }],
    rules: {
        // The member and the owner of the book read the row. Only the owner adds and removes members.
        read: (member): RuleExpr =>
            or(eq(member.user, user.id), exists(books, (book) => and(eq(book.id, member.book), eq(book.owner, user.id)))),
        create: (member): RuleExpr => exists(books, (book) => and(eq(book.id, member.book), eq(book.owner, user.id))),
        // The same rule as the members of `calendar`. The guard of server/index.ts keeps `book` and `user` and lets only
        // the owner of the book change `role`, so a member's update of the own row cannot change a value.
        update: (member): RuleExpr =>
            or(eq(member.user, user.id), exists(books, (book) => and(eq(book.id, member.book), eq(book.owner, user.id)))),
        delete: (member): RuleExpr => exists(books, (book) => and(eq(book.id, member.book), eq(book.owner, user.id))),
    },
})

const cards = collection({
    fields: {
        book: relation('books', { required: true, onDelete: 'cascade' }),
        // The raw `.vcf` text that a DAV client stored; empty for a card that the web app made.
        vcf: text(),
        // The mark of the index values that the raw text holds (DAV spec 16.2): empty when no write changed them.
        vcf_mark: text(),
        // The resource name that the DAV client chose (`<name>.vcf`).
        dav_name: text(),
        // The index columns: DAV fills them from the text, and the web app reads and writes them.
        uid: text({ required: true }),
        full_name: text(),
        given_name: text(),
        family_name: text(),
        // The preferred email in lower case, else the first.
        email: text(),
        phone: text(),
        org: text(),
        title: text(),
        note: text(),
        kind: enumOf(['individual', 'group'], { required: true }),
        // The time of the last write; the server code sets it.
        updated: date(),
        deleted_at: date(),
    },
    indexes: [
        { fields: ['book', 'dav_name'], unique: true },
        { fields: ['book', 'uid'] },
        { fields: ['book', 'full_name'] },
        { fields: ['book', 'email'] },
    ],
    rules: {
        // The owner of the book and each member read a card. The owner and a member with the role `writer` write it. On
        // an update both the stored row and the new row must pass: a card cannot move into a book that the user cannot
        // write to.
        read: (card): RuleExpr =>
            or(
                exists(books, (book) => and(eq(book.id, card.book), eq(book.owner, user.id))),
                exists(members, (member) => and(eq(member.book, card.book), eq(member.user, user.id)))
            ),
        create: (card): RuleExpr =>
            or(
                exists(books, (book) => and(eq(book.id, card.book), eq(book.owner, user.id))),
                exists(members, (member) => and(eq(member.book, card.book), eq(member.user, user.id), eq(member.role, 'writer')))
            ),
        update: (card): RuleExpr =>
            or(
                exists(books, (book) => and(eq(book.id, card.book), eq(book.owner, user.id))),
                exists(members, (member) => and(eq(member.book, card.book), eq(member.user, user.id), eq(member.role, 'writer')))
            ),
        delete: (card): RuleExpr =>
            or(
                exists(books, (book) => and(eq(book.id, card.book), eq(book.owner, user.id))),
                exists(members, (member) => and(eq(member.book, card.book), eq(member.user, user.id), eq(member.role, 'writer')))
            ),
    },
})

export default defineSchema({ books, members, cards })
