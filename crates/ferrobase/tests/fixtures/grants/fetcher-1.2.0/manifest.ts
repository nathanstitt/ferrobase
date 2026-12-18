import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'fetcher',
    version: '1.2.0',
    description: 'An operator package that asks for a narrower fetch list again',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { fetch: ['127.0.0.1'] },
})
