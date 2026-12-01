import { collection, defineSchema, eq, user } from '@ferrobase/client/schema'

// The core collections, which every app has. A user can read the row of that user; no client can
// create, update or delete a user: a missing rule denies.
export default defineSchema({
    users: collection({
        fields: {},
        rules: {
            read: (u) => eq(u.id, user.id),
        },
    }),
})
