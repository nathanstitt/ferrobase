// One open collection.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    items: collection({
        fields: { title: text({ required: true }) },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
