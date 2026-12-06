import '../global.css'
import { Slot } from 'one'
import { useEffect, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { log, logStart } from '../lib/app-log'

logStart()

// The step mark of the native e2e runner (e2e-native/run.sh), on every screen. A tap shows `mark:<n>` and then
// writes `[fixture] mark <n>` in an effect. React runs the pending effects of earlier renders before it renders
// the tap's update, so the mark line comes after every line that the step's renders wrote: a step's log lines
// are the lines before its mark.
function MarkButton() {
    const [mark, setMark] = useState(0)
    useEffect(() => {
        if (mark > 0) log(`mark ${mark}`)
    }, [mark])
    return (
        <Pressable
            testID="log-mark"
            onPress={() => setMark((n) => n + 1)}
            style={{ position: 'absolute', top: 56, right: 8, padding: 6, backgroundColor: '#e5e7eb' }}
        >
            <Text style={{ fontSize: 10, color: '#111827' }}>{`mark:${mark}`}</Text>
        </Pressable>
    )
}

export default function Layout() {
    return (
        <View style={{ flex: 1 }}>
            <Slot />
            <MarkButton />
        </View>
    )
}
