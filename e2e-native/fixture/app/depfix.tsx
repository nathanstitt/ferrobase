// react-native-url-polyfill 2 uses whatwg-url-without-unicode, which One patches in
// node_modules (punycode.ucs2.decode). Each URL parse runs the patched line.
import { Text, View } from 'react-native'
import { URL } from 'react-native-url-polyfill'

export default function Depfix() {
    let text: string
    try {
        const url = new URL('https://example.com/é?b=1')
        text = `url:${url.pathname}:${url.searchParams.get('b')}`
    } catch (error) {
        text = `url-error:${String(error)}`
    }
    return (
        <View nativeID="MARKER_DEPFIX" style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <Text testID="depfix-url">{text}</Text>
        </View>
    )
}
