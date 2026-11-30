// Dev mode check. Run from spike/fixture with `spike-build dev` on DEV_URL:
//   DEV_URL=http://localhost:4175 pnpm exec playwright test -c e2e/playwright.dev.config.ts
import fs from 'node:fs'
import { expect, test } from '@playwright/test'

const devUrl = process.env.DEV_URL ?? 'http://localhost:4175'
const labelFile = 'lib/build-label.ts'
const original = fs.readFileSync(labelFile, 'utf8')

test.afterEach(() => fs.writeFileSync(labelFile, original))

test('a source change reaches the open page with no manual reload', async ({ page }) => {
    await page.goto(devUrl)
    await expect(page.getByTestId('build-label')).toHaveText('build:v1')
    const times: number[] = []
    for (const label of ['dev-a', 'dev-b', 'dev-c']) {
        const started = Date.now()
        fs.writeFileSync(labelFile, `export const buildLabel = '${label}'\n`)
        await expect(page.getByTestId('build-label')).toHaveText(`build:${label}`, { timeout: 10_000 })
        times.push(Date.now() - started)
    }
    console.log(`save to new text, ms: ${times.join(', ')}`)
})
