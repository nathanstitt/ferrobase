import '../global.css'
import { Slot } from 'one'
import { useEffect, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { failMode, log, logStart } from '../lib/app-log'
import { runUpdateFlowAgain, startUpdateFlow } from '../lib/ota-spike'

logStart()

// The bundles T and H of the OTA spikes (e2e-native/ota-spike.sh): a JavaScript error, or a JavaScript thread that
// never ends, before the root layout commits (so before One's launch proof). Other builds have no fail mode.
if (failMode === 'throw') throw new Error('fixture: throw before the root layout')
if (failMode === 'hang') {
    log('hang')
    for (;;) {}
}

// The end of the OTA spike's update flow, for its Maestro flows: `ota:end` when the flow of this JS context ended
// with no reload. A tap runs the flow one more time (`ota:again:run`, then `ota:again:end`). The state is this
// component's own, so that the layout and the screens do not render again.
function OtaStatus() {
    const [text, setText] = useState('ota:run')
    useEffect(() => {
        startUpdateFlow().then(() => setText('ota:end'))
    }, [])
    const again = () => {
        setText('ota:again:run')
        runUpdateFlowAgain().then(() => setText('ota:again:end'))
    }
    return (
        <Pressable testID="ota-again" onPress={again} style={{ position: 'absolute', bottom: 8, left: 8 }}>
            <Text testID="ota-status" style={{ fontSize: 10, color: '#111827' }}>
                {text}
            </Text>
        </Pressable>
    )
}

// The step mark of the native e2e runner (e2e-native/run.sh), on every screen. A tap renders mark <n>; its effect
// writes `[fixture] mark <n>` and only then shows `mark:<n>`. React runs the pending effects of earlier renders
// before it renders the tap's update, so the mark line comes after every line that the step's renders wrote (a
// step's log lines are the lines before its mark), and when a flow sees `mark:<n>`, the line is already written.
function MarkButton() {
    const [mark, setMark] = useState(0)
    const [shown, setShown] = useState(0)
    useEffect(() => {
        if (mark === 0) return
        log(`mark ${mark}`)
        setShown(mark)
    }, [mark])
    return (
        <Pressable
            testID="log-mark"
            onPress={() => setMark((n) => n + 1)}
            style={{ position: 'absolute', top: 56, right: 8, padding: 6, backgroundColor: '#e5e7eb' }}
        >
            <Text style={{ fontSize: 10, color: '#111827' }}>{`mark:${shown}`}</Text>
        </Pressable>
    )
}

export default function Layout() {
    return (
        <View style={{ flex: 1 }}>
            <Slot />
            <MarkButton />
            <OtaStatus />
        </View>
    )
}
