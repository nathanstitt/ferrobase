import { testId } from '../test-id'
import { expect, test, useServerClock } from './fixture'

// The mail link of an invite: an admin invites with `sendMail`, the server captures the mail (it sends none), and the
// link of the mail opens the example's invite page on the server's own origin (`{origin}` of the worker option). The
// read of the mail settles the mail queue of auth first, so the test does not poll.
test('the link of an invite mail opens the invite page, and the person is signed in', async ({ page, server }) => {
    const admin = await server.signIn({ role: 'admin' })
    const email = 'invitee@example.test'
    const invited = await admin.fetch('/api/auth/admin/users', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id: testId('invitee'), email, role: 'member', sendMail: true }),
    })
    expect(invited.status).toBe(200)
    const mails = await server.mail({ to: email, kind: 'invite' })
    expect(mails).toHaveLength(1)
    const link = mails[0]?.link ?? ''
    expect(link.startsWith(`${server.url}/invite#token=fb_invite_`)).toBe(true)

    await useServerClock(page, server)
    await page.goto(link)
    await expect(page.getByTestId('invite')).toBeVisible()
    await page.getByTestId('invite-name').fill('Invited Person')
    await page.getByTestId('invite-password').fill('an invited person password 1')
    await page.getByTestId('invite-submit').click()
    await expect(page.getByTestId('note-title-input')).toBeVisible()
    await expect(page.getByTestId('invite')).toHaveCount(0)
})
