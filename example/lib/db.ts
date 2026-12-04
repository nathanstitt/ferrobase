import { connect, ferrobaseAggregate, ferrobaseCollection, type FerrobaseRow } from '@ferrobase/client'
import { createCollection } from '@tanstack/react-db'
import { coreSchema, eq } from '@ferrobase/client/schema'
import schema from '../packages/notes/schema'
import { USERS, userIdOf } from './users'

/** A note as the app reads it; the type comes from `packages/notes/schema.ts`. */
export type Note = FerrobaseRow<typeof schema.notes>

const location = globalThis.location
const params = new URLSearchParams(location?.search ?? '')

// The slice has no authentication: the user comes from the URL, as a user id or the name of a user of `./users`. With no
// `user` in the URL, the page is the first fixed user's: the server takes only a ULID as a user id.
const user = params.get('user')
export const userId = user === null ? USERS[0].id : userIdOf(user)

const scheme = location?.protocol === 'https:' ? 'wss' : 'ws'
const wsUrl = `${scheme}://${location?.host ?? '127.0.0.1:4200'}/ws`

export const connection = connect({ url: wsUrl, userId })

export const notesCollection = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))

// The core `users` collection: a user reads only the own row, which holds the user's role.
export const usersCollection = createCollection(ferrobaseCollection({ connection, collection: coreSchema.users }))

// A live count of the public notes: one row, because there is no `groupBy`. The server counts the notes that the user may
// read, so a private note of another user never counts. The count can lag the list by up to the server's interval.
export const publicCountCollection = createCollection(
    ferrobaseAggregate({
        connection,
        package: 'notes',
        collection: schema.notes,
        where: (note) => eq(note.private, false),
        measures: [{ fn: 'count', as: 'total' }],
    })
)
