import { type BrowserContext, expect, type Page, test as base } from '@playwright/test'
import { contextList } from './contexts'
import { signIn, userNamed, type UserName } from './sign-in'

// The client parts of the example's package `notes` (plan 4e, Task 14): its route under the shell's nav bar, its
// settings screen, and its help topics in the shell's help hub. No file of the shell names the package: the shell reads
// `ferrobase:packages`. start-server.sh gives the server `pkg.notes.host` (the help token `{{notes-host}}`) and
// `pkg.notes.hideTips` (the condition of the topic `Tips`).

interface Opened {
    page: Page
    errors: string[]
}

// As in notes.spec.ts: each test collects the page errors and console errors of the pages it opens, and the fixture
// asserts that the list is empty when the test ends, after it closed their contexts.
const test = base.extend<{ open: (user: UserName) => Promise<Page> }>({
    open: async ({ browser }, use, testInfo) => {
        const contexts = contextList()
        const opened: Opened[] = []
        await use(async (user) => {
            const result = await openPage(await contexts.newContext(browser), user)
            opened.push(result)
            return result.page
        })
        await contexts.closeAll(testInfo)
        for (const { errors } of opened) expect(errors).toEqual([])
    },
})

const openPage = async (context: BrowserContext, user: UserName): Promise<Opened> => {
    const page = await context.newPage()
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
        else if (message.text().includes('[TanStack DB]')) errors.push(message.text())
    })
    await signIn(page, user)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    return { page, errors }
}

const add = async (page: Page, title: string) => {
    await page.getByTestId('note-title-input').fill(title)
    await page.getByTestId('note-add').click()
    await expect(page.locator('[data-testid^="note-row-"]', { hasText: title })).toBeVisible()
}

test('the package nav opens the mounted route with data', async ({ open }) => {
    const page = await open('alice')
    const title = 'Packages nav note'
    await add(page, title)

    await expect(page.getByTestId('nav-notes')).toBeVisible()
    await expect(page.getByTestId('nav-settings')).toHaveAttribute('href', '/settings')
    await expect(page.getByTestId('nav-help')).toHaveAttribute('href', '/help')
    await page.getByTestId('nav-notes').click()
    await expect(page.getByTestId('notes-about')).toContainText('About the notes package')
    await expect(page).toHaveURL(/\/notes\/about$/)
    // The route shows inside the shell: the nav bar stays.
    await expect(page.getByTestId('nav-notes')).toBeVisible()
    await expect(page.getByTestId('notes-about-titles')).toContainText(title)

    await page.goto('/notes/about')
    await expect(page.getByTestId('notes-about')).toContainText('About the notes package')
    await expect(page.getByTestId('nav-notes')).toBeVisible()
    await expect(page.getByTestId('notes-about-titles')).toContainText(title)
})

test('a settings screen opens from the settings list', async ({ open }) => {
    const page = await open('alice')
    await page.goto('/settings')
    await expect(page.getByTestId('settings-package-notes')).toContainText('Notes')
    const general = page.getByTestId('settings-link-notes-general')
    await expect(general).toHaveText('General')
    await general.click()
    await expect(page.getByTestId('notes-settings-general')).toBeVisible()
    await expect(page).toHaveURL(/\/settings\/notes\/general$/)
    await expect(page.getByTestId('notes-settings-user')).toHaveText(userNamed('alice').id)

    await page.goto('/settings/notes/none')
    await expect(page.getByTestId('settings-missing')).toBeVisible()
})

// The slot `notes.cards` (spec 14.5): drive gives one card, a lazy import that the page loads in the browser.
test('the cards page shows the card of drive', async ({ open }) => {
    const page = await open('alice')
    await page.goto('/notes/cards')
    const card = page.getByTestId('notes-card-drive-0')
    await expect(card).toContainText('Drive')
    await expect(card).toContainText('Folders and files, also served over WebDAV')
    await expect(page.locator('[data-testid^="notes-card-"]')).toHaveCount(1)
})

test('the help hub shows a topic', async ({ open }) => {
    const page = await open('alice')
    await page.goto('/help')
    const topics = page.locator('[data-testid^="help-topic-"]')
    await expect(page.getByTestId('help-topic-notes:getting-started')).toContainText('Getting started')
    await expect(page.getByTestId('help-topic-notes:sharing')).toContainText('Sharing')

    await page.getByTestId('help-search').fill('shar')
    await expect(topics.first()).toContainText('Sharing')
    await expect(page.getByTestId('help-topic-notes:getting-started')).toHaveCount(0)
    await page.getByTestId('help-search').fill('')

    await page.getByTestId('help-topic-notes:getting-started').click()
    const body = page.getByTestId('help-body')
    await expect(body).toContainText(new URL(page.url()).host)
    await expect(body).not.toContainText('{{server-host}}')
    const apple = await page.evaluate(() => /Mac|iPhone|iPad|iPod/.test(navigator.userAgent))
    if (apple) {
        await expect(body).toContainText('Press ⌘S to save.')
    } else {
        await expect(body).toContainText('Press Ctrl+S to save.')
        await expect(body).not.toContainText('⌘')
    }

    const image = page.getByTestId('help-image-0').locator('img')
    await expect(image).toHaveAttribute('src', /\/assets\/note-[^/]+\.png$/)
    await expect(image).toHaveJSProperty('complete', true)
    expect(await image.evaluate((element: HTMLImageElement) => element.naturalWidth)).toBeGreaterThan(0)

    // The body links the topic `sharing` two times: each link shows, and the second one opens the topic.
    const links = page.getByTestId('help-link-notes:sharing')
    await expect(links).toHaveCount(2)
    await expect(links.nth(0)).toHaveText('Sharing')
    await expect(links.nth(1)).toHaveText('Sharing')
    await links.nth(1).click()
    await expect(page.getByTestId('help-title')).toHaveText('Sharing')
    await expect(page).toHaveURL(/\/help\/notes\/sharing$/)
    await expect(page.getByTestId('help-body')).toContainText('notes.e2e.test')
    await expect(page.getByTestId('help-body')).not.toContainText('{{notes-host}}')
})

test('a hidden topic is not listed', async ({ open }) => {
    const page = await open('alice')
    await page.goto('/help')
    // The list shows only after the server's help values came, so the shown list is the one with the conditions.
    await expect(page.getByTestId('help-topic-notes:getting-started')).toBeVisible()
    await expect(page.getByTestId('help-topic-notes:tips')).toHaveCount(0)

    // A link opens a hidden topic (ruling 29).
    await page.goto('/help/notes/tips')
    await expect(page.getByTestId('help-title')).toHaveText('Tips')
    await expect(page.getByTestId('help-body')).toBeVisible()
})
