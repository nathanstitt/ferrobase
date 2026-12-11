import { chmodSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, expect, it } from 'vitest'
import { makeCopy } from './global-setup.ts'

const roots: string[] = []

afterEach(() => {
    for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true })
})

/** A directory of its own, and in it a stand-in for the binary that fails for the command `failing`. */
function standIn(failing: string): { root: string; ferrobase: string } {
    const root = mkdtempSync(join(tmpdir(), 'ferrobase-setup-test-'))
    roots.push(root)
    const ferrobase = join(root, 'ferrobase')
    writeFileSync(ferrobase, `#!/bin/sh\nif [ "$1" = "${failing}" ]; then echo "${failing} failed" >&2; exit 1; fi\nexit 0\n`)
    chmodSync(ferrobase, 0o755)
    return { root, ferrobase }
}

it.each(['migrate', 'build'])('a failed `ferrobase %s` removes the copy', (failing) => {
    const { root, ferrobase } = standIn(failing)
    expect(() => makeCopy(ferrobase, root)).toThrow()
    expect(readdirSync(root)).toEqual(['ferrobase'])
})
