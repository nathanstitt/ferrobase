import { useState, useSyncExternalStore } from 'react'
import { Pressable, StyleSheet, Text, TextInput, View } from 'react-native'
import { auth } from '../lib/auth'

/** The message of a failure, for the page. */
function messageOf(cause: unknown): string {
    return cause instanceof Error ? cause.message : String(cause)
}

// The form's state and its submit: R2 through `auth.signIn`. A pending step (a second factor) is not in this example:
// the page says so.
function useSignIn() {
    const [name, setName] = useState('')
    const [password, setPassword] = useState('')
    const [problem, setProblem] = useState('')
    const submit = () =>
        auth.signIn(name, password).then(
            (answer) => setProblem('session' in answer ? '' : 'This account needs a second factor, which this example does not have'),
            (cause: unknown) => setProblem(messageOf(cause))
        )
    return { name, setName, password, setPassword, problem, submit }
}

interface ProblemProps {
    message: string
}

function Problem({ message }: ProblemProps) {
    if (message === '') return null
    return (
        <Text style={styles.error} testID="sign-in-error">
            {message}
        </Text>
    )
}

const isSignInWaiting = () => auth.signInWaiting

interface WaitingProps {
    isVisible: boolean
}

// On web a sign-in can wait for another tab to give way, at most 2 s (`auth.signInWaiting`).
function Waiting({ isVisible }: WaitingProps) {
    if (!isVisible) return null
    return <Text testID="sign-in-waiting">Waiting for another tab</Text>
}

/** The sign-in page: the layout shows it while no user is signed in. */
export default function SignIn() {
    const form = useSignIn()
    const waiting = useSyncExternalStore(auth.subscribe, isSignInWaiting)
    return (
        <View style={styles.screen} testID="sign-in">
            <Text style={styles.heading}>Sign in</Text>
            <TextInput style={styles.input} value={form.name} onChangeText={form.setName} placeholder="Email" autoCapitalize="none" testID="sign-in-name" />
            <TextInput
                style={styles.input}
                value={form.password}
                onChangeText={form.setPassword}
                placeholder="Password"
                secureTextEntry
                onSubmitEditing={form.submit}
                testID="sign-in-password"
            />
            <Pressable style={styles.button} onPress={form.submit} testID="sign-in-submit">
                <Text>Sign in</Text>
            </Pressable>
            <Waiting isVisible={waiting} />
            <Problem message={form.problem} />
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8, maxWidth: 400 },
    heading: { fontSize: 24, fontWeight: '600' },
    input: { borderWidth: 1, borderColor: '#999', padding: 8 },
    button: { borderWidth: 1, borderColor: '#999', paddingVertical: 6, paddingHorizontal: 10, alignSelf: 'flex-start' },
    error: { color: '#b00020' },
})
