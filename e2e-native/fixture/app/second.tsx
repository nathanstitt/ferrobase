import { useEffect } from 'react'
import { View } from 'react-native'
import Animated, { useAnimatedStyle, useSharedValue, withTiming } from 'react-native-reanimated'

export default function Second() {
    const width = useSharedValue(40)
    useEffect(() => {
        width.value = withTiming(200, { duration: 600 })
    }, [width])
    const style = useAnimatedStyle(() => {
        'worklet'
        return { width: width.value }
    })
    return (
        <View nativeID="MARKER_SECOND" style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <Animated.View testID="second-box" style={[{ height: 40, backgroundColor: 'teal' }, style]} />
        </View>
    )
}
