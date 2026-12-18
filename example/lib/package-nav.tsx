import { navigation, type NavigationEntry } from '@ferrobase/client/packages'
import packages from 'ferrobase:packages'
import { Link } from 'one'
import type { ComponentType } from 'react'
import { StyleSheet, Text, View } from 'react-native'

// The type of a settings component of a package: the shell renders it as a React component.
declare module 'ferrobase:packages' {
    interface ClientTypes {
        settingsComponent: ComponentType
    }
}

// The nav entries of the packages that mount routes; an entry with no mount has no page to open.
const entries = navigation(packages).filter((entry): entry is NavigationEntry & { href: string } => entry.href !== null)

function PackageLink({ entry }: { entry: NavigationEntry & { href: string } }) {
    return (
        <Link href={entry.href} testID={`nav-${entry.package}`} style={styles.link}>
            <Text>{entry.label}</Text>
        </Link>
    )
}

/** The nav bar of the signed-in pages: one link for each package with a nav entry, then the settings and the help. */
export function PackageNav() {
    const links = entries.map((entry) => <PackageLink key={entry.package} entry={entry} />)
    return (
        <View style={styles.bar} testID="package-nav">
            {links}
            <Link href="/settings" testID="nav-settings" style={styles.link}>
                <Text>Settings</Text>
            </Link>
            <Link href="/help" testID="nav-help" style={styles.link}>
                <Text>Help</Text>
            </Link>
        </View>
    )
}

const styles = StyleSheet.create({
    bar: { flexDirection: 'row', gap: 16, paddingHorizontal: 16, paddingVertical: 8, borderBottomWidth: 1, borderColor: '#ddd' },
    link: { paddingVertical: 4 },
})
