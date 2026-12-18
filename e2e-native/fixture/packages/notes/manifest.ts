// The routes (`routes/`) and the help topics (`help/`) are the default directories (app/packages.tsx shows them).
export default {
    name: 'notes',
    version: '1.0.0',
    description: 'Test package notes',
    peerVersions: { ferrobase: '*' },
    client: { nav: { label: 'Notes', icon: 'notebook', order: 1 } },
}
