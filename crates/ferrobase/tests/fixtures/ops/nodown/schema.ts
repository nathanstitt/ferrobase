// An operator package whose migration has no down section.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    marks: collection({
        fields: {
            label: text({ required: true }),
        },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
