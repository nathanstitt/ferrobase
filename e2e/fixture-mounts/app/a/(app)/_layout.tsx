import { Redirect, Slot } from 'one'
import { useSyncExternalStore } from 'react'
import { Text, View } from 'react-native'
import { auth } from '../../../lib/auth'

const stateOf = () => auth.state

// The session gate: a page below `a/(app)` shows only to a signed-in user; a signed-out visit goes to the sign-in page.
export default function AppLayout() {
    const state = useSyncExternalStore(auth.subscribe, stateOf)
    if (state === 'signedOut') return <Redirect href="/sign-in" />
    if (state !== 'signedIn') return <Text testID="session-unknown">Checking the session</Text>
    return (
        <View testID="layout-app">
            <Slot />
        </View>
    )
}
