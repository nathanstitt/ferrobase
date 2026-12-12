import { execFileSync } from 'node:child_process'
import { join } from 'node:path'
import { expect, test } from '@playwright/test'
import { contextList } from './contexts'
import { testHome } from './test-home'
import { testId } from './test-id'

// The example's invite page (plan Task 23; 1c spec 16.1 and 25): an invited person opens the link of the invite, sets a
// name and a password, and is signed in. The test makes the invite with `ferrobase auth create-user --invite` through
// the control socket of the server of start-server.sh, whose data directory the config names
// (`FERROBASE_E2E_DATA`), and whose `auth.urls.invite` template gives the link. Each wait is on an event.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const binary = join(import.meta.dirname, '..', 'target/release/ferrobase')
const contexts = contextList()

test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
})

/** A new invite of a member named `name`, by the CLI: the id and the link. */
function invite(name: string): { id: string; link: string } {
    const data = process.env.FERROBASE_E2E_DATA
    if (data === undefined) throw new Error('FERROBASE_E2E_DATA is not set: run the tests with playwright.config.ts')
    const id = testId(name)
    const args = ['auth', 'create-user', '--data', data, '--json', '--email', `${name}@example.test`, '--role', 'member', '--id', id, '--name', name, '--invite']
    const answer = JSON.parse(execFileSync(binary, args, { encoding: 'utf8', env: { ...process.env, ...testHome() } })) as {
        ok: boolean
        result?: { invite?: { link?: string | null } }
    }
    const link = answer.result?.invite?.link
    if (!answer.ok || typeof link !== 'string') throw new Error(`ferrobase auth create-user --invite gave no link: ${JSON.stringify(answer)}`)
    return { id, link }
}

test('an invited person accepts and is signed in', async ({ browser }) => {
    // start-server.sh starts a new server with a new data directory for each run, so the name is free.
    const { link } = invite('invitee')
    expect(link).toMatch(new RegExp(`^http://127\\.0\\.0\\.1:${port}/invite#token=fb_invite_`))
    const page = await (await contexts.newContext(browser)).newPage()
    await page.goto(link)
    await expect(page.getByTestId('invite')).toBeVisible()
    // Review 23, item 4: the page takes the token out of the address bar at load and keeps it in memory only.
    await expect(page).toHaveURL(new RegExp(`^http://127\\.0\\.0\\.1:${port}/invite$`))
    await page.getByTestId('invite-name').fill('Invited Person')
    await page.getByTestId('invite-password').fill('an invited person password 1')
    await page.getByTestId('invite-submit').click()
    // Signed in: the notes page shows, and neither form.
    await expect(page.getByTestId('note-title-input')).toBeVisible()
    await expect(page.getByTestId('invite')).toHaveCount(0)
    await expect(page.getByTestId('sign-in')).toHaveCount(0)
    // A reload keeps the session (the refresh cookie).
    await page.reload()
    await expect(page.getByTestId('note-title-input')).toBeVisible()
})
