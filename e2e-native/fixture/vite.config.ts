import tailwindcss from '@tailwindcss/vite'
import { one } from 'one/vite'
import { uniwind } from 'uniwind/vite'
import type { UserConfig } from 'vite'

// The binary's runtimeVersion is the fingerprint of the fixture (`ferrobase fingerprint`), which hashes this file.
// So the value comes from the environment (e2e-native/build-binaries.sh sets it), not from the text of this file.
// No update URL: the embedded bundle runs with updates off (serving updates is part 5c).
const runtimeVersion = process.env.FIXTURE_RUNTIME_VERSION ?? 'unset'

export default {
    plugins: [
        tailwindcss(),
        uniwind({ cssEntryFile: './global.css', dtsFile: './uniwind-types.d.ts' }),
        one({
            web: { defaultRenderMode: 'spa' },
            native: {
                app: {
                    name: 'Fixture',
                    // not `fixture`: the spike's app, often on the same simulator, has that scheme
                    scheme: 'ferrobasefixture',
                    updates: { runtimeVersion },
                    location: { whenInUse: 'The fixture reads your position to test the location module.' },
                    ios: { bundleId: 'org.ferrobase.e2e.fixture' },
                    android: { applicationId: 'org.ferrobase.e2e.fixture' },
                },
            },
        }),
    ],
} satisfies UserConfig
