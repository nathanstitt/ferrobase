import { useState, useSyncExternalStore } from 'react'
import { Pressable, Text, TextInput, View } from 'react-native'
import { auth } from '../lib/auth'

const stateOf = () => auth.state

/** The sign-in page: the session gate of `a/(app)` sends a signed-out visit here. */
export default function SignIn() {
    const [name, setName] = useState('')
    const [password, setPassword] = useState('')
    const [problem, setProblem] = useState('')
    const state = useSyncExternalStore(auth.subscribe, stateOf)
    const submit = () => auth.signIn(name, password).then(() => setProblem(''), (cause: unknown) => setProblem(String(cause)))
    if (state === 'signedIn') return <Text testID="signed-in">Signed in</Text>
    return (
        <View testID="sign-in">
            <TextInput value={name} onChangeText={setName} placeholder="Email" autoCapitalize="none" testID="sign-in-name" />
            <TextInput value={password} onChangeText={setPassword} placeholder="Password" secureTextEntry testID="sign-in-password" />
            <Pressable onPress={submit} testID="sign-in-submit">
                <Text>Sign in</Text>
            </Pressable>
            <Text testID="sign-in-error">{problem}</Text>
        </View>
    )
}
