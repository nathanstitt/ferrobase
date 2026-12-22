// react-native-gesture-handler 3 on a device: a tap gesture of the legacy API (`Gesture.Tap()`) through the native
// module and the JS of the bundle. It does not prove Ferrobase's in-memory patch of `getShadowNodeFromRef`: in 3.5.0
// the only caller of that function is under `__DEV__`, so a release bundle does not call it (the patch matters in
// dev mode). The probe shows `ok:gesture` after its first render, or `err:gesture` when the detector throws; each
// tap shows `tap:<n>`.
// The pan box (G43): its pan gesture has no `runOnJS(true)`, so gesture-handler runs its callbacks on the UI runtime,
// and its own event code there (the event `callback` and `runWorklet` of useAnimatedGesture.ts) must be worklets.
// That is so only when the build runs the worklets transform on node_modules; without it the pan throws on the
// device ("Called 'callback'"). The tap box uses
// `runOnJS(true)`, so its callbacks run on the JS thread and it does not find this fault. Each pan shows `pan:<n>`.
import { Component, type ReactNode, useState } from 'react'
import { Text, View } from 'react-native'
import { Gesture, GestureDetector, GestureHandlerRootView } from 'react-native-gesture-handler'
import { runOnJS } from 'react-native-reanimated'

class Probe extends Component<{ name: string; children: ReactNode }, { error?: string }> {
    state: { error?: string } = {}
    static getDerivedStateFromError(error: Error) {
        return { error: String(error?.message ?? error) }
    }
    componentDidCatch(error: Error) {
        console.error(`[fixture-gesture] err:${this.props.name}: ${error?.message}`)
    }
    render() {
        if (this.state.error) return <Text testID={`probe-${this.props.name}`}>{`err:${this.props.name}`}</Text>
        return (
            <View style={{ alignItems: 'center', gap: 12 }}>
                {this.props.children}
                <Text testID={`probe-${this.props.name}`}>{`ok:${this.props.name}`}</Text>
            </View>
        )
    }
}

function TapBox() {
    const [taps, setTaps] = useState(0)
    const tap = Gesture.Tap()
        .runOnJS(true)
        .onEnd(() => {
            setTaps((n) => n + 1)
        })
    return (
        <GestureDetector gesture={tap}>
            <View testID="gesture-box" style={{ width: 160, height: 160, backgroundColor: 'teal', justifyContent: 'center' }}>
                <Text testID="gesture-taps" style={{ color: 'white', textAlign: 'center' }}>{`tap:${taps}`}</Text>
            </View>
        </GestureDetector>
    )
}

function PanBox() {
    const [pans, setPans] = useState(0)
    const pan = Gesture.Pan().onEnd(() => {
        runOnJS(setPans)(pans + 1)
    })
    return (
        <GestureDetector gesture={pan}>
            <View testID="pan-box" style={{ width: 160, height: 160, backgroundColor: 'purple', justifyContent: 'center' }}>
                <Text testID="gesture-pans" style={{ color: 'white', textAlign: 'center' }}>{`pan:${pans}`}</Text>
            </View>
        </GestureDetector>
    )
}

export default function GestureScreen() {
    return (
        <GestureHandlerRootView nativeID="MARKER_GESTURE" style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <Probe name="gesture">
                <TapBox />
                <PanBox />
            </Probe>
        </GestureHandlerRootView>
    )
}
