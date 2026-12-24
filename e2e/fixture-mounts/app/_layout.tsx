import { Slot } from 'one'
import { View } from 'react-native'

export default function RootLayout() {
    return (
        <View testID="layout-root">
            <Slot />
        </View>
    )
}
