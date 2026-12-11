// The dev lab of the native dev runner (e2e-native/run-dev.sh). The runner changes the files of its copy of this app
// while the app runs, and checks the log lines below and the text on the screen:
//  - the text of `dev-text`, the count of the counter and the line `dev-lab mounted <n>`: a hot update keeps the count;
//    a reload starts the app again (a new start line);
//  - the helper value (lib/dev-helper.ts), which a component that imports it shows;
//  - the padding box: its class changes the place of its child, which onLayout reports (`dev-pad <y>`: the top padding);
//  - the routes of the app, from the sitemap (the flow route adds one);
//  - the notes of the dev server (package notes), and a button that adds one.
import { newId } from '@ferrobase/client'
import { useSitemap } from 'one'
import { useEffect, useState } from 'react'
import { type LayoutChangeEvent, Pressable, Text, View } from 'react-native'
import { log } from '../lib/app-log'
import { helperValue } from '../lib/dev-helper'
import { useDevNotes } from '../lib/dev-notes'

type DevGlobal = { __devLabMounts?: number }
const dev = globalThis as DevGlobal

function Counter() {
    const [count, setCount] = useState(0)
    return (
        <Pressable testID="dev-count" role="button" onPress={() => setCount((n) => n + 1)} style={{ padding: 8, backgroundColor: '#e5e7eb' }}>
            <Text>{`count:${count}`}</Text>
        </Pressable>
    )
}

// The lines of one mount of the lab (its effect). A plain function, so that React Compiler compiles the component.
function mounted() {
    // A global count: a patch runs this module again, so a module-level count would start again at 0.
    dev.__devLabMounts = (dev.__devLabMounts ?? 0) + 1
    log(`dev-lab mounted ${dev.__devLabMounts}`)
}

function logPad(event: LayoutChangeEvent) {
    log(`dev-pad ${Math.round(event.nativeEvent.layout.y)}`)
}

function Pad() {
    return (
        <View testID="dev-pad" className="p-4 bg-amber-300">
            <View style={{ width: 40, height: 8 }} onLayout={logPad} />
        </View>
    )
}

function Routes() {
    const sitemap = useSitemap()
    const paths = (sitemap?.children ?? []).map((child) => String(child.href))
    return <Text testID="dev-routes">{`routes:${paths.join(',')}`}</Text>
}

function Notes() {
    const { rows, add } = useDevNotes()
    return (
        <View style={{ alignItems: 'center', gap: 4 }}>
            <Text testID="dev-notes">{`notes:${rows}`}</Text>
            <Pressable testID="dev-add-note" role="button" onPress={() => add(`native ${newId()}`)} style={{ padding: 8, backgroundColor: '#e5e7eb' }}>
                <Text>Add a note</Text>
            </Pressable>
        </View>
    )
}

export default function DevLab() {
    useEffect(mounted, [])
    return (
        <View nativeID="MARKER_DEV" style={{ flex: 1, alignItems: 'center', paddingTop: 100, gap: 10 }}>
            <Text>Dev lab</Text>
            <Counter />
            <Text testID="dev-text">DEV_LAB_TEXT_A</Text>
            <Text testID="dev-helper">{`helper:${helperValue}`}</Text>
            <Pad />
            <Routes />
            <Notes />
        </View>
    )
}
