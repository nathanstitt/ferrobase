import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'extra',
    version: '1.1.0',
    description: 'An operator package of the operation tests, with another migration 0002',
    peerVersions: { ferrobase: '*', demo: '^1' },
})
