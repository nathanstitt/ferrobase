import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'drive',
    version: '1.0.0',
    description: 'Folders and files of the example app, also served over WebDAV',
    // `dav` is a required peer: the server installs the Rust package `dav` at start (DAV spec section 6.2), and the
    // entry of `dav.files` in server/index.ts needs it (`registry_not_a_peer`). `notes` is a required peer: drive gives
    // an entry to its slot `notes.cards` (`slot_not_a_peer`), and the server code and the route of `drive` import its
    // emoji normalizer (`@ferrobase-example/notes/lib/emoji/normalize`, an entry of the `exports` of its `package.json`).
    peerVersions: { ferrobase: '>=0.0.1 <1', dav: '>=0.0.1 <1', notes: '>=1.0.0 <2' },
    server: 'server/index.ts',
    // The routes (`routes/`) and the help topics (`help/`) are the default directories.
    client: {
        nav: { label: 'Drive', icon: 'folder', order: 20 },
        slots: { 'notes.cards': 'slots/card' },
    },
})
