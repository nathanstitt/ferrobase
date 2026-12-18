import { useFerrobase } from '@ferrobase/client/react'
import { StyleSheet, Text, View } from 'react-native'

// The settings screen `general` of the package: the shell loads it lazily from `ferrobase:packages`.
export default function GeneralSettings() {
    const { userId } = useFerrobase()
    return (
        <View style={styles.screen} testID="notes-settings-general">
            <Text style={styles.heading}>Notes settings</Text>
            <Text>
                Signed in as <Text testID="notes-settings-user">{userId}</Text>
            </Text>
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8 },
    heading: { fontSize: 20, fontWeight: '600' },
})
