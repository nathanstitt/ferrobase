import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'notes',
    version: '1.0.0',
    description: 'Notes, tags and authors of the example app',
    peerVersions: { ferrobase: '>=0.0.1 <1' },
    server: 'server/index.ts',
    // The listener `notes.hello` (`server/hello-listener.ts`).
    capabilities: { listen: ['hello'] },
    config: {
        host: { type: 'string', description: 'The host that the help names' },
        hideTips: { type: 'bool', default: false, description: 'Hide the tips topic' },
    },
    // The routes (`routes/`) and the help topics (`help/`) are the default directories.
    client: {
        nav: { label: 'Notes', icon: 'notebook', order: 10 },
        settings: [{ id: 'general', label: 'General', component: 'settings/general' }],
        helpTokens: { 'notes-host': { setting: 'host' } },
        // The slot `notes.cards`: other packages give cards that `routes/cards.tsx` shows.
        slotTypes: { cards: 'lib/slots#NoteCard' },
    },
})
