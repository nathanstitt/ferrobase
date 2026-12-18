// The schema of the app of the operation tests: notes with a file and a search index.
import { and, collection, defineSchema, file, text } from '@ferrobase/client/schema'

const open = {
    read: () => and(),
    create: () => and(),
    update: () => and(),
    delete: () => and(),
}

export default defineSchema({
    notes: collection({
        fields: {
            title: text({ required: true }),
            attachment: file(),
        },
        rules: open,
        search: { fields: ['title'] },
    }),
})
