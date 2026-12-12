import { hooks } from 'ferrobase:server'
import addon from 'addon-1'

hooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => {
    record.title = String(addon)
})
