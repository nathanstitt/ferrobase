// A route that the dev runner adds to its copy of the app while the app runs (the flow route). The fixture itself has
// no such route: the runner copies this file from the fixture's `dev-files/` into the copy of the app.
import { Text, View } from 'react-native'

export default function Extra() {
    return (
        <View nativeID="MARKER_EXTRA" style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <Text testID="extra-title">Extra route</Text>
        </View>
    )
}
