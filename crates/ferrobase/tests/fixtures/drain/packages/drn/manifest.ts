import { defineManifest } from '@ferrobase/client/manifest'

// The package of the drain test (`tests/drain.rs`). The test copies it into a copy of the example app.
export default defineManifest({
    name: 'drn',
    version: '1.0.0',
    description: 'The collections and the hook of the drain test',
    peerVersions: { ferrobase: '*' },
    server: 'server/index.ts',
})
