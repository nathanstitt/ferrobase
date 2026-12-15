import { hooks } from 'ferrobase:server'
import { readConfig } from 'reads-fs'

hooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => {
    record.title = readConfig()
})
