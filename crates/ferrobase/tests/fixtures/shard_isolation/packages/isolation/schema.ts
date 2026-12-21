// One open collection: the items that the raw SQL of the package reads.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    items: collection({
        fields: { title: text({ required: true }) },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
