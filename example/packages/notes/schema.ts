import { and, bool, collection, defineSchema, eq, int, or, relation, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    // The name that the notes of a user show. The `name` of the core `users` row is written only by the server, so
    // the user writes this name here and the other users read it from here. The page makes the row with the user's
    // id as its id.
    authors: collection({
        fields: {
            name: text({ required: true }),
            // One author row for each user; deleting the user deletes it.
            user: relation('users', { required: true, unique: true, onDelete: 'cascade' }),
            // The number of notes that show this author. The server code keeps it (its `beforeCommit` hook on notes).
            note_count: int({ required: true, default: 0 }),
        },
        rules: {
            // Every signed-in user reads every name.
            read: () => and(),
            create: (author) => eq(author.user, user.id),
            update: (author) => eq(author.user, user.id),
            delete: (author) => eq(author.user, user.id),
        },
        fieldRules: {
            // No user passes this rule: only server code, with full authority, writes the count.
            note_count: { write: () => or() },
        },
    }),
    notes: collection({
        fields: {
            title: text({ required: true }),
            private: bool({ required: true }),
            // The user who owns the note; deleting the user deletes the notes.
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            // The author whose name the note shows; null when the owner had no author row. Deleting the author
            // keeps the note.
            author: relation('authors', { onDelete: 'setNull' }),
        },
        rules: {
            read: (note) => or(eq(note.private, false), eq(note.owner, user.id)),
            create: (note) => eq(note.owner, user.id),
            update: (note) => eq(note.owner, user.id),
            // An admin can delete any note.
            delete: (note) => or(eq(note.owner, user.id), eq(user.role, 'admin')),
        },
        // The search box of the page searches the titles.
        search: { fields: ['title'] },
    }),
})
