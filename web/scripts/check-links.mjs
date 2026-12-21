// Each link to a page or a heading of the site must have a target in dist/. The docs come from README.md, so a
// renamed section there can break a link here.
import { existsSync, globSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

const pages = new Map(globSync('dist/**/*.html').map(file => [file, readFileSync(file, 'utf8')]))
const broken = []

for (const [file, html] of pages) {
    for (const [, href] of html.matchAll(/<a\b[^>]*?\shref="([^"]+)"/g)) {
        if (/^[a-z]+:/.test(href)) continue
        const [path, hash] = href.split('#')
        let target = file
        if (path.startsWith('/')) target = path.endsWith('/') ? join('dist', path, 'index.html') : join('dist', path)
        else if (path !== '') target = null
        const ok = target !== null && existsSync(target) && (!hash || pages.get(target)?.includes(`id="${hash}"`))
        if (!ok) broken.push(`${file}: ${href}`)
    }
}

if (broken.length > 0) {
    console.error(`Links with no target:\n${broken.join('\n')}`)
    process.exit(1)
}
console.log(`checked the links of ${pages.size} pages`)
