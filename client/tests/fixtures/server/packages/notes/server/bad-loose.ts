// A `fields` list typed as an array of names, not a tuple, can hold fewer names than its type: each named field is optional.
import { db } from 'ferrobase:server'

export async function badLoose(id: string, narrow: ('title' | 'count')[]): Promise<void> {
    const notes = await db.find('notes/notes', { fields: narrow })
    const count: number = notes[0]!.count // error here
    const one = await db.get('notes/notes', id, { fields: narrow })
    const title: string = one!.title // error here
}
