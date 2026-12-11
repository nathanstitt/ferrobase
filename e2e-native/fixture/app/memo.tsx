import { useLayoutEffect, useRef, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { count, rendered, said } from '../lib/render-log'

function Fixed({ name }: { name: string }) {
    useLayoutEffect(() => {
        rendered(name)
    })
    return <Text>{name}</Text>
}

function Changing({ name, value }: { name: string; value: number }) {
    useLayoutEffect(() => {
        rendered(name)
    })
    return <Text>{`${name} value ${value}`}</Text>
}

function result(who: string) {
    const line = `${who} fixed=${count(`${who}-fixed`)} changing=${count(`${who}-changing`)}`
    said(line)
    return line
}

function Compiled() {
    const [tick, setTick] = useState(0)
    const [report, setReport] = useState('')
    return (
        <View>
            <Pressable testID="compiled-tick" role="button" onPress={() => setTick((n) => n + 1)}>
                <Text>{`compiled tick ${tick}`}</Text>
            </Pressable>
            <Pressable testID="compiled-report" role="button" onPress={() => setReport(result('compiled'))}>
                <Text>compiled report</Text>
            </Pressable>
            <Text testID="compiled-result">{report}</Text>
            <Fixed name="compiled-fixed" />
            <Changing name="compiled-changing" value={tick} />
        </View>
    )
}

function OptedOut() {
    'use no memo'
    const [tick, setTick] = useState(0)
    const [report, setReport] = useState('')
    return (
        <View>
            <Pressable testID="opted-out-tick" role="button" onPress={() => setTick((n) => n + 1)}>
                <Text>{`opted-out tick ${tick}`}</Text>
            </Pressable>
            <Pressable testID="opted-out-report" role="button" onPress={() => setReport(result('opted-out'))}>
                <Text>opted-out report</Text>
            </Pressable>
            <Text testID="opted-out-result">{report}</Text>
            <Fixed name="opted-out-fixed" />
            <Changing name="opted-out-changing" value={tick} />
        </View>
    )
}

function Violator() {
    const renders = useRef(0)
    renders.current += 1
    const [tick, setTick] = useState(0)
    const [report, setReport] = useState('')
    return (
        <View>
            <Pressable testID="violator-tick" role="button" onPress={() => setTick((n) => n + 1)}>
                <Text>{`violator tick ${tick}`}</Text>
            </Pressable>
            <Pressable testID="violator-report" role="button" onPress={() => setReport(result('violator'))}>
                <Text>violator report</Text>
            </Pressable>
            <Text testID="violator-result">{report}</Text>
            <Fixed name="violator-fixed" />
            <Changing name="violator-changing" value={tick} />
        </View>
    )
}

// The space at the top keeps the buttons below the status bar of a phone (e2e-native/maestro/memo.yaml taps them).
export default function Memo() {
    return (
        <View nativeID="MARKER_MEMO" style={{ paddingTop: 64 }}>
            <Compiled />
            <OptedOut />
            <Violator />
        </View>
    )
}
