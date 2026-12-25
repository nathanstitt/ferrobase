// The schema of the tests of the after-append trigger (`tests/yjs_trigger.rs`): `mode` tells the handler what to do,
// and `runs` holds one row for each run that ended.
import { and, collection, defineSchema, text, yjs } from '@ferrobase/client/schema'

const open = { read: () => and(), create: () => and(), update: () => and(), delete: () => and() }

export default defineSchema({
    docs: collection({
        fields: {
            body: yjs(),
            mode: text(),
        },
        rules: open,
    }),
    runs: collection({
        fields: {
            event: text(),
        },
        rules: open,
    }),
})
