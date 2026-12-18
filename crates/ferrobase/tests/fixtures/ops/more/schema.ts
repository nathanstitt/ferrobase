// A package that the start tests add to the app: one collection with no peer.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    items: collection({
        fields: {
            name: text({ required: true }),
        },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
