// A second package with a `yjs` field: `notes` cannot register its trigger (ruling 70).
import { and, collection, defineSchema, yjs } from '@ferrobase/client/schema'

export default defineSchema({
    docs: collection({
        fields: {
            body: yjs(),
        },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
