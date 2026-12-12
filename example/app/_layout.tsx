import { Slot, usePathname } from 'one'
import { useSyncExternalStore } from 'react'
import { StyleSheet, Text, View } from 'react-native'
import { auth } from '../lib/auth'
import { DbContext, dbFor } from '../lib/db'
import SignIn from './sign-in'

// The lab page of React Compiler reads no data, so it shows with no user (e2e/react-compiler.spec.ts). The invite page
// is for a person who has no session yet (e2e/invite.spec.ts).
const OPEN_PATHS: ReadonlySet<string> = new Set(['/memo', '/invite'])

// The user whose pages show: the signed-in user, or, until the first refresh answers, the user of the last session (an
// offline start opens that user's queue at once). Null: the sign-in page shows.
function shownUser(): string | null {
    if (auth.state === 'signedIn') return auth.user?.id ?? null
    if (auth.state === 'unknown') return auth.lastUserId
    return null
}

function useShownUser(): string | null {
    return useSyncExternalStore(auth.subscribe, shownUser)
}

const isSigningOut = () => auth.state === 'signingOut'

// While `auth.signOut()` runs, its `onSignOut` listeners delete the queue of the user. The sign-in form shows only
// after that, so that no sign-in starts beside a queue that is not deleted yet.
function SigningOut() {
    return (
        <View style={styles.screen} testID="signing-out">
            <Text>Signing out</Text>
        </View>
    )
}

export default function Layout() {
    const pathname = usePathname()
    const userId = useShownUser()
    const signingOut = useSyncExternalStore(auth.subscribe, isSigningOut)
    if (OPEN_PATHS.has(pathname)) return <Slot />
    if (signingOut) return <SigningOut />
    if (userId === null) return <SignIn />
    return (
        <DbContext value={dbFor(userId)}>
            <Slot />
        </DbContext>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16 },
})
