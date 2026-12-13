// Reanimated worklets in components that React Compiler compiles (e2e-native/maestro/worklet.yaml). No function has
// a hand-written 'worklet' directive: each is a worklet by its position (a Reanimated hook argument, a layout
// animation's `withCallback`), and the native build writes the directive before the compiler runs.
// - Box: `useAnimatedStyle` reads a shared value and the prop `size`. Each new width comes from the UI runtime;
//   onLayout writes it to the app log and shows it.
// - Entering: the `withCallback` callback closes over the prop `onDone`, and the builder chain also depends on the
//   prop `ms`. The callback runs on the UI runtime and calls `onDone` through `runOnJS`. A plain function in that
//   position does not run on the UI runtime, so the `entered:` line is the proof that it is a worklet.
import { useState } from 'react'
import { type LayoutChangeEvent, Pressable, Text, View } from 'react-native'
import Animated, { FadeIn, runOnJS, useAnimatedStyle, useSharedValue } from 'react-native-reanimated'
import { log } from '../lib/app-log'

function Box({ size, onWidth }: { size: number; onWidth: (width: number) => void }) {
    const scale = useSharedValue(1)
    const style = useAnimatedStyle(() => ({ width: size * scale.value }))
    const grow = () => {
        scale.value = 2
    }
    const layout = (event: LayoutChangeEvent) => onWidth(Math.round(event.nativeEvent.layout.width))
    return (
        <View style={{ alignItems: 'center', gap: 12 }}>
            <Animated.View testID="worklet-box" onLayout={layout} style={[{ height: 40, backgroundColor: 'teal' }, style]} />
            <Pressable testID="worklet-grow" role="button" onPress={grow}>
                <Text>grow</Text>
            </Pressable>
        </View>
    )
}

function Entering({ ms, onDone }: { ms: number; onDone: (finished: boolean) => void }) {
    return (
        <Animated.View
            testID="worklet-entering"
            entering={FadeIn.duration(ms).withCallback((finished) => {
                runOnJS(onDone)(finished)
            })}
        >
            <Text>entering</Text>
        </Animated.View>
    )
}

export default function WorkletScreen() {
    const [size, setSize] = useState(50)
    const [width, setWidth] = useState(0)
    const [shown, setShown] = useState(false)
    const [entered, setEntered] = useState('')
    const onWidth = (next: number) => {
        log(`worklet box w=${next}`)
        setWidth(next)
    }
    const onDone = (finished: boolean) => {
        log(`worklet entered size=${size} finished=${String(finished)}`)
        setEntered(`${size}:${String(finished)}`)
    }
    const entering = shown ? <Entering ms={300} onDone={onDone} /> : null
    return (
        <View nativeID="MARKER_WORKLET" style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Box size={size} onWidth={onWidth} />
            <Text testID="worklet-width">{`box w=${width}`}</Text>
            <Pressable testID="worklet-size" role="button" onPress={() => setSize(60)}>
                <Text>size 60</Text>
            </Pressable>
            <Pressable testID="worklet-show" role="button" onPress={() => setShown(true)}>
                <Text>show</Text>
            </Pressable>
            {entering}
            <Text testID="worklet-entered">{`entered:${entered}`}</Text>
        </View>
    )
}
