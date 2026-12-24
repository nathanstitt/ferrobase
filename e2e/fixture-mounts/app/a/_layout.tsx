import { Slot } from 'one'
import { View } from 'react-native'

export default function ALayout() {
    return (
        <View testID="layout-a">
            <Slot />
        </View>
    )
}
