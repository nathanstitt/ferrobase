import { connect, ferrobaseCollection } from '@ferrobase/client'
import { createCollection } from '@tanstack/react-db'

export interface Note {
    id: string
    title: string
    private: boolean
    owner: string
}

const location = globalThis.location
const params = new URLSearchParams(location?.search ?? '')

// The slice has no authentication: the user id comes from the URL.
export const userId = params.get('user') ?? 'anonymous'

const scheme = location?.protocol === 'https:' ? 'wss' : 'ws'
const wsUrl = `${scheme}://${location?.host ?? '127.0.0.1:4200'}/ws`

export const connection = connect({ url: wsUrl, userId })

export const notesCollection = createCollection(ferrobaseCollection<Note>({ connection, collection: 'notes/notes' }))
