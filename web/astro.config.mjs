import { readFileSync } from 'node:fs'
import { defineConfig } from 'astro/config'

const theme = JSON.parse(readFileSync(new URL('./src/shiki-theme.json', import.meta.url), 'utf-8'))

export default defineConfig({
    site: 'https://ferrobase.org',
    compressHTML: true,
    markdown: { shikiConfig: { theme } },
})
