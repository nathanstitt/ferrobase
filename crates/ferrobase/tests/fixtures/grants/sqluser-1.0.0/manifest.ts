import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'sqluser',
    version: '1.0.0',
    description: 'An operator package that asks for sql',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    capabilities: { sql: true },
})
