import { ferrobaseSaveExample } from '@ferrobase/client/ferrobase-save'
import { useState } from 'react'
import { Pressable, Text, View } from 'react-native'

// The lab page of FerrobaseSave (maestro/ferrobase-save.yaml). It shows the result of each call as text that Maestro reads.
export default function FerrobaseSavePage() {
    const [result, setResult] = useState('')
    const run = async () => {
        try {
            await ferrobaseSaveExample()
            setResult('ok')
        } catch (error) {
            setResult(error instanceof Error ? error.message : String(error))
        }
    }
    return (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Text>ok:ferrobase-save</Text>
            <Pressable testID="ferrobase-save-example" role="button" onPress={run}>
                <Text>example</Text>
            </Pressable>
            <Text testID="ferrobase-save-result">{result}</Text>
        </View>
    )
}
