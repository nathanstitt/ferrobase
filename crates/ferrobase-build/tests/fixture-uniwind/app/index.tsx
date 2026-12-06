import { Pressable, Text, View } from 'react-native'
import { Uniwind } from 'uniwind'

const themes = ['light', 'dark', 'ocean', 'sunset'] as const

export default function Screen() {
    return (
        <View className="flex-1 bg-surface p-4 md:p-8" testID="surface">
            <Text className="text-ink font-bold dark:text-yellow-300 ocean:underline sunset:italic" testID="title">
                Themes
            </Text>
            <Pressable className="rounded-xl bg-red-500 hover:bg-red-600 active:opacity-75 dark:bg-blue-500 ocean:bg-cyan-700 sunset:bg-orange-700">
                <Text className="text-white">Press</Text>
            </Pressable>
            {/* uniwind's CSS functions (its `Function` visitors), through the utilities of global.css. */}
            <View className="border-hairline w-ratio scroll-card" testID="functions">
                <Text className="text-scaled text-platform">Functions</Text>
            </View>
            {themes.map((theme) => (
                <Pressable key={theme} testID={`theme-${theme}`} onPress={() => Uniwind.setTheme(theme)}>
                    <Text>{theme}</Text>
                </Pressable>
            ))}
        </View>
    )
}
