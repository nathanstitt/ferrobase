import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'fetcher',
    version: '1.0.0',
    description: 'An operator package that asks for fetch',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { fetch: ['127.0.0.1'] },
})
