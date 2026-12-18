import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'holder',
    version: '1.0.0',
    description: 'An operator package whose route runs sql, then fetch, then sql',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { fetch: ['127.0.0.1'], sql: true },
})
