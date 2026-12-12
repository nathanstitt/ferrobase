import { defineConfig } from '@playwright/test'
import base from './playwright.config'

// The browser tests of the example app, run again on the `--prebuilt` path: `start-server.sh` builds with
// `ferrobase build` and serves with `ferrobase serve --prebuilt` (design 5a, section 9).
export default defineConfig({
    ...base,
    testMatch: 'notes.spec.ts',
    // dev.spec.ts starts its own dev servers; the prebuilt path has no part in it.
    testIgnore: ['dev.spec.ts'],
    reporter: [['line'], ['junit', { outputFile: '.results/results-prebuilt.xml' }]],
    webServer: { ...base.webServer!, env: { FERROBASE_E2E_PREBUILT: '1' } },
})
