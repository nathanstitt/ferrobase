import { hooks } from 'ferrobase:server'
import { stamp } from 'has-postinstall'

hooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => {
    record.title = stamp(record.title)
})
