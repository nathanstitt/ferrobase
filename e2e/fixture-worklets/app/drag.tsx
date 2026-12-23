// The drag of react-native-drax on the web (TinyCld gap G52), with the same mechanics and no drax: a pan gesture of
// react-native-gesture-handler writes a shared value in `onUpdate`, and the style of the dragged view comes from a
// built file of a package that calls `useAnimatedStyle` with no dependency array (`drag-style`, as drax's
// `useViewStyles`). Below it, app code (React Compiler on) with the same kind of call: a button doubles the width of
// a box through a shared value. Without the worklets transform, the dev build throws "used without a dependency
// array" and the production build never runs the updaters again: nothing moves.
import { Pressable, Text, View } from 'react-native'
import { Gesture, GestureDetector, GestureHandlerRootView } from 'react-native-gesture-handler'
import Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'
import { useDragStyle } from 'drag-style'

function DragHandle() {
    const y = useSharedValue(0)
    const style = useDragStyle(y)
    const pan = Gesture.Pan().onUpdate((event) => {
        y.value = event.translationY
    })
    return (
        <GestureDetector gesture={pan}>
            <Animated.View testID="drag-row" style={[{ width: 200, height: 48, backgroundColor: 'teal' }, style]}>
                <Text style={{ color: 'white' }}>drag me</Text>
            </Animated.View>
        </GestureDetector>
    )
}

function GrowBox() {
    const scale = useSharedValue(1)
    const style = useAnimatedStyle(() => ({ width: 50 * scale.value }))
    const grow = () => {
        scale.value = 2
    }
    return (
        <View style={{ gap: 12 }}>
            <Animated.View testID="grow-box" style={[{ height: 40, backgroundColor: 'purple' }, style]} />
            <Pressable testID="grow" role="button" onPress={grow}>
                <Text>grow</Text>
            </Pressable>
        </View>
    )
}

export default function DragScreen() {
    return (
        <GestureHandlerRootView style={{ flex: 1, padding: 24, gap: 24 }}>
            <Text testID="drag-ready">drag page</Text>
            <DragHandle />
            <View style={{ height: 200 }} />
            <GrowBox />
        </GestureHandlerRootView>
    )
}
