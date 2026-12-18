import packages from 'ferrobase:packages'
import type { ClientPackageEntry, PackageSettingsScreen } from 'ferrobase:packages'
import { Link } from 'one'
import { StyleSheet, Text, View } from 'react-native'

// The packages that have settings screens, each under its nav label (or its name when it has no nav entry).
const withSettings = packages.filter((entry) => entry.settings.length > 0)

function ScreenLink({ name, screen }: { name: string; screen: PackageSettingsScreen }) {
    return (
        <Link href={`/settings/${name}/${screen.id}`} testID={`settings-link-${name}-${screen.id}`} style={styles.link}>
            <Text>{screen.label}</Text>
        </Link>
    )
}

function PackageSettings({ entry }: { entry: ClientPackageEntry }) {
    const links = entry.settings.map((screen) => <ScreenLink key={screen.id} name={entry.name} screen={screen} />)
    return (
        <View style={styles.group} testID={`settings-package-${entry.name}`}>
            <Text style={styles.subheading}>{entry.nav?.label ?? entry.name}</Text>
            {links}
        </View>
    )
}

export default function SettingsIndex() {
    const groups = withSettings.map((entry) => <PackageSettings key={entry.name} entry={entry} />)
    return (
        <View style={styles.screen}>
            <Text style={styles.heading}>Settings</Text>
            {groups}
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8, maxWidth: 640 },
    heading: { fontSize: 24, fontWeight: '600' },
    subheading: { fontSize: 18, fontWeight: '600' },
    group: { gap: 4 },
    link: { paddingVertical: 4 },
})
