import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { expect, it } from 'vitest'

const root = join(import.meta.dirname, '..')

/** Each source file of the client, with its path relative to the client. */
function sources(dir: string): string[] {
    return readdirSync(join(root, dir), { withFileTypes: true }).flatMap((entry) => {
        const path = join(dir, entry.name)
        if (entry.isDirectory()) {
            return sources(path)
        }
        return /\.(ts|tsx|js|mjs)$/.test(entry.name) ? [path] : []
    })
}

// Final review of 4e, M3: a peer that no client path imports makes each app install it for nothing.
it('the client declares react-dom as no peer, and no source file imports it', () => {
    const manifest = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8')) as {
        peerDependencies?: Record<string, string>
        peerDependenciesMeta?: Record<string, unknown>
    }
    expect(Object.keys(manifest.peerDependencies ?? {})).not.toContain('react-dom')
    expect(Object.keys(manifest.peerDependenciesMeta ?? {})).not.toContain('react-dom')
    const importers = sources('src').filter((path) => /['"]react-dom(\/[^'"]*)?['"]/.test(readFileSync(join(root, path), 'utf8')))
    expect(importers).toEqual([])
})
