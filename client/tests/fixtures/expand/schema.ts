// A package of the client tests' own app (tests/global-setup.ts copies it into the copy of the
// example as `packages/expand`): notes with a forward link to authors and to a parent note, and comments
// with a back link to their note, for the tests of expand. Every user reads and changes every row.
import { and, collection, defineSchema, relation, text } from '@ferrobase/client/schema'

const open = { read: () => and(), create: () => and(), update: () => and(), delete: () => and() }

export default defineSchema({
    authors: collection({
        fields: {
            name: text({ required: true }),
            // The user that the author is; a link to a core collection.
            user: relation('users'),
        },
        rules: open,
    }),
    notes: collection({
        fields: {
            title: text({ required: true }),
            author: relation('authors'),
            // A self link: `parent` forward, `notes_via_parent` back.
            parent: relation('notes'),
        },
        indexes: [{ fields: ['parent'] }],
        rules: open,
    }),
    comments: collection({
        fields: {
            note: relation('notes', { required: true, onDelete: 'cascade' }),
            author: relation('authors'),
            body: text(),
        },
        indexes: [{ fields: ['note'] }],
        rules: open,
    }),
})
