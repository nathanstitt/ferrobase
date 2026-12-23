import { connect, ferrobaseAggregate, type FerrobaseRow, ferrobaseSearch } from '@ferrobase/client'
import { type HelpValues, helpValuesLoader } from '@ferrobase/client/packages'
import { createFerrobaseContext } from '@ferrobase/client/react'
import { createCollection } from '@tanstack/react-db'
import { eq, ferrobaseSchema } from '@ferrobase/client/schema'
import { checkAfterStale, running } from '@ferrobase/client/updates'
import { createContext, useContext } from 'react'
import { Platform } from 'react-native'
import schema from '../packages/notes/schema'
import { auth, serverUrl } from './auth'
import { queueStorage } from './queue-storage'

/** A note as the app reads it; the type comes from `packages/notes/schema.ts`. */
export type Note = FerrobaseRow<typeof schema.notes>

/** An author row: the name that the notes of one user show. */
export type Author = FerrobaseRow<typeof schema.authors>

const location = globalThis.location
const scheme = location?.protocol === 'https:' ? 'wss' : 'ws'
const wsUrl = `${scheme}://${location?.host ?? '127.0.0.1:4200'}/ws`

// What a native app tells the server of its generation (protocol 7): the update id that it runs, and its platform. When
// the server closes the connection with 4005 (a package operation changed the server), the app checks for an update at
// once; it reloads when one was fetched. When the server names an update that failed on this device, the state is
// `refused` with `stale: true`: the app waits for the operator. A page needs none of this: it reads its build from the
// page, and reloads itself.
const native = Platform.OS === 'ios' || Platform.OS === 'android' ? Platform.OS : null
const nativeGeneration =
    native === null
        ? {}
        : {
              build: running.updateId === '' ? null : running.updateId,
              platform: native,
              onStale: () => {
                  void checkAfterStale()
              },
          }

/** The connection and the collections of one signed-in user. */
export type Db = ReturnType<typeof openDb>

function openDb(userId: string) {
    // The token of each `hello` comes from `auth`. The offline write queue: each write is stored on the device before it
    // is sent (IndexedDB on the web, SQLite on native: `./queue-storage`), stays on the screen until the server answers,
    // and survives a reload and a restart. The queue is the user's own: `auth.signOut()` deletes it. With the queue, a
    // write's transaction settles when the write is stored; a refusal of the server comes through
    // `connection.queue.onRefused` and `refused()` (the page shows them).
    const connection = connect({ url: wsUrl, auth, queue: queueStorage, ...nativeGeneration })

    // `connection.queue` is set: `connect` got a `queue`.
    const writeQueue = connection.queue
    if (writeQueue === undefined) throw new Error('connect made no offline queue')

    // The value that the layout gives to the routes and screens of the packages (`FerrobaseProvider`). The shell makes
    // its collections through it too, so that the shell and a package share one instance of each collection.
    const context = createFerrobaseContext(connection, userId)

    // Each collection is registered with the connection, so that the client can put related rows into it and keep them
    // live. The page reads the notes through `notesCollection.fetchRelations('author')`: the server sends the author row
    // of each note with the notes (a prefetch), and the client keeps the author rows live through one key subscription of
    // `notes/authors` (the ids that the notes point to). The join on `authorsCollection` reads the rows from the store.
    const notesCollection = context.collection({ package: 'notes', collection: schema.notes })
    const authorsCollection = context.collection({ package: 'notes', collection: schema.authors })

    // The core `users` collection: a user reads the own row whole (it holds the user's role), and only the id and name
    // of the other rows.
    const usersCollection = context.collection({ collection: ferrobaseSchema.users })

    // The help values of the server (the help tokens and the conditions of hidden topics), asked when a help page first
    // needs them. The answer never rejects. A failure fails open: the help shows with empty values (each token its
    // fallback, each topic shown). The loader keeps an answer for the session, and a failure only until the next `ready`
    // of the connection (a reconnect, or a new token): then the next help page asks again. A new sign-in opens a new Db.
    const helpValues = helpValuesLoader(serverUrl, () => auth.accessToken())
    const stopHelpRetry = connection.onReady?.(() => helpValues.retry())
    const loadHelpValues = (): Promise<HelpValues> => helpValues.load()

    // The live search of the search box: the notes whose title holds every term of the text, newest first. The last term
    // is also a prefix, so the list follows the user's typing. The empty first text sends nothing: the list starts empty.
    // The server sends only the notes that the user may read, and keeps the list live as titles change.
    const notesSearchCollection = createCollection(
        ferrobaseSearch({ connection, package: 'notes', collection: schema.notes, text: '', prefix: true, limit: 20 })
    )

    // A live count of the public notes: one row, because there is no `groupBy`. The server counts the notes that the user
    // may read, so a private note of another user never counts. The count can lag the list by up to the server's interval.
    const publicCountCollection = createCollection(
        ferrobaseAggregate({
            connection,
            package: 'notes',
            collection: schema.notes,
            where: (note) => eq(note.private, false),
            measures: [{ fn: 'count', as: 'total' }],
        })
    )

    // Ends the Db: the listener of `ready` goes, then the connection closes.
    const close = () => {
        stopHelpRetry?.()
        connection.close()
    }

    return { userId, connection, close, context, loadHelpValues, writeQueue, notesCollection, authorsCollection, usersCollection, notesSearchCollection, publicCountCollection }
}

let current: Db | null = null

/**
 * The connection and the collections of `userId`: the same object while the user stays, a new one for another user.
 * A sign-out (or a session that the server ended, close 4003) closes the connection; the next sign-in opens a new one.
 */
export function dbFor(userId: string): Db {
    if (current?.userId === userId) return current
    current?.close()
    current = openDb(userId)
    return current
}

auth.subscribe(() => {
    if (auth.state !== 'signedOut' || current === null) return
    current.close()
    current = null
})

/** The {@link Db} of the signed-in user, which the layout gives to each page that needs one. */
export const DbContext = createContext<Db | null>(null)

/** The {@link Db} of the signed-in user. Only a page inside the layout's signed-in part calls it. */
export function useDb(): Db {
    const db = useContext(DbContext)
    if (db === null) throw new Error('useDb needs a signed-in user: the layout gives the Db only then')
    return db
}
