import { bool, collection, defineSchema, eq, or, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    notes: collection({
        fields: {
            title: text({ required: true }),
            private: bool({ required: true }),
            // A user id. It becomes a relation to `users` when the core adds that collection.
            owner: text({ required: true }),
        },
        rules: {
            read: (note) => or(eq(note.private, false), eq(note.owner, user.id)),
            create: (note) => eq(note.owner, user.id),
            update: (note) => eq(note.owner, user.id),
            delete: (note) => eq(note.owner, user.id),
        },
    }),
})
