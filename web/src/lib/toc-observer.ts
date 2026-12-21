/* Marks the table-of-contents link of the heading the reader is at. */

export function initTocObserver(articleSelector: string, tocSelector: string): void {
    const article = document.querySelector(articleSelector)
    if (!article) return
    const headings = article.querySelectorAll<HTMLElement>('h2, h3')
    if (headings.length === 0) return

    const tocLinks = document.querySelectorAll<HTMLAnchorElement>(`${tocSelector} a`)
    const linkBySlug = new Map<string, HTMLAnchorElement>()
    for (const link of tocLinks) {
        const href = link.getAttribute('href') ?? ''
        if (href.startsWith('#')) linkBySlug.set(href.slice(1), link)
    }

    let active: HTMLAnchorElement | null = null

    const observer = new IntersectionObserver(
        (entries) => {
            for (const entry of entries) {
                if (!entry.isIntersecting) continue
                const id = (entry.target as HTMLElement).id
                const link = linkBySlug.get(id)
                if (!link) continue
                if (active) active.classList.remove('active')
                link.classList.add('active')
                active = link
            }
        },
        { rootMargin: '-80px 0px -70% 0px' }
    )

    for (const h of headings) observer.observe(h)
}
