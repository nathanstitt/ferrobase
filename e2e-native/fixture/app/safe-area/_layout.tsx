// G42: One's <Stack> reads the safe area insets of react-native-safe-area-context. The fixture does not list that
// package, so the build resolves it to One's own copy, as One does (e2e-native/maestro/safe-area.yaml).
import { Stack } from 'one'

export default function SafeAreaLayout() {
    return <Stack />
}
