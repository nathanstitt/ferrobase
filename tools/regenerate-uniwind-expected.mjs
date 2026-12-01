// Writes the CSS that uniwind's own Vite plugin gives for crates/ferrobase-build/tests/fixture-uniwind,
// the reference of the uniwind adapter's check (`cargo test -p ferrobase-build --test tailwind`).
//
// A developer tool: it needs Node and the fixture's node_modules (`pnpm install --frozen-lockfile` in the
// fixture), and no build or test runs it. Run it from anywhere after a change of the pinned uniwind or
// Tailwind version: `node tools/regenerate-uniwind-expected.mjs`. It writes two files beside the fixture:
//   web.css             a production `vite build` as an app gets it (minified, Vite's default CSS targets)
//   web.unminified.css  the same build with `build.cssMinify: false`
// uniwind's plugin also rewrites `node_modules/uniwind/uniwind.css` in the fixture (its theme artifact);
// the check does not read that file, because the adapter makes the artifact itself.
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync, mkdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const repo = join(dirname(fileURLToPath(import.meta.url)), '..')
const fixture = join(repo, 'crates/ferrobase-build/tests/fixture-uniwind')
const expected = join(repo, 'crates/ferrobase-build/tests/fixture-uniwind-expected')
const load = (name, file) => import(pathToFileURL(join(fixture, 'node_modules', name, file)).href)

const { build } = await load('vite', 'dist/node/index.js')
const { default: tailwindcss } = await load('@tailwindcss/vite', 'dist/index.mjs')
const { uniwind } = await load('uniwind', 'dist/vite/index.mjs')
// The plugin's options, from the same place that Ferrobase reads them: the `uniwind` key of package.json.
const { extraThemes = [] } = JSON.parse(readFileSync(join(fixture, 'package.json'), 'utf8')).uniwind ?? {}
const version = (name) => JSON.parse(readFileSync(join(fixture, 'node_modules', name, 'package.json'), 'utf8')).version

// uniwind reads its CSS entry relative to the working directory.
process.chdir(fixture)
mkdirSync(expected, { recursive: true })
for (const [file, cssMinify] of [['web.css', true], ['web.unminified.css', false]]) {
    const outDir = mkdtempSync(join(tmpdir(), 'uniwind-expected-'))
    await build({
        root: fixture,
        configFile: false,
        logLevel: 'warn',
        plugins: [tailwindcss(), uniwind({ cssEntryFile: './global.css', extraThemes, dtsFile: join(outDir, 'uniwind-types.d.ts') })],
        build: { outDir, emptyOutDir: true, cssMinify },
    })
    const assets = join(outDir, 'assets')
    const css = readdirSync(assets).filter((name) => name.endsWith('.css'))
    if (css.length !== 1) throw new Error(`expected one CSS file, found ${css.join(', ')}`)
    writeFileSync(join(expected, file), readFileSync(join(assets, css[0])))
    rmSync(outDir, { recursive: true, force: true })
}
writeFileSync(
    join(expected, 'versions.json'),
    `${JSON.stringify({ uniwind: version('uniwind'), tailwindcss: version('tailwindcss'), vite: version('vite'), lightningcss: version('lightningcss') }, null, 4)}\n`
)
console.log(`wrote ${expected}`)
