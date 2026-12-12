// A field reference of another collection is not a filter.
import { db } from 'ferrobase:server'
import { fields } from './ferrobase-fields.ts'

const author = fields['notes/authors']

export async function run(): Promise<void> {
    await db.find('notes/notes', { where: author.name }) // error here
}
