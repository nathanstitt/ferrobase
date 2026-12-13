import { Text, View } from 'react-native'

export default function Styled() {
    return (
        <View nativeID="MARKER_STYLED" className="flex-1 items-center justify-center">
            <View testID="styled-box" className="h-24 w-24 rounded-xl bg-red-500" />
            <Text testID="styled-text" className="text-lg font-bold">
                Styled
            </Text>
        </View>
    )
}
