import { useParams } from 'one'
import { useState } from 'react'
import { type LayoutChangeEvent, Pressable, StyleSheet, Text, TextInput, View } from 'react-native'

// A form that a page of another site shows in a frame (`/forms-embed.js`). The server lets only the origins that the
// frame function of the package `notes` gives frame this page. The page runs signed out (no cookie crosses sites), and
// it has no link into the rest of the app and no sign-in: the frame policy holds only for the document that the server
// sent, not for a page that the frame opens after it.

/**
 * The origin of the page that framed this one, from its referrer: a message goes to that origin only, never to `'*'`.
 * Null when the page is not in a frame or the host sent no referrer: then the page sends no message.
 */
function parentOrigin(): string | null {
    const parent = globalThis.parent
    if (parent === undefined || parent === globalThis.window) return null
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
