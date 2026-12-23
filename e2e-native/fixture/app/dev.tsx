// The dev lab of the native dev runner (e2e-native/run-dev.sh). The runner changes the files of its copy of this app
// while the app runs, and checks the log lines below and the text on the screen:
//  - the text of `dev-text`, the count of the counter and the line `dev-lab mounted <n>`: a hot update keeps the count;
//    a reload starts the app again (a new start line);
//  - the helper value (lib/dev-helper.ts), which a component that imports it shows;
//  - the padding box: its class changes the place of its child, which onLayout reports (`dev-pad <y>`: the top padding);
//  - the routes of the app, from the sitemap (the flow route adds one);
//  - the notes of the dev server (package notes), and a button that adds one;
//  - the button `dev-throw`: the stack of an error is symbolicated by the dev server (`dev-stack <file>:<line>`);
//  - the button `dev-tls` (e2e-native/trust-check.sh): a fetch of `/status` over TLS from the host of the bundle
//    origin on the TLS port of the run, which the dev server gives (`dev-tls <status>`, `dev-tls-failed`, or
//    `dev-tls-port-failed` when the port cannot be read).
import { devServerUrl, newId } from '@ferrobase/client'
import { useSitemap } from 'one'
import { useEffect, useState } from 'react'
import { type LayoutChangeEvent, Pressable, Text, View } from 'react-native'
import parseErrorStack from 'react-native/Libraries/Core/Devtools/parseErrorStack'
import symbolicateStackTrace from 'react-native/Libraries/Core/Devtools/symbolicateStackTrace'
import { log } from '../lib/app-log'
import { helperValue, throwDeviceError } from '../lib/dev-helper'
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

// The place of the first frame of the error of lib/dev-helper.ts, after React Native's own symbolication (a POST to
// `/symbolicate` of the dev server): `<file>:<line>`.
async function thrownPlace() {
    try {
        throwDeviceError()
    } catch (error) {
        try {
            const { stack } = await symbolicateStackTrace(parseErrorStack(String((error as Error).stack)))
            return `${stack[0]?.file}:${stack[0]?.lineNumber}`
        } catch (failure) {
            return `failed ${String(failure)}`
        }
    }
    return 'no error'
}

function ThrowButton() {
    const [place, setPlace] = useState('')
    const symbolicate = async () => {
        const found = await thrownPlace()
        // The log line first: the flow waits for the text on the screen, and the check reads the log after it.
        log(`dev-stack ${found}`)
        setPlace(found)
    }
    return (
        <View style={{ alignItems: 'center', gap: 4 }}>
            <Pressable testID="dev-throw" role="button" onPress={symbolicate} style={{ padding: 8, backgroundColor: '#e5e7eb' }}>
                <Text>Throw</Text>
            </Pressable>
            <Text testID="dev-stack">{`stack:${place}`}</Text>
        </View>
    )
}

// The TLS port of the run, from the dev server that the bundle came from (`GET /__ferrobase/dev/tls-port`, over the
// plain HTTP origin that the app already uses), or null. The runner starts the server with `--tls-port 0`, so the port
// is known only at run time.
async function tlsPort(origin: string): Promise<number | null> {
    try {
        const response = await fetch(`${origin}/__ferrobase/dev/tls-port`)
        const body: { port?: unknown } = await response.json()
        return response.ok && typeof body.port === 'number' ? body.port : null
    } catch {
        return null
    }
}

// A fetch of `/status` over TLS from the host of the bundle origin on the TLS port of the run: the device trusts the
// server certificate only when the development CA is in its trust store. A port that cannot be read is its own line,
// so that the check of the step `before` (the fetch fails) cannot pass on it.
async function tlsResult(): Promise<string> {
    const origin = devServerUrl()?.http
    const port = origin === undefined ? null : await tlsPort(origin)
    if (origin === undefined || port === null) return 'dev-tls-port-failed'
    const host = origin.replace(/^https?:\/\//, '').replace(/:\d+$/, '')
    try {
        const response = await fetch(`https://${host}:${port}/status`)
        return `dev-tls ${response.status}`
    } catch {
        return 'dev-tls-failed'
    }
}

function TlsButton() {
    const [result, setResult] = useState('')
    const check = async () => {
        const found = await tlsResult()
        // The log line first: the flow waits for the text on the screen, and the check reads the log after it.
        log(found)
        setResult(found)
    }
    return (
        <View style={{ alignItems: 'center', gap: 4 }}>
            <Pressable testID="dev-tls" role="button" onPress={check} style={{ padding: 8, backgroundColor: '#e5e7eb' }}>
                <Text>TLS</Text>
            </Pressable>
            <Text testID="dev-tls-result">{`tls:${result}`}</Text>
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
            <TlsButton />
            <Text testID="dev-text">DEV_LAB_TEXT_A</Text>
            <Text testID="dev-helper">{`helper:${helperValue}`}</Text>
            <Pad />
            <ThrowButton />
            <Routes />
            <Notes />
        </View>
    )
}
