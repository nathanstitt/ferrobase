import { connect, ferrobaseCollection, type FerrobaseRow } from '@ferrobase/client'
import { createCollection } from '@tanstack/react-db'
import { coreSchema } from '@ferrobase/client/schema'
import schema from '../packages/notes/schema'

/** A note as the app reads it; the type comes from `packages/notes/schema.ts`. */
export type Note = FerrobaseRow<typeof schema.notes>

const location = globalThis.location
const params = new URLSearchParams(location?.search ?? '')

// The slice has no authentication: the user id comes from the URL.
export const userId = params.get('user') ?? 'anonymous'

const scheme = location?.protocol === 'https:' ? 'wss' : 'ws'
const wsUrl = `${scheme}://${location?.host ?? '127.0.0.1:4200'}/ws`

export const connection = connect({ url: wsUrl, userId })

export const notesCollection = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))

// The core `users` collection: a user reads only the own row, which holds the user's role.
export const usersCollection = createCollection(ferrobaseCollection({ connection, collection: coreSchema.users }))
