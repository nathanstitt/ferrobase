// A built file of a package, as `useViewStyles` of react-native-drax `lib/module`: `useAnimatedStyle` with no
// dependency array and no 'worklet' directive. Only the worklets transform of the build gives the updater its
// `__closure` and `__workletHash`.
import { useAnimatedStyle } from 'react-native-reanimated'

export function useDragStyle(y) {
    return useAnimatedStyle(() => ({ transform: [{ translateY: y.value }] }))
}
