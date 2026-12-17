import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'demo',
    version: '1.0.0',
    description: 'A package of the app that asks for fetch and sql',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { fetch: ['127.0.0.1'], sql: true },
})
