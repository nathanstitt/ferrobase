import { testId } from '../test-id'
import { ann } from './example'
import { expect, test } from './fixture'

// `servers.start(options)`: one more server in a test, from the same build, with its own port and data; the fixture
// stops it at the end of the test. Here it has another seed environment (`dev`: thirteen notes), and a page signs in
// on it.
test('a second server in one test has its own data and its own seed environment', async ({ page, server, servers, signInPage }) => {
    const other = await servers.start({ env: 'dev' })
    expect(other.url).not.toBe(server.url)
    expect(server.seed?.env).toBe('test')
    expect(other.seed?.env).toBe('dev')

    const owner = (await other.signInAs(ann)).id
    await other.records.create('notes/notes', { id: testId('other-note'), title: 'Only on the second server', private: false, owner })
    expect(await server.records.get('notes/notes', testId('other-note'))).toBeNull()

    await signInPage(page, ann, { server: other })
    await page.goto(other.url)
    await expect(page.getByTestId('notes-count')).toHaveText('14')
})

test('the settings of servers.start add to the settings of the worker option', async ({ servers }) => {
    const other = await servers.start({ settings: { 'auth.urls.reset': '{origin}/reset#token={token}' } })
    const admin = await other.signIn({ role: 'admin' })
    const email = 'second@example.test'
    const invited = await admin.fetch('/api/auth/admin/users', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id: testId('second'), email, role: 'member', sendMail: true }),
    })
    expect(invited.status).toBe(200)
    // The invite template of the worker option is still set on this server.
    const [mail] = await other.mail({ to: email, kind: 'invite' })
    expect((mail?.link ?? '').startsWith(`${other.url}/invite#token=fb_invite_`)).toBe(true)

    // The added setting applies: the reset mail of a seeded user has the link of `auth.urls.reset` on this server.
    const requested = await fetch(`${other.url}/api/auth/password/reset/request`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ email: ann }),
    })
    expect(requested.status).toBe(202)
    await requested.body?.cancel()
    const resets = (await other.mail({ to: ann })).filter((sent) => sent.link?.includes('fb_reset_'))
    expect(resets).toHaveLength(1)
    expect((resets[0]?.link ?? '').startsWith(`${other.url}/reset#token=fb_reset_`)).toBe(true)
})
