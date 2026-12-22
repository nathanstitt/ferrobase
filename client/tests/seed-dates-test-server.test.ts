// The seed dates end to end (plan seed dates, Task 4): a test server of an app whose seed writes `at('+1d10m', ctx.clock)`
// and `dayAt({ months: -3, day: 1 }, ctx.clock)`, with `seed.clock` and `seed.utcOffsetMinutes` in the app's `package.json`.
// The test computes the same values in Node with `at` and `dayAt` of `../src/seed.ts` and the `seed` of the ready line.
import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createCollection, createLiveQueryCollection } from '@tanstack/db'
import { afterAll, beforeAll, expect, it } from 'vitest'
import { connect, ferrobaseCollection } from '../src/index.ts'
import { at, dayAt } from '../src/seed.ts'
import { startServer } from '../src/testing.ts'
import schema from './fixtures/seed-dates/packages/demo/schema.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'release/ferrobase')

let root = ''
let app = ''
let web = ''

// The app: a copy of the example copy of tests/global-setup.ts with the package `demo` of the fixture, its migration made by
// the binary, its types and its web build. The seed clock is a day at the end of a February, with an offset of +5:30.
beforeAll(() => {
    root = mkdtempSync(join(tmpdir(), 'ferrobase-seed-dates-'))
    app = join(root, 'app')
    web = join(root, 'web')
    const source = process.env.FERROBASE_TEST_APP
    if (source === undefined) throw new Error('FERROBASE_TEST_APP is not set: run the tests with vitest')
    cpSync(source, app, { recursive: true, filter: (path) => !path.endsWith('/node_modules') })
    symlinkSync(join(source, 'node_modules'), join(app, 'node_modules'))
    cpSync(join(import.meta.dirname, 'fixtures/seed-dates/packages/demo'), join(app, 'packages/demo'), { recursive: true })
    const packagePath = join(app, 'package.json')
    const packageJson = JSON.parse(readFileSync(packagePath, 'utf8'))
    packageJson.ferrobase = { ...packageJson.ferrobase, seed: { clock: '2027-02-28', utcOffsetMinutes: 330 } }
    writeFileSync(packagePath, JSON.stringify(packageJson, null, 4))
    execFileSync(binary, ['migrate', 'generate', '--app', app, '--package', 'demo', '--name', 'init'], { stdio: ['ignore', 'ignore', 'inherit'] })
    execFileSync(binary, ['types', '--app', app], { stdio: ['ignore', 'ignore', 'inherit'] })
    execFileSync(binary, ['build', '--app', app, '--out', web], { stdio: ['ignore', 'ignore', 'inherit'] })
})

afterAll(() => {
    rmSync(root, { recursive: true, force: true })
})

it('the seeded dates are the values of at and dayAt of the ready line seed', async () => {
    const server = await startServer({ app, prebuilt: web, binary })
    try {
        const seed = server.seed
        if (seed === undefined) throw new Error('the ready line has no seed')
        expect({ day: seed.day, utcOffsetMinutes: seed.utcOffsetMinutes }).toEqual({ day: '2027-02-28', utcOffsetMinutes: 330 })
        const ann = await server.signInAs('ann@example.test')
        const connection = connect({ url: `${server.url.replace('http:', 'ws:')}/ws`, auth: async () => ann.token })
        try {
            const notes = createCollection(ferrobaseCollection({ connection, package: 'demo', collection: schema.notes }))
            const view = createLiveQueryCollection((q) => q.from({ note: notes }))
            // The wait is on the change event of the live query (with its initial state, so that no change is missed); the
            // limit is the time-out of the test.
            const inserted = new Promise<{ due?: number | null; start?: string | null }>((resolveInsert) => {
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
            const row = await inserted
            expect(row.due).toBe(at('+1d10m', seed))
            expect(row.start).toBe(dayAt({ months: -3, day: 1 }, seed))
            // A check of the values by hand: three months before February 2027 is November 2026, day 1. 2027-02-28T00:00Z is
            // 1_803_772_800_000; +5:30 puts the midnight 19_800_000 before it, and '+1d10m' is 87_000_000 after that.
            expect(row.start).toBe('2026-11-01')
            expect(row.due).toBe(1_803_840_000_000)
        } finally {
            connection.close()
        }
    } finally {
        await server.stop()
    }
})
