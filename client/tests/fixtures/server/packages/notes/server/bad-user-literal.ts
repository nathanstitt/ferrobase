// A hand-written node of the client's tree (the user value of a rule) is not a filter.
import { db } from 'ferrobase:server'

export async function run(): Promise<void> {
    await db.find('notes/notes', { where: { user: 'id' } }) // error here
}
