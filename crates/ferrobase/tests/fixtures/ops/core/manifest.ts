import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'core',
    version: '1.0.0',
    description: 'A package named core: the name of the built-in package of an older Ferrobase',
    peerVersions: { ferrobase: '*' },
})
