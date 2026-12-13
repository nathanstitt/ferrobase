import { One } from 'one'
import { useState } from 'react'
import { Pressable, Text, View } from 'react-native'

export default function LocationScreen() {
    const [result, setResult] = useState('')
    const read = async () => {
        try {
            const permission = await One.Location.requestWhenInUsePermission()
            const position = await One.Location.getCurrentPosition()
            setResult(`${permission}:${position.latitude.toFixed(2)},${position.longitude.toFixed(2)}`)
        } catch (error) {
            setResult(`error:${String(error)}`)
        }
    }
    return (
        <View nativeID="MARKER_LOCATION" style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Pressable testID="location-button" role="button" onPress={read}>
                <Text>Read position</Text>
            </Pressable>
            <Text testID="location-result">{result}</Text>
        </View>
    )
}
