import { useRouter } from 'one'
import { useEffect, useState } from 'react'
import { Pressable, StyleSheet, Text, TextInput, View } from 'react-native'
import { auth } from '../lib/auth'

/** The message of a failure, for the page. */
function messageOf(cause: unknown): string {
    return cause instanceof Error ? cause.message : String(cause)
}

// The token of the invite link: the server's mail and the CLI give `…/invite#token=…`. The fragment never reaches a
// server log or a `Referer` header (1c spec 15.2).
function inviteToken(): string | null {
    return auth.tokenFromLocation(globalThis.location?.hash ?? '')
}

/** Takes the fragment out of the address bar, and keeps the router's history state. */
function removeFragment() {
    const location = globalThis.location
    if (location === undefined || location.hash === '') return
    globalThis.history?.replaceState(globalThis.history.state, '', location.pathname + location.search)
}

// The token is read one time, when the page loads, and kept in memory only: the page then takes it out of the address
// bar, so that it is not in the history, a bookmark or a copied address (review 23, item 4). The router writes its first
// address (with the fragment) in an effect of its own, which runs after the effects of the page in the same commit; so
// the page removes the fragment in a task after that commit.
function useInviteToken(): string | null {
    const [token] = useState(inviteToken)
    useEffect(() => {
        const task = setTimeout(removeFragment, 0)
        return () => clearTimeout(task)
    }, [])
    return token
}

// The form's state and its submit: R20 through `auth.acceptInvite`. The user is then signed in, and the notes page
// shows. A pending step (a second factor) is not in this example: the page says so.
function useAcceptInvite() {
    const router = useRouter()
    const token = useInviteToken()
    const [name, setName] = useState('')
    const [password, setPassword] = useState('')
    const [problem, setProblem] = useState('')
    const submit = () => {
        if (token === null) {
            setProblem('The link has no invite token')
            return
        }
        auth.acceptInvite(token, name, password).then(
            (answer) => {
                if ('session' in answer) router.replace('/')
                else setProblem('This account needs a second factor, which this example does not have')
            },
            (cause: unknown) => setProblem(messageOf(cause))
        )
    }
    return { name, setName, password, setPassword, problem, submit }
}

interface ProblemProps {
    message: string
}

function Problem({ message }: ProblemProps) {
    if (message === '') return null
    return (
        <Text style={styles.error} testID="invite-error">
            {message}
        </Text>
    )
}

/** The page of an invite link: the invited person sets a name and a password, and is signed in. */
export default function Invite() {
    const form = useAcceptInvite()
    return (
        <View style={styles.screen} testID="invite">
            <Text style={styles.heading}>Accept the invite</Text>
            <TextInput style={styles.input} value={form.name} onChangeText={form.setName} placeholder="Name" testID="invite-name" />
            <TextInput
                style={styles.input}
                value={form.password}
                onChangeText={form.setPassword}
                placeholder="Password"
                secureTextEntry
                onSubmitEditing={form.submit}
                testID="invite-password"
            />
            <Pressable style={styles.button} onPress={form.submit} testID="invite-submit">
                <Text>Accept</Text>
            </Pressable>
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
