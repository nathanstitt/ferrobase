// Run from spike/fixture: BASE_URL=http://localhost:4173 pnpm exec playwright test -c e2e
import { expect, test } from '@playwright/test'

const baseUrl = process.env.BASE_URL ?? 'http://localhost:4173'

test('fixture works', async ({ page }) => {
    const errors: string[] = []
    page.on('pageerror', (e) => errors.push(e.message))
    await page.goto(baseUrl)
    await expect(page.getByTestId('home-title')).toHaveText('Ferrobase spike')
    await expect(page.getByTestId('platform-name')).toHaveText('web')
    await expect(page.getByTestId('cjs-result')).toHaveText('Lodash')
    await expect(page.getByTestId('home-image')).toBeVisible()
    // the hidden <img> of react-native-web proves that the asset URL loads
    await expect(page.getByTestId('home-image').locator('img')).toHaveJSProperty('naturalWidth', 64)
    await page.getByTestId('load-button').click()
    await expect(page.getByTestId('lazy-result')).toHaveText('fixture:ab1A')
    await page.getByTestId('go-second').click()
    await expect(page.getByTestId('second-box')).toBeVisible()
    expect(errors).toEqual([])
})

test('tailwind styles apply', async ({ page }) => {
    await page.goto(baseUrl)
    await page.getByTestId('go-styled').click()
    const box = page.getByTestId('styled-box')
    await expect(box).toHaveCSS('width', '96px')
    await expect(box).toHaveCSS('border-radius', '12px')
    await expect(box).toHaveCSS('background-color', /lab\(55\.48|oklch\(0\.63|rgb\(251, 44, 54\)/)
    await expect(page.getByTestId('styled-text')).toHaveCSS('font-weight', '700')
})
