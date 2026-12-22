// The extra fields of `users` for the type tests of `ferrobase:server` (tests/server-types.test.ts).
import { and, eq, extendUsers, json, text, user } from '@ferrobase/client/schema'

export default extendUsers({
    fields: { nickname: text(), metadata: json() },
    fieldRules: {
        nickname: { read: () => and(), write: (row) => eq(row.id, user.id) },
        metadata: { read: () => and() },
    },
})
