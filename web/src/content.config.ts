import { pathToFileURL } from 'node:url'
import { defineCollection } from 'astro:content'
import type { Loader } from 'astro/loaders'
import { z } from 'astro/zod'
import { CLIENT_README, loadPages, README } from './lib/docs-source'

// The docs have no files of their own: the pages are the sections of README.md, which the tests of the repository read.
const readme: Loader = {
    name: 'ferrobase-readme',
    async load({ store, parseData, renderMarkdown, watcher }) {
        async function fill() {
            const pages = loadPages()
            store.clear()
            for (const page of pages) {
                const data = await parseData({ id: page.slug, data: { title: page.title } })
                const rendered = await renderMarkdown(page.body, { fileURL: pathToFileURL(README) })
                store.set({ id: page.slug, data, body: page.body, rendered })
            }
        }
        await fill()
        watcher?.add([README, CLIENT_README])
        watcher?.on('change', path => {
            if (path === README || path === CLIENT_README) void fill()
        })
    },
}

export const collections = {
    docs: defineCollection({
        loader: readme,
        schema: z.object({ title: z.string() }),
    }),
}
