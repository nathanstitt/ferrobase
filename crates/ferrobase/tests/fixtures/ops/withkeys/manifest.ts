import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'withkeys',
    version: '1.0.0',
    description: 'An operator package with a setting that has a default and a secret',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
    config: { color: { type: 'string', default: 'blue', description: 'A color' } },
    secrets: { apiKey: { description: 'The key of the package' } },
})
