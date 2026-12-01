import { bool, collection, defineSchema, eq, or, relation, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    notes: collection({
        fields: {
            title: text({ required: true }),
            private: bool({ required: true }),
            // The user who owns the note; deleting the user deletes the notes.
            owner: relation('users', { required: true, onDelete: 'cascade' }),
        },
        rules: {
            read: (note) => or(eq(note.private, false), eq(note.owner, user.id)),
            create: (note) => eq(note.owner, user.id),
            update: (note) => eq(note.owner, user.id),
            // An admin can delete any note.
            delete: (note) => or(eq(note.owner, user.id), eq(user.role, 'admin')),
        },
    }),
})
