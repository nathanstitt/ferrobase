// A record of a read with `fields` has only `id`, `_version` and the named fields: `count` is a field of the collection.
import { db } from 'ferrobase:server'

export async function badPicked(id: string): Promise<void> {
    const titles = await db.find('notes/notes', { fields: ['title'] })
    titles[0]!.count // error here
    const one = await db.get('notes/notes', id, { fields: ['title'] })
    one?.count // error here
}
