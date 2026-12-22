import { Text, View } from 'react-native'

export default function SafeAreaTabsFirst() {
    return (
        <View nativeID="MARKER_SAFE_AREA_TABS" style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <Text testID="safe-area-tabs">tabs:ok</Text>
        </View>
    )
}
