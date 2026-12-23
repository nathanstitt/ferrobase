// A read with SQL acts for a user, outside a transaction, and not in a guard: full authority, a transaction and a guard have no `read`.
import { db, hooks, type User } from 'ferrobase:server'

export async function noRead(user: User): Promise<void> {
    await db.read(async () => null) // error here
    await db.transaction(async (tx) => {
        await tx.read(async () => null) // error here
        await tx.as(user).read(async () => null) // error here
    })
}
hooks.guard('notes/notes', 'create', async ({ db }) => {
    await db.read(async () => null) // error here
})
