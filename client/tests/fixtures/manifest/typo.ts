// The server refuses a field that the manifest type does not know, and a manifest with no `peerVersions`. A line
// with `@ts-expect-error` must be a compile error, so that a type that stops refusing it fails `tsc`.
import { defineManifest } from '../../../src/manifest.ts'

export const typo = defineManifest({
    name: 'x',
    version: '1.0.0',
    description: 'x',
    peerVersions: { ferrobase: '*' },
    // @ts-expect-error: the field is `peerVersions`, and `peerVersion` is not a field of a manifest
    peerVersion: {},
})

export const noPeers =
    // @ts-expect-error: `peerVersions` is required
    defineManifest({ name: 'x', version: '1.0.0', description: 'x' })
