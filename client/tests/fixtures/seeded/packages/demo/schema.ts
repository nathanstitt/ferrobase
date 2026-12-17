// The schema of the seeded fixture (tests/seed-test-server.test.ts): notes that the seed writes, readable by each user.
import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    notes: collection({
        fields: { title: text({ required: true }) },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
