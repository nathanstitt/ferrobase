import { Text, View } from 'react-native'

// The browser test (e2e/env.spec.ts) reads these texts: a public name from `.env` is defined, any
// other name is undefined, whatever the environment of the server.
export default function EnvPage() {
    return (
        <View>
            <Text testID="process">{`process=${process.env.FERROBASE_PUBLIC_GREETING}`}</Text>
            <Text testID="meta">{`meta=${import.meta.env.FERROBASE_PUBLIC_GREETING}`}</Text>
            <Text testID="hidden">{`hidden=${String(process.env.NOT_PUBLIC)}`}</Text>
            <Text testID="mode">{`mode=${process.env.NODE_ENV}/${import.meta.env.MODE}`}</Text>
        </View>
    )
}
