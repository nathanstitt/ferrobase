import { defineManifest } from '@ferrobase/client/manifest'

// The reference package of spec 2d section 16: the files of a Yjs document. It is a reference, not a product. The spec
// calls it `drive-ref`; a package name has only `a-z` and `0-9`, so it is `driveref`.
export default defineManifest({
    name: 'driveref',
    version: '1.0.0',
    description: 'A reference for the files of a Yjs document: export, stable URL and upload',
    peerVersions: { ferrobase: '>=0.0.1 <1' },
    server: 'server/index.ts',
})
