import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import GithubSlugger, { slug as slugify } from 'github-slugger'
import { CLIENT_README_SLUG, docsOrder } from './nav'
import { REPO } from './site'

export interface SourcePage {
    slug: string
    title: string
    body: string
}

// Astro runs in web/; the repository is its parent.
const root = join(process.cwd(), '..')
export const README = join(root, 'README.md')
export const CLIENT_README = join(root, 'client/README.md')

interface Section {
    slug: string
    title: string
    lines: string[]
}

/** Calls `change` for each line outside the fenced code blocks. */
function mapProse(lines: string[], change: (line: string) => string): string[] {
    let fence: string | null = null
    return lines.map(line => {
        const mark = /^\s*(`{3,}|~{3,})/.exec(line)?.[1]
        if (fence !== null) {
            if (mark?.startsWith(fence)) fence = null
            return line
        }
        if (mark) {
            fence = mark
            return line
        }
        return change(line)
    })
}

function readSections(): Section[] {
    const sections: Section[] = []
    const lines = readFileSync(README, 'utf8').split('\n')
    const starts = new Set<number>()
    let index = 0
    // mapProse gives no line number, so mark the headings first: a `## ` in a code block is no heading.
    const marked = mapProse(lines, line => (line.startsWith('## ') ? `\0${line}` : line))
    for (const line of marked) {
        if (line.startsWith('\0')) starts.add(index)
        index += 1
    }
    lines.forEach((line, at) => {
        if (starts.has(at)) {
            const title = line.slice(3).trim()
            sections.push({ slug: slugify(title.replaceAll('`', '')), title, lines: [] })
        } else {
            sections.at(-1)?.lines.push(line)
        }
    })
    for (const section of sections) {
        // The title of the page is its h1, so each heading below it goes up one level.
        section.lines = mapProse(section.lines, line => (/^#{3,6} /.test(line) ? line.slice(1) : line))
    }
    const client = readFileSync(CLIENT_README, 'utf8').split('\n')
    sections.push({
        slug: CLIENT_README_SLUG,
        title: client[0].replace(/^# /, ''),
        lines: client.slice(1),
    })
    return sections
}

/** The address of each heading: `null` for a text that more than one page has as a subheading. */
function headingTargets(sections: Section[]) {
    const all = new Map<string, string | null>()
    const byPage = new Map<string, Map<string, string>>()
    for (const section of sections) {
        const own = new Map<string, string>()
        const slugger = new GithubSlugger()
        mapProse(section.lines, line => {
            const text = /^#{2,6} (.+)$/.exec(line)?.[1].trim()
            if (text) {
                const href = `/docs/${section.slug}/#${slugger.slug(text.replaceAll('`', ''))}`
                if (!own.has(text)) own.set(text, href)
                all.set(text, all.has(text) ? null : href)
            }
            return line
        })
        byPage.set(section.slug, own)
    }
    // A page title wins over a subheading with the same text.
    for (const section of sections) all.set(section.title, `/docs/${section.slug}/`)
    return (page: string, text: string) => byPage.get(page)?.get(text) ?? all.get(text) ?? null
}

export function loadPages(): SourcePage[] {
    const sections = readSections()
    const slugs = sections.map(section => section.slug)
    const listed = docsOrder.map(page => page.slug)
    const missing = slugs.filter(slug => !listed.includes(slug))
    const unknown = listed.filter(slug => !slugs.includes(slug))
    if (missing.length > 0 || unknown.length > 0) {
        throw new Error(
            `web/src/lib/nav.ts does not match the sections of README.md. Not in the nav: ${missing.join(', ') || 'none'}. In the nav with no section: ${unknown.join(', ') || 'none'}.`,
        )
    }

    const target = headingTargets(sections)
    return sections.map(section => {
        const lines = mapProse(section.lines, line => {
            if (line.startsWith('<!--')) return ''
            return line
                .replace(/\]\((?!https?:|#|\/|help:)([^)\s]+)\)/g, `](${REPO}/blob/main/$1)`)
                .replace(/\b([Ss]ee (?:also )?)"([^"\n]+)"/g, (whole, see, text) => {
                    const href = target(section.slug, text)
                    return href ? `${see}[${text}](${href})` : whole
                })
        })
        return {
            slug: section.slug,
            title: section.title.replaceAll('`', ''),
            body: lines.join('\n').trim(),
        }
    })
}
