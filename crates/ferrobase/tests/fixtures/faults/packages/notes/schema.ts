// The schema of the fault tests (docs/specs/2026-12-06-js-runtime-3-design.md, section 16.4): an open note table, and a
// result table that the jobs and the `after` hooks write. The package is `notes`: the test server serves one package of
// that name.
import { and, collection, defineSchema, int, text } from '@ferrobase/client/schema'

const open = {
    read: () => and(),
    create: () => and(),
    update: () => and(),
    delete: () => and(),
}

export default defineSchema({
    notes: collection({
        fields: {
            title: text({ required: true }),
            // The id of the job that a hook of the property test enqueued for the note.
            job: text(),
        },
        rules: open,
    }),
    results: collection({
        fields: {
            name: text({ required: true }),
            attempt: int(),
            tag: text(),
        },
        rules: open,
    }),
})
