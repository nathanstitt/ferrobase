import { downloadToFile } from '@ferrobase/client/files'
import { useState } from 'react'
import { Pressable, Text, View } from 'react-native'

// The lab page of FerrobaseDownload (maestro/ferrobase-download.yaml). It shows the result of each call as text that Maestro reads.
// The example is a download with an empty file name, which rejects with InvalidName before any request on both
// platforms. Task 8 gives the real steps.
export default function FerrobaseDownloadPage() {
    const [result, setResult] = useState('')
    const run = async () => {
        try {
            await downloadToFile({ url: 'https://example.invalid/', fileName: '' })
            setResult('ok')
        } catch (error) {
            setResult(error instanceof Error ? error.message : String(error))
        }
    }
    return (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Text>ok:ferrobase-download</Text>
            <Pressable testID="ferrobase-download-example" role="button" onPress={run}>
                <Text>example</Text>
            </Pressable>
            <Text testID="ferrobase-download-result">{result}</Text>
        </View>
    )
}
