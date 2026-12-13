// Native assets on a device. `pixel` has three scales of different sizes (10, 20 and 30 pixels square), so the
// loaded size tells which file the platform chose. `marker.bmp` is a type that is no Android drawable, so the build
// puts it in `raw/` (BMP, not ICO: One's iOS prebuild also bundles the app, and its asset types have no .ico).
// React Native's Image resolves only drawables by name, so on Android the screen loads it by
// its `android.resource://<package>/raw/<name>` URI (the name is the one that resolveAssetSource gives), which
// reads the raw resource from the APK. On iOS both load from the files beside the bundle.
// Log lines (console.error): `[fixture-assets] resolve <name> uri=<uri> scale=<s> pixelRatio=<r>` at render and
// `[fixture-assets] load <name> w=<w> h=<h> uri=<uri>` or `[fixture-assets] error <name> <message>` on load.
import { useState } from 'react'
import { Image, type ImageErrorEvent, type ImageLoadEvent, type ImageSourcePropType, PixelRatio, Platform, Text, View } from 'react-native'
import marker from '../assets/marker.bmp'
import pixel from '../assets/pixel.png'

const log = (message: string) => console.error(`[fixture-assets] ${message}`)

// Vite types an asset import as a URL string (web); the native build gives an asset id.
const pixelSource = pixel as unknown as ImageSourcePropType
const markerAsset = marker as unknown as number

const resolvedPixel = Image.resolveAssetSource(pixelSource)
const resolvedMarker = Image.resolveAssetSource(markerAsset)
const markerSource =
    Platform.OS === 'android'
        ? { uri: `android.resource://org.ferrobase.e2e.fixture/raw/${resolvedMarker?.uri}` }
        : (resolvedMarker ?? { uri: 'unresolved' })

let logged = false
function logResolved() {
    if (logged) return
    logged = true
    const ratio = PixelRatio.get()
    log(`resolve pixel uri=${resolvedPixel?.uri} scale=${resolvedPixel?.scale} pixelRatio=${ratio}`)
    log(`resolve marker uri=${resolvedMarker?.uri} scale=${resolvedMarker?.scale} pixelRatio=${ratio}`)
}

function useLoadState(name: string) {
    const [state, setState] = useState('wait')
    const onLoad = (event: ImageLoadEvent) => {
        const { width, height, uri } = event.nativeEvent.source
        log(`load ${name} w=${width} h=${height} uri=${uri}`)
        setState(`${width}x${height}`)
    }
    const onError = (event: ImageErrorEvent) => {
        log(`error ${name} ${event.nativeEvent.error}`)
        setState('error')
    }
    return { label: `${name}:${state}`, onLoad, onError }
}

export default function Assets() {
    logResolved()
    const pixelLoad = useLoadState('pixel')
    const markerLoad = useLoadState('marker')
    return (
        <View nativeID="MARKER_ASSETS" style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            <Image testID="asset-pixel" source={pixelSource} onLoad={pixelLoad.onLoad} onError={pixelLoad.onError} />
            <Text testID="asset-pixel-state">{pixelLoad.label}</Text>
            <Image
                testID="asset-marker"
                source={markerSource}
                style={{ width: 16, height: 16 }}
                onLoad={markerLoad.onLoad}
                onError={markerLoad.onError}
            />
            <Text testID="asset-marker-state">{markerLoad.label}</Text>
        </View>
    )
}
