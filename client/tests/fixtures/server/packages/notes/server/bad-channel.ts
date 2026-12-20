// A row rule of a channel checks the read or the update rule only: a delete rule cannot decide on a row id.
import { channels } from 'ferrobase:server'

channels.define('notes.drop', { subscribe: { row: 'notes/notes', can: 'delete' } }) // error here
