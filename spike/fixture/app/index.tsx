import capitalize from 'lodash/capitalize'
import { Link, One } from 'one'
import { useEffect, useState } from 'react'
import { Image, type ImageSourcePropType, Linking, Pressable, Text, View } from 'react-native'
import logo from '../assets/logo.png'
import { buildLabel } from '../lib/build-label'
import { platformName } from '../lib/platform'
import { errorText, log, startUpdateFlow, takeUpdate } from '../lib/spike-updates'

// Vite types an image import as a URL string (web); the native build gives an asset id.
const logoSource = logo as unknown as ImageSourcePropType

// The server needs this value from the client to select a Hermes compiler. It is undefined on web.
type HermesGlobal = { HermesInternal?: { getRuntimeProperties?: () => Record<string, unknown> } }
const bytecodeVersion = (globalThis as HermesGlobal).HermesInternal?.getRuntimeProperties?.()['Bytecode Version']

// One.Updates reads its URL from this file when it exists (the spike's patch of One's native launcher).
const writeUpdatesUrl = async (url: string) => {
    const documents = One.FileSystem.getDirectories().documents
    const separator = documents.endsWith('/') ? '' : '/'
    await One.FileSystem.writeFile(`${documents}${separator}ferrobase-updates-url`, url)
}


export default function Home() {
    const [lazy, setLazy] = useState('')
    const [updateResult, setUpdateResult] = useState('')
    // A test starts the app with `fixture:///?server=<url>` to set the server with no "connect" screen.
    const [serverUrl, setServerUrl] = useState('')
    // Spike 2 (Tasks 5 and 6): a binary whose runtimeVersion is a fingerprint asks its server at each start.
    const [updateApp, setUpdateApp] = useState<string | undefined>()
    useEffect(() => {
        if (One.Updates.runtimeVersion !== 'spike-1') startUpdateFlow().then(setUpdateApp)
    }, [])
    useEffect(() => {
        Linking.getInitialURL().then((url) => {
            const match = url?.match(/[?&]server=([^&]+)/)
            if (match) setServerUrl(decodeURIComponent(match[1]))
        })
    }, [])
    const runUpdate = async (url?: string) => {
        try {
            if (url) await writeUpdatesUrl(url)
            setUpdateResult(await takeUpdate())
        } catch (error) {
            log(`error ${errorText(error)}`)
            setUpdateResult(`error:${String(error)}`)
        }
    }
    const load = async () => {
        const mod = await import('../lib/lazy')
        setLazy(mod.lazyResult)
    }
    if (updateApp) {
        // The server has no bundle for this binary: a plain screen, and the bundle that runs stays.
        return (
            <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', padding: 24 }}>
                <Text testID="update-app">{`Update the app. ${updateApp}`}</Text>
            </View>
        )
    }
    return (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Text testID="home-title">Ferrobase spike</Text>
            <Image testID="home-image" source={logoSource} style={{ width: 64, height: 64 }} />
            <Text testID="platform-name">{platformName}</Text>
            <Text testID="bytecode-version">{`hbc:${String(bytecodeVersion)}`}</Text>
            <Text testID="cjs-result">{capitalize('lodash')}</Text>
            <Pressable testID="load-button" role="button" onPress={load}>
                <Text>Load</Text>
            </Pressable>
            <Text testID="lazy-result">{lazy}</Text>
            <Text testID="server-url">{`srv:${serverUrl}`}</Text>
            <Text testID="build-label">{`build:${buildLabel}`}</Text>
            <Pressable testID="update-check" role="button" onPress={() => runUpdate()}>
                <Text>Update</Text>
            </Pressable>
            <Pressable testID="update-use-b" role="button" onPress={() => runUpdate('http://localhost:4181')}>
                <Text>Server B</Text>
            </Pressable>
            <Text testID="update-result">{updateResult}</Text>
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
            <Link testID="go-depfix" href="/depfix">
                <Text>Depfix</Text>
            </Link>
            <Link testID="go-q6" href="/q6">
                <Text>Q6 uniwind</Text>
            </Link>
        </View>
    )
}
