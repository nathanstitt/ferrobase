// The schema of e2e/yjs.spec.ts: each signed-in user reads and writes each document.
import { and, collection, defineSchema, text, yjs } from '@ferrobase/client/schema'

export default defineSchema({
    docs: collection({
        fields: {
            title: text(),
            body: yjs(),
        },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
