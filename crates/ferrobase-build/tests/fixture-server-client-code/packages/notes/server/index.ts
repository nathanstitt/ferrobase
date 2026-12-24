import { hooks } from 'ferrobase:server'
import { send } from 'mailer'

hooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => {
    record.title = send()
})
