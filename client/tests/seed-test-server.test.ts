// `startServer` of `@ferrobase/client/testing` on an app that a package seeds: the test server restores the snapshot of the
// seed, and `signInAs` gives a session of the seeded user with no password. A sync client of that session reads the seeded row.
import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createCollection, createLiveQueryCollection } from '@tanstack/db'
import { afterAll, beforeAll, expect, it } from 'vitest'
import { connect, ferrobaseCollection } from '../src/index.ts'
import { startServer } from '../src/testing.ts'
import schema from './fixtures/seeded/packages/demo/schema.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'release/ferrobase')

let root = ''
let app = ''
let web = ''

// The app: a copy of the example copy of tests/global-setup.ts with the package `demo` of the fixture, its migration made by
// the binary (as an app developer would), its types and its web build.
beforeAll(() => {
    process.env.FERROBASE_BIN = binary
    root = mkdtempSync(join(tmpdir(), 'ferrobase-seeded-'))
    app = join(root, 'app')
    web = join(root, 'web')
    const source = process.env.FERROBASE_TEST_APP
    if (source === undefined) throw new Error('FERROBASE_TEST_APP is not set: run the tests with vitest')
    cpSync(source, app, { recursive: true, filter: (path) => !path.endsWith('/node_modules') })
    symlinkSync(join(source, 'node_modules'), join(app, 'node_modules'))
    cpSync(join(import.meta.dirname, 'fixtures/seeded/packages/demo'), join(app, 'packages/demo'), { recursive: true })
    execFileSync(binary, ['migrate', 'generate', '--app', app, '--package', 'demo', '--name', 'init'], { stdio: ['ignore', 'ignore', 'inherit'] })
    execFileSync(binary, ['types', '--app', app], { stdio: ['ignore', 'ignore', 'inherit'] })
    execFileSync(binary, ['build', '--app', app, '--out', web], { stdio: ['ignore', 'ignore', 'inherit'] })
})

afterAll(() => {
    rmSync(root, { recursive: true, force: true })
})

it('signInAs signs in as a seeded user, and a sync client of its session reads the seeded row', async () => {
    const server = await startServer({ app, prebuilt: web })
    try {
        const ann = await server.signInAs('ann@example.test')
        expect(ann.id).toMatch(/^[0-9A-Z]{26}$/)
        const connection = connect({ url: `${server.url.replace('http:', 'ws:')}/ws`, auth: async () => ann.token })
        try {
            const notes = createCollection(ferrobaseCollection({ connection, package: 'demo', collection: schema.notes }))
            const view = createLiveQueryCollection((q) => q.from({ note: notes }))
            // The wait is on the change event of the live query (with its initial state, so that no change is missed); the
            // limit is the time-out of the test.
            const inserted = new Promise<{ title: string }>((resolveInsert) => {
                const subscription = view.subscribeChanges(
                    (changes) => {
                        const change = changes.find((candidate) => candidate.type === 'insert')
                        if (change === undefined) return
                        subscription.unsubscribe()
                        resolveInsert(change.value)
                    },
                    { includeInitialState: true }
                )
            })
            await view.preload()
            expect((await inserted).title).toBe('seeded-note')
            expect(view.toArray).toHaveLength(1)
        } finally {
            connection.close()
        }
        await expect(server.signInAs('nobody@example.test')).rejects.toThrow(/not_found/)
    } finally {
        await server.stop()
    }
})
