// The operator package of the operation tests, version 1.1.0: items with a file and a pinned flag.
import { and, bool, collection, defineSchema, file, text } from '@ferrobase/client/schema'

export default defineSchema({
    items: collection({
        fields: {
            title: text({ required: true }),
            attachment: file(),
            pinned: bool(),
        },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
