// The module graph of `@ferrobase/client/yjs` (ruling 77: no React; the hook is in `./yjs/react`), and the waiters of
// offline creation.

import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { createInsertWaiters } from '../src/yjs-inserts.ts'

const root = new URL('../', import.meta.url)
const manifest = JSON.parse(readFileSync(new URL('package.json', root), 'utf8')) as {
    exports: Record<string, unknown>
    imports: Record<string, Record<string, string>>
}

// Each import and re-export that stays at run time; a `type` one is erased.
const SPECIFIER = /^\s*(?:import|export)\s+(?!type\s)(?:[^'"]*?\sfrom\s+)?['"]([^'"]+)['"]|\bimport\(\s*['"]([^'"]+)['"]/gm

/** The packages that the module of `entry` loads, through each module of the client that it imports. */
function packagesOf(entry: string): Set<string> {
    const packages = new Set<string>()
    const seen = new Set<string>()
    const waiting = [new URL(entry, root)]
    for (let file = waiting.pop(); file !== undefined; file = waiting.pop()) {
        if (seen.has(file.href)) continue
        seen.add(file.href)
        for (const match of readFileSync(file, 'utf8').matchAll(SPECIFIER)) {
            const specifier = match[1] ?? match[2] ?? ''
            if (specifier.startsWith('.')) waiting.push(new URL(specifier, file))
            else if (specifier.startsWith('#')) waiting.push(...Object.values(manifest.imports[specifier] ?? {}).map((path) => new URL(path, root)))
            else packages.add(specifier)
        }
    }
    return packages
}

const reactOf = (packages: Set<string>) => [...packages].filter((name) => /^react($|\/|-)/.test(name))

describe('the entries of the Yjs client', () => {
    it('yjs_loads_no_react', () => {
        const packages = packagesOf('src/yjs/index.ts')
        expect(packages).toContain('yjs')
        expect(reactOf(packages)).toEqual([])
    })

    it('yjs_react_is_the_entry_of_the_hook', () => {
        expect(manifest.exports['./yjs/react']).toBe('./src/yjs/react.ts')
        expect(reactOf(packagesOf('src/yjs/react.ts'))).toContain('react')
    })
})

describe('the waiters of offline creation', () => {
    it('keeps_one_promise_for_each_document', async () => {
        let blocked = true
        const waiters = createInsertWaiters(() => blocked)
        const first = waiters.wait('a')
        expect(waiters.wait('a')).toBe(first)
        expect(waiters.wait('b')).not.toBe(first)
        blocked = false
        waiters.notify()
        await first
        expect(waiters.wait('a')).toBeNull()
        blocked = true
        expect(waiters.wait('a')).not.toBe(first)
    })
})
