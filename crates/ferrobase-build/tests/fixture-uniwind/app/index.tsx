import { Pressable, Text, View } from 'react-native'

export default function Screen() {
    return (
        <View className="flex-1 bg-surface p-4 md:p-8">
            <Text className="text-ink font-bold dark:text-yellow-300 ocean:underline forest:italic">Themes</Text>
            <Pressable className="rounded-xl bg-red-500 hover:bg-red-600 active:opacity-75 dark:bg-blue-500 ocean:bg-cyan-700 forest:bg-green-700">
                <Text className="text-white">Press</Text>
            </Pressable>
        </View>
    )
}
