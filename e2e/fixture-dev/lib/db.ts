import { connect, createFerrobaseCollection } from '@ferrobase/client'
import schema from '../packages/notes/schema'

/** The user of the page: `testId('alice')` of `e2e/test-id.ts`, the `--dev-user` that `startDev` gives. */
export const userId = '0616C696365000000000000000'

const location = globalThis.location
const scheme = location?.protocol === 'https:' ? 'wss' : 'ws'

export const connection = connect({ url: `${scheme}://${location?.host}/ws`, userId })

export const notesCollection = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
