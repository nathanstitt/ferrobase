// The session and the connection of the page. The connection has an offline queue, so the local Yjs documents survive a
// reload; a queue needs a signed-in user (an `Auth`, not a bare token).
import { connect, indexedDbQueue } from '@ferrobase/client'
import { createAuth } from '@ferrobase/client/auth'
import { createFerrobaseContext } from '@ferrobase/client/react'
import schema from '../packages/docs/schema'

const location = globalThis.location

export const auth = createAuth({ url: location === undefined ? 'http://127.0.0.1' : location.origin })

/** The user of the seed. */
const EMAIL = 'alice@example.test'
const PASSWORD = 'alice example password 1'

async function start(): Promise<void> {
    await auth.start()
    if (auth.state === 'signedOut') await auth.signIn(EMAIL, PASSWORD)
}

if (location !== undefined) start().catch((cause: unknown) => globalThis.reportError?.(cause))

function open(userId: string) {
    const connection = connect({ url: `ws://${location.host}/ws`, auth, queue: indexedDbQueue() })
    const context = createFerrobaseContext(connection, userId)
    return { connection, context, docs: context.collection({ package: 'docs', collection: schema.docs }) }
}

let opened: ReturnType<typeof open> | null = null

/** The signed-in user, or the user of the last session until the first refresh answers. */
export function shownUser(): string | null {
    if (auth.state === 'signedIn') return auth.user?.id ?? null
    return auth.state === 'unknown' ? auth.lastUserId : null
}

export function dbFor(userId: string) {
    opened ??= open(userId)
    return opened
}
