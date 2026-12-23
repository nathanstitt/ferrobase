import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'calendar',
    version: '1.1.0',
    description: 'An operator package that publishes one pure module for its peers',
    peerVersions: { ferrobase: '*' },
})
