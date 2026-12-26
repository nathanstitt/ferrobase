import { collection, defineSchema, eq, file, int, or, relation, text, user, yjs } from '@ferrobase/client/schema'

// The rows of spec 2d section 16.1, with no `assets` and no `versions` collection. `owner` carries the row rules.
export default defineSchema({
    items: collection({
        fields: {
            name: text({ required: true }),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            doc: yjs({ protectedKeys: ['clientAuthors'], text: { field: 'body_text', from: 'xmlFragment:prosemirror' } }),
            body_text: text({ derived: true }),
            // The last export.
            file: file(),
            // The file that the document came from.
            source: file(),
            // The document sequence of `file`.
            export_seq: int(),
            // The input fingerprint of `file`.
            export_inputs: text(),
        },
        rules: {
            read: (item) => eq(item.owner, user.id),
            create: (item) => eq(item.owner, user.id),
            update: (item) => eq(item.owner, user.id),
            delete: (item) => eq(item.owner, user.id),
        },
        // No user passes these rules: only server code, with full authority, writes the files and their marks.
        fieldRules: {
            file: { write: () => or() },
            source: { write: () => or() },
            export_seq: { write: () => or() },
            export_inputs: { write: () => or() },
        },
    }),
})
