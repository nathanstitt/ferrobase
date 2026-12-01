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
                    // Task 8: the build-time update URL is the HTTPS dev server on this Mac's LAN (.local name); a deep link
                    // fixture:///?server=<url> sets another one at run time.
                    updates: { url: 'https://charlie-brown.local:4443/hbc-99', runtimeVersion: 'spike-1' },
                    location: { whenInUse: 'The spike reads your position to test the location module.' },
                    ios: {
                        bundleId: 'org.ferrobase.spike.fixture',
                        infoPlist: {
                            NSLocalNetworkUsageDescription: 'The spike downloads app updates from a server on your local network.',
                        },
                    },
                    android: { applicationId: 'org.ferrobase.spike.fixture' },
                },
            },
        }),
    ],
} satisfies UserConfig
