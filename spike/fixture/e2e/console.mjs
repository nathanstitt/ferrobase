// Debug tool: prints console messages and page errors for a URL. Usage: node e2e/console.mjs <url>
import { chromium } from '@playwright/test'

const browser = await chromium.launch()
const page = await browser.newPage()
page.on('console', (m) => console.log(`[${m.type()}]`, m.text().slice(0, 500)))
page.on('pageerror', (e) => console.log('[pageerror]', (e.stack ?? e.message).slice(0, 900)))
page.on('requestfailed', (r) => console.log('[requestfailed]', r.url()))
page.on('response', (r) => r.status() >= 400 && console.log('[http]', r.status(), r.url()))
await page.goto(process.argv[2])
await page.waitForTimeout(2000)
console.log('[body]', (await page.locator('body').innerHTML()).slice(0, 300))
await browser.close()
