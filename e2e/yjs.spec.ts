// Yjs documents against the real server (plan 2d-3 Task 19; record 9.1). Each device is a connection with the SQL queue
// in this process (client/tests/e2e-yjs-kit.ts): no page. Device A connects through a TCP proxy, which makes it offline.
// Each wait is on a change of a doc, never on a time.

import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { expect, test } from '@playwright/test'
import { createDocument, type Device, device } from '../client/tests/e2e-yjs-kit'
import { type Proxy, startProxy } from './proxy'
import { testId } from './test-id'
import { EMAIL, PASSWORD, startYjsServer, type YjsServer } from './yjs-serve'

const DOC = '01J00000000000000000000D01'

let server: YjsServer | undefined
let proxy: Proxy | undefined
const devices: Device[] = []
const directories: string[] = []

test.afterEach(async () => {
    for (const each of devices.splice(0)) each.close()
    await proxy?.close()
    await server?.remove()
    proxy = undefined
    server = undefined
    for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})

function newDirectory(): string {
    const made = mkdtempSync(join(tmpdir(), 'ferrobase-device-'))
    directories.push(made)
    return made
}

async function newDevice(port: number, directory = newDirectory()): Promise<Device> {
    const made = await device(port, EMAIL, PASSWORD, directory)
    devices.push(made)
    return made
}

/** `serve` with `flags`, device A behind the proxy, and device B and an observer at the server; all three have `base `. */
async function scene(flags: string[]) {
    server = await startYjsServer(flags)
    proxy = await startProxy(server.port)
    const directory = newDirectory()
    const a = await newDevice(proxy.port, directory)
    const b = await newDevice(server.port)
    const c = await newDevice(server.port)
    await createDocument(b, testId('row'), DOC)
    const onB = b.open(DOC, 2)
    const onC = c.open(DOC, 3)
    await Promise.all([onB.provider.synced, onC.provider.synced])
    const onA = a.open(DOC, 1)
    await onA.provider.synced
    onA.type('base ')
    await Promise.all([onB.until((text) => text === 'base '), onC.until((text) => text === 'base ')])
    return { server, proxy, directory, a, onA, onB, onC }
}

/** Device A starts again (an app restart) while its socket waits, then gets its socket. */
async function restartA(a: Device, directory: string, through: Proxy) {
    a.close()
    const again = await newDevice(through.port, directory)
    const onA = again.open(DOC, 4)
    // From the local store, with no server.
    await onA.until((text) => text.includes('[A offline]'))
    through.release()
    return onA
}

const count = (text: string, part: string) => text.split(part).length - 1

test('E1 reconnect_after_a_server_restart_with_offline_edits', async () => {
    const { server, proxy, directory, a, onA, onB, onC } = await scene([])
    proxy.cut()
    proxy.holdSockets()
    onA.type('[A offline]')
    onB.type('[B online]')
    await onC.until((text) => text.includes('[B online]'))
    await server.stop()
    await server.start()
    const after = await restartA(a, directory, proxy)

    const both = (text: string) => text.includes('[A offline]') && text.includes('[B online]')
    await Promise.all([after.until(both), onB.until(both), onC.until(both)])
    expect(after.text()).toBe(onB.text())
    for (const part of ['base ', '[A offline]', '[B online]']) expect(count(onB.text(), part)).toBe(1)
})

test('E2 reconnect_after_compaction', async () => {
    const { server, proxy, directory, a, onA, onB, onC } = await scene(['--yjs-compact-max-rows', '2'])
    proxy.cut()
    proxy.holdSockets()
    onA.type('[A offline]')
    const edits = [1, 2, 3, 4, 5, 6, 7, 8].map((n) => `[B${n}]`)
    for (const edit of edits) {
        onB.type(edit)
        // Each edit is committed before the next one: a row of the log of its own.
        await onC.until((text) => text.includes(edit))
    }
    const after = await restartA(a, directory, proxy)

    const all = (text: string) => text.includes('[A offline]') && text.includes('[B8]')
    await Promise.all([after.until(all), onB.until(all), onC.until(all)])
    expect(after.text()).toBe(onB.text())
    for (const part of ['base ', '[A offline]', ...edits]) expect(count(onB.text(), part)).toBe(1)

    // The log was compacted: fewer rows than the updates of the test (the base, eight of B, one of A).
    await server.stop()
    const database = new DatabaseSync(join(server.data, 'db', 'data.sqlite'), { readOnly: true })
    const rows = Number(database.prepare('SELECT COUNT(*) AS n FROM _yjs_updates').get()?.n)
    const checkpoints = Number(database.prepare('SELECT COUNT(*) AS n FROM _yjs_checkpoints WHERE document = ?').get(DOC)?.n)
    database.close()
    expect(rows).toBeLessThan(10)
    expect(checkpoints).toBe(1)
})
