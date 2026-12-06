// The class corpus of the native style reference (tools/uniwind-metro-reference): classes that reach the paths of
// uniwind's native style compiler that the Q6 screen does not. Every class string is a literal, so Tailwind's scanner
// finds it. Groups:
// - platform variants: native output differs between iOS and Android; `web:` must be dropped on native;
// - calc: uniwind's `tryEval` (`css-processor/functions.ts` 193-228), the one path that runs `new Function`: one
//   unit (deg, turn, %), a variable (the body throws), mixed units and `%` with `+` (refused before the call), and
//   `min()` inside calc (uniwind's `Math.min`);
// - states, safe area, gradients, transitions, fonts, shadow, opacity modifier, negative values and a theme colour
//   under `dark:`.
import { Pressable, Text, View } from 'react-native'

export default function Corpus() {
    return (
        <View className="ios:bg-red-500 android:bg-green-500 native:p-3 web:bg-blue-500 ios:pt-2 android:pt-4">
            <View className="w-[13px] h-[7.5px] rotate-[calc(10deg*2)] -rotate-[calc(var(--spin)*2deg)]" />
            <View className="[--spin:calc(10deg*2)] [--turns:calc(0.25turn*2)] [--part:calc(25%*2)]" />
            <View className="[--mixed:calc(1turn+10deg)] [--sum:calc(10%+5%)] [--least:calc(min(10deg,20deg)*2)]" />
            <View className="w-[calc(100%-2rem)] translate-x-[calc(50%*2)] skew-x-[calc(5deg*3)]" />
            <Pressable className="bg-white focus:bg-sky-100 active:bg-sky-200 disabled:opacity-40" />
            <View className="pt-safe pb-safe px-safe m-safe h-screen-safe pt-safe-or-4" />
            <View className="bg-linear-to-r from-indigo-500 via-purple-500 to-pink-500" />
            <View className="transition duration-200 ease-in delay-75" />
            <Text className="font-mono font-display shadow-md bg-black/50 text-ink/75" />
            <View className="-mt-2 -translate-y-1 -z-10 -inset-x-3" />
            <Text className="text-ink dark:text-brand dark:bg-surface/80" />
        </View>
    )
}
