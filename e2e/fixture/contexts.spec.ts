import { ann, bob } from './example'
import { addNote, expect, noteRow, test } from './fixture'

// `newContext()`: a new browser context on the server of the worker (its `baseURL`), closed at the end of the test.
test('two contexts: a note that B adds shows in A', async ({ newContext, signInPage }) => {
    const a = await (await newContext()).newPage()
    const b = await (await newContext()).newPage()
    await signInPage(a, ann)
    await signInPage(b, bob)
    await a.goto('/')
    await b.goto('/')
    await expect(a.getByTestId('notes-count')).toHaveText('3')
    await expect(b.getByTestId('notes-count')).toHaveText('3')
    await addNote(b, 'Written by Bob')
    await expect(noteRow(a, 'Written by Bob')).toBeVisible()
})

// `browserLog`: the console messages and the page errors of the default page and of the pages of `newContext()`.
test('browserLog has the console messages and page errors of the pages of the test', async ({ page, newContext, browserLog }) => {
    await page.goto('/')
    await page.evaluate(() => console.error('probe of the default page'))
    const other = await (await newContext()).newPage()
    await other.goto('/')
    await other.evaluate(() => console.warn('probe of a new context'))
    // An uncaught error of an event listener, not of a timer: the clock of a `newContext` context is at the server time
    // (`browserClock: 'server'`), and Playwright's fake clock reports an error of a timer as a console error instead.
    await other.evaluate(() => {
        window.addEventListener('probe', () => {
            throw new Error('page error probe')
        })
        window.dispatchEvent(new Event('probe'))
    })
    const texts = () => browserLog.entries.map((entry) => `${entry.type}: ${entry.text}`)
    await expect.poll(texts).toContain('error: probe of the default page')
    await expect.poll(texts).toContain('warning: probe of a new context')
    await expect.poll(texts).toContain('pageerror: page error probe')
    const errors = browserLog.errors().map((entry) => entry.text)
    expect(errors).toEqual(expect.arrayContaining(['probe of the default page', 'page error probe']))
    expect(browserLog.errors().map((entry) => entry.text)).not.toContain('probe of a new context')
})
