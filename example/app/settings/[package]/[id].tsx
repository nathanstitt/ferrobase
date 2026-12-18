import { findSettingsScreen } from '@ferrobase/client/packages'
import packages from 'ferrobase:packages'
import { useParams } from 'one'
import { type ComponentType, type LazyExoticComponent, lazy, Suspense } from 'react'
import { StyleSheet, Text, View } from 'react-native'

type SettingsScreen = NonNullable<ReturnType<typeof findSettingsScreen>>

// The lazy component of each settings screen, made one time: a new `lazy` at a render would load and suspend again.
const screens = new WeakMap<SettingsScreen, LazyExoticComponent<ComponentType>>()

function lazyScreen(screen: SettingsScreen): LazyExoticComponent<ComponentType> {
    let component = screens.get(screen)
    if (component === undefined) {
        component = lazy(screen.load)
        screens.set(screen, component)
    }
    return component
}

function MissingScreen() {
    return (
        <View style={styles.screen} testID="settings-missing">
            <Text>No settings screen has this name.</Text>
        </View>
    )
}

// A settings screen of a package, loaded only when it opens (its code is a lazy import of `ferrobase:packages`).
// The param is `id`, not `screen`: React Navigation reserves the params `screen` and `params` for nested navigators,
// and a link to `[screen]` lost its value (`/settings/notes/undefined`).
export default function SettingsScreenPage() {
    const params = useParams<{ package: string; id: string }>()
    const screen = findSettingsScreen(packages, params.package ?? '', params.id ?? '')
    if (screen === undefined) return <MissingScreen />
    const Screen = lazyScreen(screen)
    return (
        <Suspense fallback={<Text style={styles.screen}>Loading</Text>}>
            <Screen />
        </Suspense>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16 },
})
