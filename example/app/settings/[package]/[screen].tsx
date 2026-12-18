import { findSettingsScreen } from '@ferrobase/client/packages'
import packages from 'ferrobase:packages'
import { useParams } from 'one'
import { lazy, Suspense, useMemo } from 'react'
import { StyleSheet, Text, View } from 'react-native'

function MissingScreen() {
    return (
        <View style={styles.screen} testID="settings-missing">
            <Text>No settings screen has this name.</Text>
        </View>
    )
}

// A settings screen of a package, loaded only when it opens (its code is a lazy import of `ferrobase:packages`).
export default function SettingsScreenPage() {
    const params = useParams<{ package: string; screen: string }>()
    const screen = findSettingsScreen(packages, params.package ?? '', params.screen ?? '')
    const Screen = useMemo(() => (screen === undefined ? null : lazy(screen.load)), [screen])
    if (Screen === null) return <MissingScreen />
    return (
        <Suspense fallback={<Text style={styles.screen}>Loading</Text>}>
            <Screen />
        </Suspense>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16 },
})
