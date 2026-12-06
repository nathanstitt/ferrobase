// An ordering on a bool field.
import { gt } from '@ferrobase/client/filter'
import { db } from 'ferrobase:server'
import { fields } from './ferrobase-fields.ts'

const note = fields['notes/notes']

export async function run(): Promise<void> {
    await db.find('notes/notes', { where: gt(note.private, false) }) // error here
}
