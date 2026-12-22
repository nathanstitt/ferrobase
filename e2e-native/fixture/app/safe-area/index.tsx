// The insets of the import of react-native-safe-area-context and of One's `useSafeAreaInsets` are the same object
// only when both read the one context of One's copy. The npm copy has its own context with no provider here.
import { Link, useSafeAreaInsets as useOneInsets } from 'one'
import { useEffect } from 'react'
import { Text, View } from 'react-native'
import { useSafeAreaInsets as useNpmInsets } from 'react-native-safe-area-context'
import { log } from '../../lib/app-log'

const centered = { flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 } as const

export default function SafeAreaStack() {
    const same = useNpmInsets() === useOneInsets()
    useEffect(() => {
        log(`safe-area same=${same}`)
    }, [same])
    return (
        <View nativeID="MARKER_SAFE_AREA_STACK" style={centered}>
            <Text testID="safe-area-stack">stack:ok</Text>
            <Link testID="go-safe-area-tabs" href="/safe-area-tabs">
                <Text>Tabs</Text>
            </Link>
        </View>
    )
}
