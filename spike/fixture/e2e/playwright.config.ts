import { defineConfig } from '@playwright/test'

export default defineConfig({ testDir: '.', testMatch: 'web.spec.ts', reporter: 'line' })
