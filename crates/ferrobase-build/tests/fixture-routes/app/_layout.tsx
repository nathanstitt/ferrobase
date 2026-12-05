import { Link, Slot } from 'one'
import { Text, View } from 'react-native'

export default function RootLayout() {
    return (
        <View>
            <Text>MARKER_ROOT_LAYOUT</Text>
            <Link href="/notes/7">open note 7</Link>
            <Slot />
        </View>
    )
}
