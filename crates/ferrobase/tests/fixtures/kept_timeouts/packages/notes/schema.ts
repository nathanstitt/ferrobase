// The schema of the tests of the writes that end at a hook limit (`crates/ferrobase/tests/kept_timeouts.rs`). A user
// reads and writes only the rows that the user owns: the rule of the lowest role, such as the preferences of a guest.
import { collection, defineSchema, eq, json, text, user } from '@ferrobase/client/schema'

const own = {
    read: (row) => eq(row.owner, user.id),
    create: (row) => eq(row.owner, user.id),
    update: (row) => eq(row.owner, user.id),
    delete: (row) => eq(row.owner, user.id),
}

export default defineSchema({
    // The rows of a large batch: a `beforeCommit` hook reads them.
    notes: collection({
        fields: {
            title: text({ required: true }),
            owner: text({ required: true }),
            data: json(),
        },
        rules: own,
    }),
    // One entry for each change of a note, which a `beforeCommit` hook writes in the transaction of the change.
    audit: collection({
        fields: {
            owner: text({ required: true }),
            resource: text({ required: true }),
            verb: text({ required: true }),
        },
        rules: own,
    }),
    // One row of a user with a large `json` field: a `before` hook reads it.
    prefs: collection({
        fields: {
            owner: text({ required: true }),
            tag: text(),
            data: json(),
        },
        rules: own,
    }),
})
