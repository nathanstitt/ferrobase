// The schema of `calendar` 1.1.0: one collection, whose migration a failed upgrade must not run.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    weeks: collection({
        fields: {
            title: text({ required: true }),
        },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
