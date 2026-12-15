import { hooks } from 'ferrobase:server'
import { slug } from 'pure-esm'
import cjs from 'pure-cjs'

hooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => {
    record.title = `${cjs.prefix}${slug(record.title)}`
})
