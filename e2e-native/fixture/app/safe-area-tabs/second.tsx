import { Text, View } from 'react-native'

export default function SafeAreaTabsSecond() {
    return (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <Text testID="safe-area-tabs-second">tabs:second</Text>
        </View>
    )
}
