import { ann } from '../example'
import { expect, test } from '../fixture'

// The probe of the project `trace-check` (Task 6 fix round 1): a spec that fails, as a real spec fails, after signInPage
// signed its page in and the app synced. `test.fail()` keeps the run green, and the project records a trace of each
// test (`trace: 'on'`, the recorder of `retain-on-failure`), so the trace of this failing spec stays for the check. It
// also goes through `newContext()`, `servers.start()` and `server.clock.advance()` (each one a call with the control
// token, or a context that the fixture makes), so that the check guards those paths too.
test('a failing spec after signInPage (the trace probe)', async ({ page, server, servers, newContext, signInPage }) => {
    test.fail()
    await server.clock.advance(1_000)
    await signInPage(page, ann)
    await page.goto('/')
    await expect(page.getByTestId('notes-count')).toHaveText('3')
    const other = await servers.start()
    await other.clock.advance(1_000)
    const second = await (await newContext()).newPage()
    await signInPage(second, ann, { server: other })
    await second.goto(other.url)
    await expect(second.getByTestId('notes-count')).toHaveText('3')
    expect(page.url(), 'the failure of the probe').toBe('no such url')
})
