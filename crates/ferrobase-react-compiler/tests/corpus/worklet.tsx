import Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'
export function Box({ size }: { size: number }) {
    const width = useSharedValue(size)
    const style = useAnimatedStyle(() => {
        'worklet'
        return { width: width.value }
    })
    return <Animated.View style={style} />
}
