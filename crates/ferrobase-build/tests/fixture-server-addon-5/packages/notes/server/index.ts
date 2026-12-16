import { hooks } from 'ferrobase:server'
import addon from 'addon-5'

hooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => {
    record.title = String(addon)
})
