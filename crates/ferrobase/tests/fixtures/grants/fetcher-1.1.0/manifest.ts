import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'fetcher',
    version: '1.1.0',
    description: 'An operator package that asks for a wider fetch list and for sql',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { fetch: ['127.0.0.1', '*.example.test'], sql: true },
})
