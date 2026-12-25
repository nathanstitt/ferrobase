// A `fields` list of a read names only fields of the collection, `id` and `_version`.
import { db } from 'ferrobase:server'

export async function badFields(id: string): Promise<void> {
    await db.find('notes/notes', { fields: ['nope'] }) // error here
    await db.get('notes/notes', id, { fields: ['nope'] }) // error here
}
