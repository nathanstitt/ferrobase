import type { APIRoute } from 'astro'
import { getCollection } from 'astro:content'
import { docsOrder } from '../lib/nav'

export const GET: APIRoute = async () => {
    const docs = new Map((await getCollection('docs')).map(entry => [entry.id, entry]))
    const pages = docsOrder.map(page => `# ${docs.get(page.slug)?.data.title}\n\n${docs.get(page.slug)?.body}\n`)
    return new Response(pages.join('\n'), { headers: { 'Content-Type': 'text/plain; charset=utf-8' } })
}
