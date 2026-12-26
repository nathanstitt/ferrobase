// An edit that the server refuses for good is kept as recoverable work (plan 2d-3 Task 19b; 2d spec section 13.4). The
// server is `ferrobase test-server` with `max_structs` 1,000, so a step budget of 32,000: the paste of 1 MB is one
// struct and commits; 200 edits at spaced places of it split the long item (about 97,700 steps) and are refused.

import { expect, type Locator, type Page, test } from '@playwright/test'
import { type Proxy, startProxy } from './proxy'
import { startYjsServer, type YjsTestServer } from './yjs-server'

const PASTED = 1_000_000
const EDITS = 200

let server: YjsTestServer | undefined
let proxy: Proxy | undefined

test.beforeAll(async () => {
    server = await startYjsServer(1000)
    proxy = await startProxy(Number(new URL(server.url).port))
})

test.afterAll(async () => {
    await proxy?.close()
    await server?.remove()
})

/** How often `part` is in the text of `field`. */
const count = (field: Locator, part: string) =>
    field.evaluate((element, wanted) => ((element as HTMLTextAreaElement).value ?? element.textContent ?? '').split(wanted).length - 1, part)

/** Sets the value of the textarea as a user's input does: one change of the Y.Text for each entry of `edits`. */
const edit = (field: Locator, edits: { at: number; text: string }[]) =>
    field.evaluate((element, changes) => {
        const area = element as HTMLTextAreaElement
        const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set
        for (const { at, text } of changes) {
            set?.call(area, area.value.slice(0, at) + text + area.value.slice(at))
            area.dispatchEvent(new Event('input', { bubbles: true }))
        }
    }, edits)

/** The binary frames that `page` sends from now on. */
function binaryFramesOf(page: Page): { sent: number } {
    const seen = { sent: 0 }
    page.on('websocket', (socket) =>
        socket.on('framesent', (frame) => {
            if (typeof frame.payload !== 'string') seen.sent += 1
        })
    )
    return seen
}

test('E3 a_refused_edit_is_kept_as_recoverable_work', async ({ browser }) => {
    const direct = server!.url
    const through = `http://127.0.0.1:${proxy!.port}`
    const contextA = await browser.newContext()
    const contextB = await browser.newContext()
    const a = await contextA.newPage()
    const b = await contextB.newPage()
    // Before the first load, so that the count holds each socket of the page.
    const frames = binaryFramesOf(a)
    await a.goto(`${through}/doc`)
    const id = (await a.getByTestId('yjs-doc-id').textContent())!.trim()
    const textA = a.getByTestId('yjs-text')
    const textB = b.getByTestId('yjs-text')
    const statusA = a.getByTestId('yjs-status')
    const recoverable = a.getByTestId('yjs-recoverable')
    const recoverableText = a.getByTestId('yjs-recoverable-text')

    await a.goto(`${through}/doc?id=${id}`)
    await b.goto(`${direct}/doc?id=${id}`)
    await expect(statusA).toHaveText('synced')
    await expect(b.getByTestId('yjs-status')).toHaveText('synced')
    await edit(textA, [{ at: 0, text: 'p'.repeat(PASTED) }])
    // B has it: the paste is committed.
    await expect.poll(() => count(textB, 'p')).toBe(PASTED)

    proxy!.cut()
    proxy!.holdSockets()
    await expect(statusA).toHaveText('offline')
    const spaced = Array.from({ length: EDITS }, (_, n) => ({ at: (n + 1) * Math.floor(PASTED / (EDITS + 1)), text: 'q' }))
    await edit(textA, spaced)
    proxy!.release()
    await expect(statusA).toHaveText('refused')

    const sentAtRefusal = frames.sent
    // The store holds the refused edits before the page goes.
    await expect(recoverable).toHaveText(`${id} refused`)
    await a.reload()
    await expect(statusA).toHaveText('refused')
    await expect.poll(() => count(textA, 'q')).toBe(EDITS)
    await expect(recoverable).toHaveText(`${id} refused`)
    await expect.poll(() => count(recoverableText, 'q')).toBe(EDITS)

    await edit(textA, [{ at: 0, text: '[more]' }])
    await expect.poll(() => count(recoverableText, '[more]')).toBe(1)

    await b.reload()
    await expect.poll(() => count(textB, 'p')).toBe(PASTED)
    expect([await count(textB, 'q'), await count(textB, '[more]')]).toEqual([0, 0])
    await edit(textB, [{ at: 0, text: '[B]' }])
    await expect.poll(() => count(textB, '[B]')).toBe(1)

    // No frame of the document since the refusal, also over the reload.
    expect(frames.sent).toBe(sentAtRefusal)
    await a.getByTestId('yjs-discard').click()
    await expect(recoverable).toHaveCount(0)
    await expect(statusA).toHaveText('synced')
    await expect.poll(() => count(textA, '[B]')).toBe(1)
    // A's new doc has B's edit, which only the server could give it: it is committed.
    expect([await count(textA, 'p'), await count(textA, 'q'), await count(textA, '[more]')]).toEqual([PASTED, 0, 0])
    await b.reload()
    await expect(b.getByTestId('yjs-status')).toHaveText('synced')
    await contextA.close()
    await contextB.close()
})
