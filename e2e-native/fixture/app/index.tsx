import capitalize from 'lodash/capitalize'
import { Link } from 'one'
import { useState } from 'react'
import { Image, type ImageSourcePropType, Pressable, Text, View } from 'react-native'
import logo from '../assets/logo.png'
import { bytecodeVersion, log, unsetEnv } from '../lib/app-log'
import { buildLabel } from '../lib/build-label'
import { platformName } from '../lib/platform'

// Vite types an image import as a URL string (web); the native build gives an asset id.
const logoSource = logo as unknown as ImageSourcePropType

export default function Home() {
    const [lazy, setLazy] = useState('')
    const load = async () => {
        const mod = await import('../lib/lazy')
        // The dev runner (e2e-native/run-dev.sh, flow start) reads this line: import() works on the device.
        log(`dynamic-import ${mod.lazyResult}`)
        setLazy(mod.lazyResult)
    }
    return (
        <View nativeID="MARKER_HOME" style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Text testID="home-title">Ferrobase fixture</Text>
            <Image testID="home-image" source={logoSource} style={{ width: 64, height: 64 }} />
            <Text testID="platform-name">{platformName}</Text>
            <Text testID="bytecode-version">{`hbc:${String(bytecodeVersion)}`}</Text>
            <Text testID="cjs-result">{capitalize('lodash')}</Text>
            <Pressable testID="load-button" role="button" onPress={load}>
                <Text>Load</Text>
            </Pressable>
            <Text testID="lazy-result">{lazy}</Text>
            <Text testID="build-label">{`build:${buildLabel}`}</Text>
            <Text testID="env-result">{`env:${unsetEnv}`}</Text>
            <Link testID="go-second" href="/second">
                <Text>Second</Text>
            </Link>
            <Link testID="go-styled" href="/styled">
                <Text>Styled</Text>
            </Link>
            <Link testID="go-location" href="/location">
                <Text>Location</Text>
            </Link>
            <Link testID="go-native-views" href="/native-views">
                <Text>Native views</Text>
            </Link>
            <Link testID="go-gesture" href="/gesture">
                <Text>Gesture</Text>
            </Link>
            <Link testID="go-assets" href="/assets">
                <Text>Assets</Text>
            </Link>
            <Link testID="go-depfix" href="/depfix">
                <Text>Depfix</Text>
            </Link>
            <Link testID="go-q6" href="/q6">
                <Text>Q6 uniwind</Text>
            </Link>
            <Link testID="go-memo" href="/memo">
                <Text>Memo</Text>
            </Link>
            <Link testID="go-worklet" href="/worklet">
                <Text>Worklet</Text>
            </Link>
            <Link testID="go-sqlite" href="/sqlite">
                <Text>SQLite</Text>
            </Link>
            <Link testID="go-queue" href="/queue">
                <Text>Queue</Text>
            </Link>
            <Link testID="go-packages" href="/packages">
                <Text>Packages</Text>
            </Link>
            <Link testID="go-safe-area" href="/safe-area">
                <Text>Safe area</Text>
            </Link>
            <Link testID="go-live" href="/live">
                <Text>Live query</Text>
            </Link>
            <Link testID="go-files" href="/files">
                <Text>Files</Text>
            </Link>
        </View>
    )
}
