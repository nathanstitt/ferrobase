/* Client-side enhancements for docs pages. Loaded from Doc.astro. */

import { REPO } from './site'
import { initTocObserver } from './toc-observer'

function enhanceCodeBlocks(): void {
    const blocks = document.querySelectorAll<HTMLPreElement>('.docs-article pre.astro-code')
    for (const pre of blocks) {
        const code = pre.querySelector<HTMLElement>('code')
        if (!code) continue

        const lang = inferLanguage(pre)

        const chrome = document.createElement('div')
        chrome.className = 'docs-codeblock-chrome'
        if (lang) {
            const lp = document.createElement('span')
            lp.className = 'docs-codeblock-lang'
            lp.textContent = lang
            chrome.appendChild(lp)
        }
        const copyBtn = document.createElement('button')
        copyBtn.type = 'button'
        copyBtn.className = 'docs-codeblock-copy'
        copyBtn.setAttribute('aria-label', 'Copy code')
        copyBtn.textContent = 'copy'
        copyBtn.addEventListener('click', () => {
            const text = extractCopyText(code, lang)
            navigator.clipboard
                .writeText(text)
                .then(() => {
                    copyBtn.textContent = 'copied'
                    setTimeout(() => { copyBtn.textContent = 'copy' }, 1500)
                })
                .catch(() => {
                    copyBtn.textContent = 'failed'
                    setTimeout(() => { copyBtn.textContent = 'copy' }, 1500)
                })
        })
        chrome.appendChild(copyBtn)

        pre.prepend(chrome)
    }
}

function inferLanguage(pre: HTMLElement): string | null {
    const dataLang = pre.getAttribute('data-language')
    if (dataLang) return dataLang
    const match = /language-([\w-]+)/.exec(pre.className)
    return match ? match[1] : null
}

function extractCopyText(code: HTMLElement, lang: string | null): string {
    const raw = code.innerText
    const isShell = lang === 'sh' || lang === 'bash' || lang === 'console'
    // Only strip prompts when the block actually uses them (e.g. a console
    // transcript mixing `$ cmd` with its output). Plain command blocks have no
    // `$ ` prefix, so stripping would discard every line and copy nothing.
    if (isShell && raw.split('\n').some((l) => l.startsWith('$ '))) {
        return raw
            .split('\n')
            .filter((l) => l.startsWith('$ '))
            .map((l) => l.slice(2))
            .join('\n')
            .trim()
    }
    return raw
}

function initHeadingPermalinks(): void {
    const article = document.querySelector('.docs-article')
    if (!article) return
    const headings = article.querySelectorAll<HTMLElement>('h2, h3')

    for (const heading of headings) {
        if (!heading.id) continue
        heading.style.cursor = 'pointer'
        heading.addEventListener('click', (e) => {
            const rect = heading.getBoundingClientRect()
            if ((e as MouseEvent).clientX > rect.left) return
            const url = `${location.origin}${location.pathname}#${heading.id}`
            navigator.clipboard.writeText(url).then(() => flashHeading(heading))
        })
    }
}

function flashHeading(heading: HTMLElement): void {
    const original = heading.style.color
    heading.style.transition = 'color 0.15s'
    heading.style.color = 'var(--accent)'
    setTimeout(() => { heading.style.color = original }, 600)
}

function initSidebarDrawer(): void {
    const toggle = document.querySelector<HTMLButtonElement>('.docs-sidebar-toggle')
    const sidebar = document.querySelector<HTMLElement>('.docs-sidebar')
    if (!toggle || !sidebar) return

    const open = () => {
        sidebar.classList.add('open')
        toggle.setAttribute('aria-expanded', 'true')
        toggle.setAttribute('aria-label', 'Close documentation menu')
        const label = toggle.querySelector('span')
        if (label) label.textContent = 'Close menu'
    }
    const close = () => {
        sidebar.classList.remove('open')
        toggle.setAttribute('aria-expanded', 'false')
        toggle.setAttribute('aria-label', 'Open documentation menu')
        const label = toggle.querySelector('span')
        if (label) label.textContent = 'Menu'
    }

    toggle.addEventListener('click', () => {
        sidebar.classList.contains('open') ? close() : open()
    })

    sidebar.addEventListener('click', (e) => {
        const target = e.target as HTMLElement
        if (target.closest('a')) close()
    })

    document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && sidebar.classList.contains('open')) close()
    })
}

function initPalette(): void {
    const palette = document.querySelector<HTMLElement>('.docs-palette')
    if (!palette) return

    const input = palette.querySelector<HTMLInputElement>('.docs-palette-input')
    const scrim = palette.querySelector<HTMLElement>('[data-palette-close]')
    const hintButton = document.querySelector<HTMLButtonElement>('[data-palette-open]')

    if (hintButton) hintButton.classList.add('visible')

    const open = () => {
        palette.hidden = false
        setTimeout(() => input?.focus(), 0)
    }
    const close = () => {
        palette.hidden = true
        if (input) input.value = ''
    }

    document.addEventListener('keydown', (e) => {
        const mod = e.metaKey || e.ctrlKey
        if (mod && e.key.toLowerCase() === 'k') {
            e.preventDefault()
            palette.hidden ? open() : close()
            return
        }
        if (e.key === '/' && palette.hidden) {
            const tag = (e.target as HTMLElement)?.tagName
            if (tag === 'INPUT' || tag === 'TEXTAREA') return
            e.preventDefault()
            open()
            return
        }
        if (e.key === 'Escape' && !palette.hidden) {
            close()
        }
    })

    hintButton?.addEventListener('click', open)
    scrim?.addEventListener('click', close)
}

// Minimal shape of Pagefind's browser runtime search API — the bundle is
// loaded dynamically at runtime (import of /pagefind/pagefind.js) and ships
// no ambient types, so we declare only the surface this client uses.
interface PagefindResultData {
    url: string
    // Pagefind embeds <mark> highlight markup in the excerpt, so this field
    // is intentional HTML and is inserted (not escaped) into result markup.
    excerpt: string
    meta?: { title?: string }
}

interface PagefindSearchResult {
    data(): Promise<PagefindResultData>
}

interface PagefindSearchResponse {
    results?: PagefindSearchResult[]
}

interface Pagefind {
    init(): Promise<void>
    search(query: string): Promise<PagefindSearchResponse>
}

let pagefind: Pagefind | null = null

async function loadPagefind(): Promise<Pagefind | null> {
    if (pagefind) return pagefind
    try {
        const url = `${location.origin}/pagefind/pagefind.js`
        const mod: Pagefind = await import(/* @vite-ignore */ url)
        await mod.init()
        pagefind = mod
        return pagefind
    } catch (err) {
        console.warn('Pagefind not available (dev mode or index not built yet)', err)
        return null
    }
}

function initPaletteSearch(): void {
    const input = document.querySelector<HTMLInputElement>('.docs-palette-input')
    const results = document.querySelector<HTMLElement>('[data-palette-results]')
    if (!input || !results) return

    const suggestionsHTML = results.innerHTML

    let debounce: ReturnType<typeof setTimeout> | null = null
    input.addEventListener('input', () => {
        const query = input.value.trim()
        if (debounce) clearTimeout(debounce)
        debounce = setTimeout(() => runSearch(query, results, suggestionsHTML), 120)
    })
}

async function runSearch(query: string, container: HTMLElement, suggestionsHTML: string): Promise<void> {
    if (!query) {
        container.innerHTML = suggestionsHTML
        return
    }

    const pf = await loadPagefind()
    if (!pf) {
        container.innerHTML = `<p class="docs-palette-placeholder">Search index is built at deploy time. Run <code>pnpm run build</code> locally to test it.</p>`
        return
    }

    const search = await pf.search(query)
    if (!search.results || search.results.length === 0) {
        const q = encodeURIComponent(query)
        container.innerHTML = `
            <p class="docs-palette-empty">No results for "${escapeHtml(query)}".</p>
            <p class="docs-palette-empty"><a href="${REPO}/issues/new?title=Missing+docs:+${q}">File an issue</a></p>
        `
        return
    }

    const top = await Promise.all(search.results.slice(0, 10).map((r) => r.data()))
    container.innerHTML = top
        .map((r) => {
            const href = escapeHtml(r.url)
            const title = escapeHtml(r.meta?.title ?? r.url)
            // r.excerpt is Pagefind-generated HTML (contains <mark> highlights),
            // so it is inserted as markup rather than escaped.
            return `
            <a class="docs-palette-result" href="${href}">
                <span class="docs-palette-result-title">${title}</span>
                <span class="docs-palette-result-excerpt">${r.excerpt}</span>
            </a>
        `
        })
        .join('')
}

function escapeHtml(s: string): string {
    return s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]!))
}

function initAll(): void {
    initTocObserver('.docs-article', '.docs-toc')
    enhanceCodeBlocks()
    initHeadingPermalinks()
    initSidebarDrawer()
    initPalette()
    initPaletteSearch()
}

if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initAll)
} else {
    initAll()
}
