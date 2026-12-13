// The schema of the tests of the caller of a route (`tests/routes_auth.rs`): the package `app` of the auth test server.
// `notes` is open; `proved` and `kinds` read by a value of the session of the caller.
import { and, collection, defineSchema, eq, session, text } from '@ferrobase/client/schema'

export default defineSchema({
    notes: collection({
        fields: {
            title: text(),
        },
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
    // A row is read only by a session that proved a second factor.
    proved: collection({
        fields: {
            title: text(),
        },
        rules: {
            read: () => eq(session.mfa, true),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
    // A row is read only by a session of the kind `user`: an API token and impersonation see none.
    kinds: collection({
        fields: {
            title: text(),
        },
        rules: {
            read: () => eq(session.kind, 'user'),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
