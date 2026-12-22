// G42: One's <Tabs> reads the safe area insets of One's copy of react-native-safe-area-context
// (e2e-native/maestro/safe-area.yaml). The tab titles are the names that the flow taps.
import { Tabs } from 'one'

export default function SafeAreaTabsLayout() {
    return (
        <Tabs screenOptions={{ headerShown: false }}>
            <Tabs.Screen name="index" options={{ title: 'First tab' }} />
            <Tabs.Screen name="second" options={{ title: 'Second tab' }} />
        </Tabs>
    )
}
