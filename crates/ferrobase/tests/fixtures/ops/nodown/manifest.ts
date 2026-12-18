import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'nodown',
    version: '1.0.0',
    description: 'An operator package whose migration has no down section',
    peerVersions: { ferrobase: '*' },
})
