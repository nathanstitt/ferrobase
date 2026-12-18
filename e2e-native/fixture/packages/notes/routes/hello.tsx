import { useFerrobase } from '@ferrobase/client/react'
import { Text, View } from 'react-native'

// A route of the package, mounted at `/notes/hello` inside the fixture's root layout. It reads the provider of the
// layout; the fixture signs in no user there, so the user id is null.
export default function Hello() {
    const { userId } = useFerrobase()
    return (
        <View testID="notes-hello" style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Text>Hello from the package notes</Text>
            <Text testID="notes-hello-user">{userId ?? 'no user'}</Text>
        </View>
    )
}
