import tailwindcss from '@tailwindcss/vite'
import { one } from 'one/vite'
import { uniwind } from 'uniwind/vite'
import type { UserConfig } from 'vite'

export default {
    plugins: [
        tailwindcss(),
        uniwind({ cssEntryFile: './global.css', dtsFile: './uniwind-types.d.ts' }),
        one({
            web: { defaultRenderMode: 'spa' },
            native: {
                app: {
                    name: 'Fixture',
                    scheme: 'fixture',
                    updates: { url: 'http://localhost:4180', runtimeVersion: 'spike-1' },
                    location: { whenInUse: 'The spike reads your position to test the location module.' },
                    ios: { bundleId: 'org.ferrobase.spike.fixture' },
                    android: { applicationId: 'org.ferrobase.spike.fixture' },
                },
            },
        }),
    ],
} satisfies UserConfig
