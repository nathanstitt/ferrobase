// The schema of the tests of the caller of a route (`tests/routes_auth.rs`): the package `demo` of the auth test server.
// `notes` is open; `proved`, `kinds` and `admins` rule by a value of the session or of the user of the caller.
import { and, collection, defineSchema, eq, session, text, user } from '@ferrobase/client/schema'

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
    // A row is created only by a user whose role is `admin` now.
    admins: collection({
        fields: {
            title: text(),
        },
        rules: {
            read: () => and(),
            create: () => eq(user.role, 'admin'),
            update: () => and(),
            delete: () => and(),
        },
    }),
})
