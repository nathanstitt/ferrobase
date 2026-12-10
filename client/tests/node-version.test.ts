import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { expect, it } from 'vitest'
import { nodeVersionProblem } from './node-version.ts'

it('Node 25 or later is accepted, and an older Node gets one clear message', () => {
    expect(nodeVersionProblem('25.0.0')).toBeNull()
    expect(nodeVersionProblem('26.14.0')).toBeNull()
    expect(nodeVersionProblem('24.11.1')).toBe('the client needs Node 25 or later; this is Node 24.11.1')
    expect(nodeVersionProblem('22.24.0')).toBe('the client needs Node 25 or later; this is Node 22.24.0')
})

it('the package declares Node 25 or later in engines', () => {
    const manifest: unknown = JSON.parse(readFileSync(join(import.meta.dirname, '..', 'package.json'), 'utf8'))
    expect(manifest).toMatchObject({ engines: { node: '>=25' } })
})
