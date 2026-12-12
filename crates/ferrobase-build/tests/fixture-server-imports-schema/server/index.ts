import { hooks } from 'ferrobase:server'
import schema from '../packages/notes/schema'

hooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => {
    record.title = String(schema)
})
