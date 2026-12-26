import { FerrobaseProvider } from '@ferrobase/client/react'
import { Slot } from 'one'
import { useSyncExternalStore } from 'react'
import { auth, dbFor, shownUser } from '../lib/db'

// The pages show when a user is known; the prerender has none.
export default function Layout() {
    const userId = useSyncExternalStore(auth.subscribe, shownUser, () => null)
    if (userId === null) return null
    return (
        <FerrobaseProvider value={dbFor(userId).context}>
            <Slot />
        </FerrobaseProvider>
    )
}
