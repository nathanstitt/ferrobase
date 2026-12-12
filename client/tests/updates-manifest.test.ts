// The manifest that the server writes (crates/ferrobase-build/tests/fixture-ota/manifest.expected.json, the bytes of
// `update_manifest_json`) must pass One's own parser of an update manifest, which the launcher's JavaScript side
// runs on each manifest that it gets (spec docs/specs/2026-12-07-build-5c-ota-design.md, section 17, test 2).

import { existsSync, readFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { expect, it } from 'vitest'

const repo = resolve(import.meta.dirname, '../..')
const validate = join(repo, 'example/node_modules/one/src/platform/updates/validate.ts')
const expected = join(repo, 'crates/ferrobase-build/tests/fixture-ota/manifest.expected.json')

interface OneValidate {
    parseUpdateManifest: (json: string) => { id: string; assets: unknown[] }
}

it('ones_parser_accepts_the_manifest_of_the_server', async () => {
    if (!existsSync(validate)) {
        throw new Error('example/node_modules has no One: run pnpm install --frozen-lockfile in example/')
    }
    const { parseUpdateManifest }: OneValidate = await import(pathToFileURL(validate).href)
    const text = readFileSync(expected, 'utf8')
    const manifest = parseUpdateManifest(text)
    expect(manifest.id).toBe(JSON.parse(text).id)
    expect(manifest.assets).toHaveLength(2)
})
