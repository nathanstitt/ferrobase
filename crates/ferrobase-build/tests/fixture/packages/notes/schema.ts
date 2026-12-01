import { bool, collection, defineSchema, eq, or, text, user } from '@ferrobase/client/schema'
import { titleField } from './fields.ts'

export default defineSchema({
    notes: collection({
        fields: {
            title: titleField(),
            private: bool({ default: false }),
            owner: text({ required: true }),
        },
        rules: {
            read: (note) => or(eq(note.private, false), eq(note.owner, user.id)),
            create: (note) => eq(note.owner, user.id),
        },
    }),
})
