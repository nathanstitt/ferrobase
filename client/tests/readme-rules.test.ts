import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { describe, expect, it } from 'vitest'

// The TypeScript examples of the README's "Rules" section must compile and must pass the builder.
// Each fenced `ts` block of the section has the marker line before it. The test writes each block to
// its own module in a temporary directory, with the builder's imports before it and, when the block
// has no `defineSchema`, a `defineSchema` of its collections after it; then it type-checks the modules
// with the client's TypeScript and imports each one, so that `defineSchema` runs its checks.

const client = resolve(import.meta.dirname, '..')
const readme = readFileSync(join(client, '..', 'README.md'), 'utf8')
const MARKER = '<!-- test: readme-rules -->'
const BUILDER = join(client, 'src', 'schema.ts')
const IMPORTS = `import { and, bool, collection, defineSchema, enumOf, eq, exists, ferrobaseTables, inList, int, isNull, ne, not, or, relation, text, user, type RuleExpr } from '${BUILDER}'`

/** The text of the README's "Rules" section, up to the next section of the same level. */
function rulesSection(): string {
    const start = readme.indexOf('\n## Rules\n')
    if (start === -1) {
        throw new Error('README.md has no "## Rules" section')
    }
    const end = readme.indexOf('\n## ', start + 1)
    return readme.slice(start, end === -1 ? undefined : end)
}

/** Each fenced `ts` block of the section, with whether the marker line comes right before it. */
function blocks(section: string): { code: string; marked: boolean }[] {
    const found: { code: string; marked: boolean }[] = []
    const fence = /^```ts\n([\s\S]*?)^```$/gm
    for (const match of section.matchAll(fence)) {
        const before = section.slice(0, match.index).trimEnd()
        found.push({ code: match[1] ?? '', marked: before.endsWith(MARKER) })
    }
    return found
}

/** The block as a module: the imports, the block, and a `defineSchema` of its collections when it has none. */
function moduleOf(code: string): string {
    const names = [...code.matchAll(/^const (\w+) = collection\(/gm)].map((match) => match[1])
    const schema = code.includes('defineSchema(') ? '' : `\nexport default defineSchema({ ${names.join(', ')} })\n`
    return `${IMPORTS}\n\n${code}${schema}`
}

describe('the README rule examples', () => {
    const section = rulesSection()
    const found = blocks(section)

    it('mark each TypeScript block of the "Rules" section', () => {
        expect(found.length).toBeGreaterThan(0)
        expect(found.filter((block) => !block.marked).map((block) => block.code)).toEqual([])
    })

    it('show the four rewritten rules of "Rules and null" in a marked block', () => {
        const rewritten = [
            'or(isNull(row.owner), ne(row.owner, user.id))',
            'or(isNull(row.locked), eq(row.locked, false))',
            "or(isNull(row.state), not(inList(row.state, ['done'])))",
            'or(eq(row.a, row.b), and(isNull(row.a), isNull(row.b)))',
        ]
        const marked = found.filter((block) => block.marked).map((block) => block.code)
        for (const rule of rewritten) {
            expect(marked.some((code) => code.includes(rule)), rule).toBe(true)
        }
    })

    it('type-check with the client\'s TypeScript and pass the builder at run time', async () => {
        const dir = mkdtempSync(join(tmpdir(), 'ferrobase-readme-rules-'))
        try {
            const files = found.map((block, index) => {
                const file = join(dir, `block${index}.ts`)
                writeFileSync(file, moduleOf(block.code))
                return file
            })
            const config = {
                extends: join(client, 'tsconfig.json'),
                compilerOptions: { types: [] },
                include: files,
            }
            writeFileSync(join(dir, 'tsconfig.json'), JSON.stringify(config))
            let output = ''
            try {
                execFileSync(join(client, 'node_modules', '.bin', 'tsc'), ['-p', join(dir, 'tsconfig.json')], { encoding: 'utf8' })
            } catch (failure) {
                const { stdout } = failure as { stdout?: string }
                output = stdout ?? String(failure)
            }
            expect(output).toBe('')
            for (const file of files) {
                const loaded = (await import(pathToFileURL(file).href)) as { default?: { compiled?: unknown } }
                expect(loaded.default?.compiled, file).toBeDefined()
            }
        } finally {
            rmSync(dir, { recursive: true, force: true })
        }
    })
})
