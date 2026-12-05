import { bool, collection, defineSchema, eq, or, relation, text, user } from '@ferrobase/client/schema'

// The example's notes schema, with one rule literal that the web tests look for: a route imports
// this file for its collection handle, so the builder and the rules run in the browser too.
export default defineSchema({
    notes: collection({
        fields: {
            title: text({ required: true }),
            private: bool({ required: true }),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
        },
        rules: {
            read: (note) => or(eq(note.private, false), eq(note.owner, user.id), eq(note.title, 'MARKER_RULE_LITERAL')),
            create: (note) => eq(note.owner, user.id),
            update: (note) => eq(note.owner, user.id),
            delete: (note) => eq(note.owner, user.id),
        },
    }),
})
