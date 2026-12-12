// The schema of the package `notes` for the type tests of `ferrobase:server` (tests/server-types.test.ts).
import { and, bool, collection, date, defineSchema, enumOf, eq, int, json, or, relation, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    authors: collection({
        fields: {
            name: text({ required: true }),
            user: relation('users', { required: true, unique: true, onDelete: 'cascade' }),
        },
        rules: {
            read: () => and(),
            create: (author) => eq(author.user, user.id),
        },
    }),
    notes: collection({
        fields: {
            title: text({ required: true }),
            private: bool({ required: true }),
            state: enumOf(['draft', 'done'], { default: 'draft' }),
            count: int({ default: 0 }),
            due: date(),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            author: relation('authors', { onDelete: 'setNull' }),
            meta: json<{ tags: string[] }>(),
        },
        rules: {
            read: (note) => or(eq(note.private, false), eq(note.owner, user.id)),
            create: (note) => eq(note.owner, user.id),
            delete: (note) => or(eq(note.owner, user.id), eq(user.role, 'admin')),
        },
    }),
})
