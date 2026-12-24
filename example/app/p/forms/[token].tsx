import { useParams } from 'one'
import { useState } from 'react'
import { type LayoutChangeEvent, Pressable, StyleSheet, Text, TextInput, View } from 'react-native'

// A form that a page of another site shows in a frame (`/forms-embed.js`). The server lets only the origins that the
// frame function of the package `notes` gives frame this page. The page runs signed out (no cookie crosses sites), and
// it has no link into the rest of the app and no sign-in: the frame policy holds only for the document that the server
// sent, not for a page that the frame opens after it.

/**
 * The origin of the page that framed this one: a message goes to that origin only, never to `'*'`. The browser's
 * `location.ancestorOrigins` comes first (Chromium and WebKit), then the referrer. Null when the page is not in a frame,
 * or when neither is there: then the page sends no message. Firefox has no `ancestorOrigins`, so a host that sends no
 * referrer gets no messages in Firefox.
 */
function parentOrigin(): string | null {
    const parent = globalThis.parent
    if (parent === undefined || parent === globalThis.window) return null
    const ancestor = globalThis.location?.ancestorOrigins?.[0]
    if (ancestor !== undefined && ancestor !== 'null') return ancestor
    const referrer = globalThis.document?.referrer ?? ''
    if (referrer === '') return null
    try {
        return new URL(referrer).origin
    } catch {
        return null
    }
}

function tellParent(message: Record<string, unknown>) {
    const origin = parentOrigin()
    if (origin !== null) globalThis.parent.postMessage(message, origin)
}

function useEmbedForm(token: string) {
    const [name, setName] = useState('')
    const [sent, setSent] = useState(false)
    // The host sizes the frame to the form, so that the frame has no scroll bar.
    const onLayout = (event: LayoutChangeEvent) => {
        tellParent({ type: 'ferrobase-form-height', height: Math.ceil(event.nativeEvent.layout.height) })
    }
    // The example only tells the host. A real form posts its answers to a public route that counts each caller with
    // `kv.limit` (class R), because anyone on the host page can send it.
    const submit = () => {
        setSent(true)
        tellParent({ type: 'ferrobase-form-submitted', token })
    }
    return { name, setName, sent, submit, onLayout }
}

export default function EmbedFormPage() {
    const params = useParams<{ token: string }>()
    const { name, setName, sent, submit, onLayout } = useEmbedForm(params.token ?? '')
    return (
        <View style={styles.form} testID="embed-form" onLayout={onLayout}>
            <Text style={styles.title}>Tell us your name</Text>
            <TextInput testID="embed-name" style={styles.input} value={name} onChangeText={setName} placeholder="Name" />
            <Pressable testID="embed-submit" role="button" style={styles.button} onPress={submit}>
                <Text>Send</Text>
            </Pressable>
            <Text testID="embed-sent">{sent ? 'Sent' : ''}</Text>
        </View>
    )
}

const styles = StyleSheet.create({
    form: { padding: 16, gap: 12 },
    title: { fontSize: 18 },
    input: { borderWidth: 1, borderColor: '#888', padding: 8 },
    button: { padding: 8, borderWidth: 1, borderColor: '#888', alignSelf: 'flex-start' },
})
