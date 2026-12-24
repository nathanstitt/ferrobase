import { Slot } from 'one'
import { View } from 'react-native'

// The layout of the pages that open with no session.
export default function PublicLayout() {
    return (
        <View testID="layout-p">
            <Slot />
        </View>
    )
}
