import '../global.css'
import { connect } from '@ferrobase/client'
import { createFerrobaseContext, FerrobaseProvider } from '@ferrobase/client/react'
import { opensScreens, type UpdateState } from '@ferrobase/client/updates'
import { Link, Slot } from 'one'
import { useEffect, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { failMode, log, logStart } from '../lib/app-log'
import { stateMessage, stateText, useUpdateGate } from '../lib/ota'
import { serverUrl } from '../lib/server-url'

logStart()

// The value that the routes of the fixture's package read (`useFerrobase`, flow packages): a connection to the server
// of lib/server-url.ts with no user. Its token source never gives a token, so the connection opens no socket and sends
// nothing in any flow.
const packagesContext = createFerrobaseContext(connect({ url: serverUrl(), auth: () => new Promise<string | null>(() => {}) }), null)

// The bundles T and H of the flow `ota` (e2e-native/run.sh, Task 20): a JavaScript error, or a JavaScript thread that
// never ends, before the root layout commits (so before One's launch proof). Other builds have no fail mode.
if (failMode === 'throw') throw new Error('fixture: throw before the root layout')
if (failMode === 'hang') {
    log('hang')
    for (;;) {}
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

/** What the shell shows in place of the screens: the screens, a message of the updates module, or (during the gate) nothing. */
type Content = { kind: 'screens' } | { kind: 'message'; text: string } | { kind: 'wait' }

function contentOf(state: UpdateState | undefined): Content {
    if (!state) return { kind: 'wait' }
    if (state.status === 'disabled' || opensScreens(state)) return { kind: 'screens' }
    return { kind: 'message', text: stateMessage(state) }
}

function Message({ text }: { text: string }) {
    return (
        <View testID="ota-message" style={{ flex: 1, alignItems: 'center', justifyContent: 'center', padding: 24 }}>
            <Text style={{ fontSize: 16, color: '#111827', textAlign: 'center' }}>{text}</Text>
        </View>
    )
}

function Body({ content }: { content: Content }) {
    if (content.kind === 'screens') return <Slot />
    if (content.kind === 'message') return <Message text={content.text} />
    return <View style={{ flex: 1 }} />
}

export default function Layout() {
    const state = useUpdateGate()
    const content = contentOf(state)
    return (
        <View nativeID="MARKER_LAYOUT" style={{ flex: 1 }}>
            <FerrobaseProvider value={packagesContext}>
                <Body content={content} />
            </FerrobaseProvider>
            <MarkButton />
            {/* The dev lab (app/dev.tsx) of the dev runner. Absolute, so the layout of each screen does not change. */}
            <Link testID="go-dev" href="/dev" style={{ position: 'absolute', top: 56, left: 8, padding: 6, backgroundColor: '#e5e7eb' }}>
                <Text style={{ fontSize: 10, color: '#111827' }}>dev</Text>
            </Link>
            <Text testID="ota-state" style={{ position: 'absolute', bottom: 8, left: 8, fontSize: 10, color: '#111827' }}>
                {stateText(state)}
            </Text>
        </View>
    )
}
