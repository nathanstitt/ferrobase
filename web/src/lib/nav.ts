// The sidebar of the docs. Each page is one `## ` section of the main README (its slug is the slug of the heading), or
// the README of the client package. docs-source.ts stops the build when a section is missing here, or a slug has no
// section.
export interface DocPage {
    slug: string
    label: string
    description: string
}

export interface DocSection {
    heading: string
    pages: DocPage[]
}

export const CLIENT_README_SLUG = 'client-package'

export const docsNav: DocSection[] = [
    {
        heading: 'Start here',
        pages: [
            {
                slug: 'quick-start',
                label: 'Quick start',
                description: 'Build Ferrobase from source and run the example app.',
            },
            {
                slug: 'state-a-thin-slice',
                label: 'Project state',
                description: 'What works now, and what can change.',
            },
            {
                slug: 'develop-ferrobase-dev',
                label: 'Dev server',
                description: 'Run an app with hot updates on web and native.',
            },
            {
                slug: 'configuration',
                label: 'Configuration',
                description: 'Where the server gets its settings, and which source wins.',
            },
        ],
    },
    {
        heading: 'Data',
        pages: [
            {
                slug: 'change-the-schema',
                label: 'Schema and migrations',
                description: 'Declare collections in TypeScript and generate SQL migrations.',
            },
            {
                slug: 'rules',
                label: 'Rules',
                description: 'Set who can read, create, change and delete each row.',
            },
            {
                slug: 'filters-and-rules-as-json',
                label: 'Filters and rules as JSON',
                description: 'The JSON format of filters and rules.',
            },
            {
                slug: 'ids',
                label: 'Ids',
                description: 'The format of row ids, and who makes them.',
            },
            {
                slug: 'extra-fields-of-users',
                label: 'Extra fields of users',
                description: 'Add your own fields to users, with read and write rules.',
            },
            {
                slug: 'core-collections-user-groups',
                label: 'User groups',
                description: 'The core collections for groups of users.',
            },
            {
                slug: 'the-audit-log',
                label: 'The audit log',
                description: 'Record who changed a record, what changed, and when.',
            },
            {
                slug: 'seed-data',
                label: 'Seed data',
                description: 'Fill a database with data for development, tests and demos.',
            },
            {
                slug: 'web-e2e-ferrobase-test-e2e',
                label: 'Web e2e',
                description: 'Run the Playwright tests of an app, with one test server for each worker.',
            },
        ],
    },
    {
        heading: 'Client',
        pages: [
            {
                slug: 'use-a-collection-in-the-app',
                label: 'Use a collection',
                description: 'Connect the app, and read and write rows with types.',
            },
            {
                slug: 'ordered-and-limited-queries',
                label: 'Ordered and limited queries',
                description: 'Subscribe to the first rows of an ordered query.',
            },
            {
                slug: 'related-rows',
                label: 'Related rows',
                description: 'Read rows together with the rows that they refer to.',
            },
            {
                slug: 'the-size-limit-of-a-text-or-a-json-value',
                label: 'The size limit of a text or a json value',
                description: 'Set the most bytes that a text or a json field can have.',
            },
            {
                slug: 'aggregates',
                label: 'Aggregates',
                description: 'Subscribe to values that the server computes over rows.',
            },
            {
                slug: 'search',
                label: 'Search',
                description: 'Declare a full-text index and search it from the app.',
            },
            {
                slug: 'offline-writes',
                label: 'Offline writes',
                description: 'Queue writes while the client is offline.',
            },
            {
                slug: 'reconnect',
                label: 'Reconnect',
                description: 'What the client does when it loses its connection.',
            },
            {
                slug: CLIENT_README_SLUG,
                label: '@ferrobase/client',
                description: 'The modules of the TypeScript client package.',
            },
        ],
    },
    {
        heading: 'Server',
        pages: [
            {
                slug: 'auth',
                label: 'Auth',
                description: 'Sign-in methods, sessions, second factors and keys.',
            },
            {
                slug: 'server-code',
                label: 'Server code',
                description: 'Write hooks, routes and jobs in TypeScript.',
            },
            {
                slug: 'files',
                label: 'Files',
                description: 'Upload, attach and download files, on disk or in S3.',
            },
            {
                slug: 'collaborative-documents',
                label: 'Collaborative documents',
                description: 'Store, sync and version a Yjs document for each row.',
            },
            {
                slug: 'remote-command-line',
                label: 'Remote command line',
                description: 'Use the data of a running server from a script or an agent, and the v1 HTTP API.',
            },
            {
                slug: 'email',
                label: 'Email',
                description: 'Send email from the server, with templates.',
            },
            {
                slug: 'push',
                label: 'Push',
                description: 'Send push notifications to devices.',
            },
            {
                slug: 'convert',
                label: 'Convert',
                description: 'Convert documents in a separate, limited process.',
            },
            {
                slug: 'dav',
                label: 'DAV',
                description: 'Serve files of the app over WebDAV.',
            },
            {
                slug: 'the-mail-protocols-package-mailproto',
                label: 'Mail protocols',
                description: 'Store mail in mailboxes, with members, addresses and search.',
            },
        ],
    },
    {
        heading: 'Packages',
        pages: [
            {
                slug: 'packages',
                label: 'Packages',
                description: 'The parts of a package, its manifest and its peers.',
            },
            {
                slug: 'packages-operations',
                label: 'Operations',
                description: 'Install, upgrade and remove packages.',
            },
            {
                slug: 'packages-from-npm',
                label: 'Packages from npm',
                description: 'Install packages from an npm registry.',
            },
            {
                slug: 'packages-from-git',
                label: 'Packages from git',
                description: 'Install packages from a git repository, by commit.',
            },
            {
                slug: 'packages-client-code',
                label: 'Client code',
                description: 'Add client code and help topics to a package.',
            },
            {
                slug: 'imports-between-packages',
                label: 'Imports between packages',
                description: 'Import the published modules of a peer by its npm name.',
            },
            {
                slug: 'rust-packages',
                label: 'Rust packages',
                description: 'Write a package in Rust.',
            },
        ],
    },
    {
        heading: 'Build and native',
        pages: [
            {
                slug: 'build-for-production',
                label: 'Build for production',
                description: 'Build the web app and the server code.',
            },
            {
                slug: 'serve-a-prebuilt-build',
                label: 'Serve a prebuilt build',
                description: 'Start the server from a build that you made before.',
            },
            {
                slug: 'build-a-native-bundle',
                label: 'Build a native bundle',
                description: 'Build the Hermes bundle of a native app.',
            },
            {
                slug: 'serve-updates-to-native-apps',
                label: 'Native updates',
                description: 'Publish updates that native apps download from the server.',
            },
        ],
    },
    {
        heading: 'Operate',
        pages: [
            {
                slug: 'tls',
                label: 'TLS',
                description: 'Use certificates from ACME or from files.',
            },
            {
                slug: 'backups',
                label: 'Backups',
                description: 'Make, list and restore backups.',
            },
            {
                slug: 'logs',
                label: 'Logs',
                description: 'Set up the log, and read it.',
            },
            {
                slug: 'limits-and-flags',
                label: 'Limits and flags',
                description: 'The limits of the server, and the flags that change them.',
            },
            {
                slug: 'shard-mode',
                label: 'Shard mode',
                description: 'Run more than one org in one process.',
            },
            {
                slug: 'the-router',
                label: 'The router',
                description: 'Run many orgs in shards behind one router.',
            },
            {
                slug: 'restore-a-data-directory-ferrobase-data-new-id',
                label: 'Restore a data directory',
                description: 'Give a restored data directory a new id.',
            },
            {
                slug: 'check-and-repair-a-search-index-ferrobase-data-reindex',
                label: 'Repair a search index',
                description: 'Check a search index and build it again.',
            },
        ],
    },
    {
        heading: 'Protocol',
        pages: [
            {
                slug: 'sync-protocol',
                label: 'Sync protocol',
                description: 'The messages between a client and the server.',
            },
            {
                slug: 'sync-errors',
                label: 'Sync errors',
                description: 'The error codes of the sync protocol.',
            },
        ],
    },
    {
        heading: 'Contribute',
        pages: [
            {
                slug: 'layout',
                label: 'Repository layout',
                description: 'The directories of the repository.',
            },
            {
                slug: 'checks',
                label: 'Checks',
                description: 'The commands that check a change, and the rules for contributors.',
            },
            {
                slug: 'dependencies',
                label: 'Dependencies',
                description: 'Dependencies that need special attention.',
            },
            {
                slug: 'documents',
                label: 'Design documents',
                description: 'The design documents of each part.',
            },
        ],
    },
]

export const docsOrder: DocPage[] = docsNav.flatMap(section => section.pages)
