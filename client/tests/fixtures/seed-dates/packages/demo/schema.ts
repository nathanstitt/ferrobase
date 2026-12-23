// The schema of the seed dates fixture (tests/seed-dates-test-server.test.ts): a note with the dates of the seed clock,
// readable by each user.
import { and, collection, date, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    notes: collection({
        fields: { title: text({ required: true }), due: date(), start: text() },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
