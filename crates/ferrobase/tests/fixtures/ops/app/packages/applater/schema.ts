// A package of the app of the operation tests with no peer.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    things: collection({
        fields: {
            name: text({ required: true }),
        },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
