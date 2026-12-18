// The operator package of the operation tests, version 1.0.0: items with a file.
import { and, collection, defineSchema, file, text } from '@ferrobase/client/schema'

export default defineSchema({
    items: collection({
        fields: {
            title: text({ required: true }),
            attachment: file(),
        },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
