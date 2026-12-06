// A filter on the fields of another collection.
import { eq } from '@ferrobase/client/filter'
import { db } from 'ferrobase:server'
import { fields } from './ferrobase-fields.ts'

const author = fields['notes/authors']

export async function run(): Promise<void> {
    await db.find('notes/notes', { where: eq(author.name, 'Ann') }) // error here
}
