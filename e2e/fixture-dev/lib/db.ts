import { connect, createFerrobaseCollection } from '@ferrobase/client'
import schema from '../packages/notes/schema'

/** The user of the page: `testId('alice')` of `e2e/test-id.ts`, the user that `startDev` makes. */
export const userId = '0616C696365000000000000000'

const location = globalThis.location
const scheme = location?.protocol === 'https:' ? 'wss' : 'ws'

// The access token of alice, which `giveToken` of `e2e/dev-server.ts` puts on the page before it loads.
const token = (globalThis as { __ferrobaseE2eToken?: string }).__ferrobaseE2eToken ?? null

export const connection = connect({ url: `${scheme}://${location?.host}/ws`, auth: () => token })

export const notesCollection = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
