// A field that `users` does not have: neither a built-in field nor an extra field of the app's `users.ts`.
import { db, type Rec } from 'ferrobase:server'

export async function run(id: string): Promise<unknown> {
    const rec: Rec<'users'> | null = await db.get('users', id)
    return rec?.nicknam // error here
}
