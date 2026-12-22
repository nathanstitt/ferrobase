import { defineManifest } from '@ferrobase/client/manifest'

// The package of the tests of `ferrobase remote` (`tests/remote_*.rs`, plan remote-cli-1, ruling 27). The harness
// `tests/remote_support` copies it into a copy of the example app.
export default defineManifest({
    name: 'rmt',
    version: '1.0.0',
    description: 'The collections, hooks and functions of the remote command line tests',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
