import { withFerrobase } from '@ferrobase/playwright'
import { test as base, expect, type Page } from '@playwright/test'

// The one line of a consumer: the fixtures of `@ferrobase/playwright` on the `test` of its own Playwright.
export const test = withFerrobase(base)
export { expect }

/** Adds a public note with the form of the notes page. */
export async function addNote(page: Page, title: string): Promise<void> {
    await page.getByTestId('note-title-input').fill(title)
    await page.getByTestId('note-add').click()
}

/** The row of the note with `title` on the notes page. */
export function noteRow(page: Page, title: string) {
    return page.locator('[data-testid^="note-row-"]', { hasText: title })
}

/** What one test of a worker leaves for a later test of the same worker (the reset specs): the URL of its server. */
export const marks = new Map<string, string>()
