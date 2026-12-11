import { connect, createFerrobaseCollection, ferrobaseAggregate, type FerrobaseRow, ferrobaseSearch } from '@ferrobase/client'
import { createCollection } from '@tanstack/react-db'
import { coreSchema, eq } from '@ferrobase/client/schema'
import schema from '../packages/notes/schema'
import { queueStorage } from './queue-storage'
import { USERS, userIdOf } from './users'

/** A note as the app reads it; the type comes from `packages/notes/schema.ts`. */
export type Note = FerrobaseRow<typeof schema.notes>

/** An author row: the name that the notes of one user show. */
export type Author = FerrobaseRow<typeof schema.authors>

const location = globalThis.location
const params = new URLSearchParams(location?.search ?? '')

// The slice has no authentication: the user comes from the URL, as a user id or the name of a user of `./users`. With no
// `user` in the URL, the page is the first fixed user's: the server takes only a ULID as a user id.
const user = params.get('user')
export const userId = user === null ? USERS[0].id : userIdOf(user)

const scheme = location?.protocol === 'https:' ? 'wss' : 'ws'
const wsUrl = `${scheme}://${location?.host ?? '127.0.0.1:4200'}/ws`

// The offline write queue: each write is stored on the device before it is sent (IndexedDB on the web, SQLite on
// native: `./queue-storage`), stays on the screen until the server answers, and survives a reload and a restart. With
// the queue, a write's transaction settles when the write is stored; a refusal of the server comes through
// `connection.queue.onRefused` and `refused()` (the page shows them).
export const connection = connect({ url: wsUrl, userId, queue: queueStorage })

// `connection.queue` is set: `connect` got a `queue`.
const madeQueue = connection.queue
if (madeQueue === undefined) throw new Error('connect made no offline queue')
export const writeQueue = madeQueue

// Each collection is registered with the connection, so that the client can put related rows into it and keep them
// live. The page reads the notes through `notesCollection.fetchRelations('author')`: the server sends the author row of
// each note with the notes (a prefetch), and the client keeps the author rows live through one key subscription of
// `notes/authors` (the ids that the notes point to). The join on `authorsCollection` reads the rows from the store.
export const notesCollection = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
export const authorsCollection = createFerrobaseCollection({ connection, package: 'notes', collection: schema.authors })

// The core `users` collection: a user reads the own row whole (it holds the user's role), and only the id and name
// of the other rows.
export const usersCollection = createFerrobaseCollection({ connection, collection: coreSchema.users })

// The live search of the search box: the notes whose title holds every term of the text, newest first. The last term is
// also a prefix, so the list follows the user's typing. The empty first text sends nothing: the list starts empty. The
// server sends only the notes that the user may read, and keeps the list live as titles change.
export const notesSearchCollection = createCollection(
    ferrobaseSearch({ connection, package: 'notes', collection: schema.notes, text: '', prefix: true, limit: 20 })
)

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
