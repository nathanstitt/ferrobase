import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { mkdtempSync, rmSync, statSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test } from '@playwright/test'
import { contextList } from './contexts'
import { testHome } from './test-home'

// The screen of the example package `drive` (plan dav-2, Task 5): the seeded rows with the sizes of their files from the
// server function `drive.sizes`, and a trash and a restore through the buttons of the screen. The spec has its own
// server on a data directory that `ferrobase seed --env test` made, so the seed of the example (Ann, her folders and
// files) does not change the database of the other specs. `FERROBASE_E2E_BIN` names another binary (a local run with no
// release build in this checkout); CI uses the release binary, as the other specs do.

const root = join(import.meta.dirname, '..')
// The server binds port 0, and its ready line gives the address: no port of this spec can clash with another.
let base = ''
const binary = process.env.FERROBASE_E2E_BIN ?? join(root, 'target/release/ferrobase')
const asset = (name: string) => join(root, 'example/packages/drive/seed-assets', name)

let server: ChildProcess
let work: string
const contexts = contextList()

test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
})

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-drive-'))
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    // The public URL has no port, as in the Rust tests: a local origin, which the server lets in.
    const publicUrl = 'http://localhost'
    const env = { ...testHome(), PATH: emptyPath, FERROBASE_HTTP_PUBLIC_URL: publicUrl }
    const data = join(work, 'data')
    execFileSync(binary, ['seed', '--data', data, '--app', join(root, 'example'), '--env', 'test', '--json'], { env, stdio: ['ignore', 'pipe', 'pipe'] })
    const args = ['serve', '--app', join(root, 'example'), '--data', data, '--port', '0', '--public-url', publicUrl]
    server = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] })
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
    base = await new Promise<string>((resolve, reject) => {
        server.once('exit', (code) => reject(new Error(`ferrobase serve exited with ${code}:\n${log}`)))
        createInterface({ input: server.stdout! }).on('line', (line) => {
            if (!line.includes('"event":"ready"')) return
            const ready = JSON.parse(line) as { url?: string }
            if (ready.url === undefined) reject(new Error(`the ready line has no url: ${line}`))
            else resolve(ready.url)
        })
    })
})

test.afterAll(async () => {
    if (server && server.exitCode === null) {
        const exited = new Promise((resolve) => server.once('exit', resolve))
        server.kill()
        await exited
    }
    rmSync(work, { recursive: true, force: true })
})

test('the drive screen lists the seeded rows with their sizes, and a folder goes to the trash and back', async ({ browser }) => {
    const page = await (await contexts.newContext(browser)).newPage()
    await page.goto(`${base}/`)
    await page.getByTestId('sign-in-name').fill('ann@example.test')
    await page.getByTestId('sign-in-password').fill('seed-password')
    await page.getByTestId('sign-in-submit').click()
    await expect(page.getByTestId('sign-in')).toHaveCount(0)
    await page.getByTestId('nav-drive').click()

    const item = (name: string) => page.getByTestId('drive-item').filter({ hasText: name })
    for (const name of ['a.txt', 'b.txt', 'c.pdf']) {
        await expect(item(name).getByTestId('drive-kind')).toHaveText(`${statSync(asset(name)).size} bytes`)
    }
    await expect(item('Documents').getByTestId('drive-kind')).toHaveText('Folder')
    await expect(item('Shared').getByTestId('drive-kind')).toHaveText('Folder')

    // The folder `Shared` goes to the trash: it and its three files leave the list, and the trash shows the folder only.
    await item('Shared').getByTestId('drive-trash').click()
    for (const name of ['Shared', 'a.txt', 'b.txt', 'c.pdf']) {
        await expect(item(name)).toHaveCount(0)
    }
    const trashed = page.getByTestId('drive-trashed')
    await expect(trashed).toHaveCount(1)
    await expect(trashed).toContainText('Shared')
    await expect(item('Documents')).toHaveCount(1)

    // The restore brings the folder and its files back.
    await trashed.getByTestId('drive-restore').click()
    for (const name of ['Shared', 'a.txt', 'b.txt', 'c.pdf']) {
        await expect(item(name)).toHaveCount(1)
    }
    await expect(page.getByTestId('drive-trashed')).toHaveCount(0)
})
