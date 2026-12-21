// Writes the CSS that uniwind's own Vite plugin gives for crates/ferrobase-build/tests/fixture-uniwind,
// the reference of the uniwind adapter's check (`cargo test -p ferrobase-build --test integration tailwind::`).
//
// A developer tool: it needs Node and the fixture's node_modules (`pnpm install --frozen-lockfile` in the
// fixture), and no build or test runs it. Run it from anywhere after a change of the pinned uniwind or
// Tailwind version: `node tools/regenerate-uniwind-expected.mjs`. It writes two files beside the fixture:
//   web.css             a production `vite build` as an app gets it (minified, Vite's default CSS targets)
//   web.unminified.css  the same build with `build.cssMinify: false`
//   classes/<case>.css, classes/<case>.unminified.css (or classes/<case>.error)
//                       the same two builds of the fixture whose screen has only the classes of a case of
//                       classes/cases.json
// uniwind's plugin also rewrites `node_modules/uniwind/uniwind.css` in the fixture (its theme artifact);
// the check does not read that file, because the adapter makes the artifact itself.
import { cpSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync, mkdirSync } from 'node:fs'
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
// The class cases (`tests/tailwind.rs`, `uniwinds_web_visitor_gives_the_css_of_vite_for_theme_rules_with_unusual_numbers`):
// the fixture with a screen that uses only the case's classes. Each build is in a copy of the fixture with a copy of
// uniwind, because the plugin rewrites `uniwind.css` in its package. A case that Vite refuses writes `<case>.error`.
const cases = JSON.parse(readFileSync(join(expected, 'classes/cases.json'), 'utf8'))
for (const [name, classes] of Object.entries(cases)) {
    const work = mkdtempSync(join(tmpdir(), 'uniwind-case-'))
    cpSync(fixture, work, { recursive: true, filter: (path) => !path.startsWith(join(fixture, 'node_modules')) })
    mkdirSync(join(work, 'node_modules'))
    for (const entry of readdirSync(join(fixture, 'node_modules'))) {
        if (entry !== 'uniwind') symlinkSync(join(fixture, 'node_modules', entry), join(work, 'node_modules', entry))
    }
    const uniwindDir = join(fixture, 'node_modules/uniwind')
    cpSync(uniwindDir, join(work, 'node_modules/uniwind'), { recursive: true, filter: (path) => path !== join(uniwindDir, 'node_modules') })
    symlinkSync(join(uniwindDir, 'node_modules'), join(work, 'node_modules/uniwind/node_modules'))
    // The only screen is the case's (the test's `fixture_with_classes` makes the same app).
    for (const screen of readdirSync(join(work, 'app')).filter((file) => file !== '_layout.tsx')) rmSync(join(work, 'app', screen))
    writeFileSync(join(work, 'app/index.tsx'), `export const classes = '${classes}'\n`)
    process.chdir(work)
    const caseUniwind = (await import(pathToFileURL(join(work, 'node_modules/uniwind/dist/vite/index.mjs')).href)).uniwind
    for (const file of readdirSync(join(expected, 'classes')).filter((file) => file.startsWith(`${name}.`))) {
        rmSync(join(expected, 'classes', file))
    }
    try {
        for (const [suffix, cssMinify] of [['css', true], ['unminified.css', false]]) {
            const outDir = join(work, `out-${suffix}`)
            await build({
                root: work,
                configFile: false,
                logLevel: 'silent',
                plugins: [tailwindcss(), caseUniwind({ cssEntryFile: './global.css', extraThemes, dtsFile: join(work, 'uniwind-types.d.ts') })],
                build: { outDir, emptyOutDir: true, cssMinify },
            })
            const assets = join(outDir, 'assets')
            const css = readdirSync(assets).filter((file) => file.endsWith('.css'))
            if (css.length !== 1) throw new Error(`expected one CSS file, found ${css.join(', ')}`)
            writeFileSync(join(expected, 'classes', `${name}.${suffix}`), readFileSync(join(assets, css[0])))
        }
    } catch (error) {
        const message = /\[lightningcss\] ([^\n]*)/.exec(String(error?.message ?? error))
        if (!message) throw error
        writeFileSync(join(expected, 'classes', `${name}.error`), `${message[1]}\n`)
    }
    rmSync(work, { recursive: true, force: true })
}
writeFileSync(
    join(expected, 'versions.json'),
    `${JSON.stringify({ uniwind: version('uniwind'), tailwindcss: version('tailwindcss'), vite: version('vite'), lightningcss: version('lightningcss') }, null, 4)}\n`
)
console.log(`wrote ${expected}`)
