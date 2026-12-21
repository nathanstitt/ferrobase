import type { APIRoute } from 'astro'
import { docsNav } from '../lib/nav'

export const GET: APIRoute = ({ site }) => {
    const lines = [
        '# Ferrobase',
        '',
        '> A server framework for apps that run on web and native from one codebase, in one Rust binary. Each entry links to the Markdown source of a page.',
        '',
        `All pages in one file: ${new URL('/llms-full.txt', site)}`,
    ]
    for (const section of docsNav) {
        lines.push('', `## ${section.heading}`, '')
        for (const page of section.pages) {
            lines.push(`- [${page.label}](${new URL(`/docs/${page.slug}.md`, site)}): ${page.description}`)
        }
    }
    return new Response(`${lines.join('\n')}\n`, { headers: { 'Content-Type': 'text/plain; charset=utf-8' } })
}
