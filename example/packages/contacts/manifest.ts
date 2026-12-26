import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'contacts',
    version: '1.0.0',
    description: 'Address books and cards of the example app, also served over CardDAV',
    // `dav` is a required peer: the server installs the Rust package `dav` at start (DAV spec section 6.2), and the
    // entry of `dav.addressbooks` in server/index.ts needs it (`registry_not_a_peer`).
    peerVersions: { ferrobase: '>=0.0.1 <1', dav: '>=0.0.1 <1' },
    server: 'server/index.ts',
    // The routes (`routes/`) and the help topics (`help/`) are the default directories.
    client: {
        nav: { label: 'Contacts', icon: 'contact', order: 40 },
    },
})
