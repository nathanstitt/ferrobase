// Writes the reference of the npm form of the Lightning CSS AST (`cargo test -p ferrobase-build --test integration css_ast::`):
// the AST that uniwind's own `lightningcss` npm package gives the JS visitor of uniwind's native style compiler
// (`compileNativeCSS`, which calls `transform` with `filename: 'tailwind.css'` and a `StyleSheet` visitor).
//
// A developer tool: it needs Node, Cargo and the uniwind fixture's node_modules (`pnpm install --frozen-lockfile`
// in crates/ferrobase-build/tests/fixture-uniwind), and no build or test runs it. Run it from anywhere after a
// change of the pinned uniwind, Tailwind or Lightning CSS version: `node tools/regenerate-css-ast-expected.mjs`.
// It reads only the fixture install and these inputs, checked in beside its output (copies of the Q6 screen of
// spike 2, so that it does not read spike/):
//   global.css     the CSS entry of the Q6 screen (spike/fixture/global.css)
//   q6.tsx         the Q6 screen (spike/fixture/app/q6.tsx), for its class names
//   shapes.css     one rule for each shape that Lightning CSS 1.0.0-alpha.72 (npm 1.33.0) writes otherwise than
//                  1.30.1 and that the build converts (the differences of the two packages' `node/ast.d.ts`)
// It writes into crates/ferrobase-build/tests/fixture-css-ast:
//   classes.txt    the corpus's class names, one on each line: utility families over the scales of Tailwind's
//                  default theme (theme.css), arbitrary values, variants, and the class names of the Q6 screen
//   uniwind.css    what `@import 'uniwind'` gives the corpus: uniwind's packaged stylesheet with the theme
//                  variants of the Q6 screen's four themes, in the form of uniwind's `themes.ts`
//   corpus.css     the CSS that the `tailwind` crate compiles from global.css for classes.txt (written by the
//                  test `corpus_css_is_the_tailwind_crates_output`, which this tool runs with
//                  FERROBASE_WRITE_CSS_AST_CORPUS=1; without it the test checks the file)
//   expected.json  { "<case>": <AST> } for corpus.css, global.css and shapes.css, one rule on each line;
//                  `Infinity` is written `1e999` and NaN as the string "\u0000NaN" (the build's mark for it)
//   errors.json    stylesheets that the build refuses: each with the text that the build's error names and the
//                  npm package's error (uniwind's native processor, and so Metro, fails on them too)
//   skipped.json   rules of a kind that uniwind's native processor skips (@position-try), with the npm package's
//                  rule list; the build gives them without the content that its AST no longer holds as tokens
//   versions.json  the versions of the packages that made the files, and the SHA-256 of each input
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const repo = join(dirname(fileURLToPath(import.meta.url)), '..')
const fixture = join(repo, 'crates/ferrobase-build/tests/fixture-uniwind')
const uniwind = join(fixture, 'node_modules/uniwind')
const out = join(repo, 'crates/ferrobase-build/tests/fixture-css-ast')
const read = (path) => readFileSync(path, 'utf8')
const version = (dir) => JSON.parse(read(join(dir, 'package.json'))).version
mkdirSync(out, { recursive: true })

// uniwind's own `lightningcss` (the one that its native processor imports), not the app's.
const requireFromUniwind = createRequire(join(uniwind, 'package.json'))
// The package's `exports` hide its package.json: walk up from its main file.
let lightningcssDir = dirname(requireFromUniwind.resolve('lightningcss'))
while (!existsSync(join(lightningcssDir, 'package.json'))) lightningcssDir = dirname(lightningcssDir)
const { transform } = requireFromUniwind('lightningcss')
const pinned = JSON.parse(read(join(uniwind, 'package.json'))).dependencies.lightningcss
if (version(lightningcssDir) !== pinned) throw new Error(`uniwind pins lightningcss ${pinned}, found ${version(lightningcssDir)}`)

// The class names: every family over the scales of Tailwind's default theme.
const theme = read(join(fixture, 'node_modules/tailwindcss/theme.css'))
const keys = (prefix) => [...new Set([...theme.matchAll(new RegExp(`--${prefix}-([a-z0-9-]+?)(?:--|:)`, 'g'))].map((m) => m[1]))]
const colorNames = [...new Set(keys('color').map((k) => k.replace(/-\d+$/, '')))]
const shades = ['50', '100', '200', '300', '400', '500', '600', '700', '800', '900', '950']
const colors = colorNames.flatMap((name) => (name === 'black' || name === 'white' ? [name] : shades.map((s) => `${name}-${s}`)))
const spacing = ['0', 'px', '0.5', '1', '1.5', '2', '2.5', '3', '3.5', '4', '5', '6', '7', '8', '9', '10', '11', '12', '14', '16', '20', '24', '28', '32', '36', '40', '44', '48', '52', '56', '60', '64', '72', '80', '96']
const fractions = ['1/2', '1/3', '2/3', '1/4', '3/4', '1/5', 'full', 'auto']
const cross = (prefixes, values) => prefixes.flatMap((p) => values.map((v) => `${p}-${v}`))
const classes = [
    ...cross(['p', 'px', 'py', 'pt', 'pr', 'pb', 'pl', 'ps', 'pe', 'm', 'mx', 'my', 'mt', 'mr', 'mb', 'ml', 'ms', 'me', '-m', '-mt', 'gap', 'gap-x', 'gap-y'], spacing),
    ...cross(['w', 'h', 'size', 'min-w', 'min-h', 'max-h', 'inset', 'inset-x', 'top', 'right', 'bottom', 'left', '-top', 'translate-x', 'translate-y', 'space-x', 'space-y', 'basis'], [...spacing, ...fractions]),
    ...cross(['w', 'h'], ['screen', 'min', 'max', 'fit', 'dvh', 'svw']),
    ...cross(['max-w', 'w'], keys('container')),
    ...cross(['bg', 'text', 'border'], [...colors, 'transparent', 'current', 'inherit']),
    ...cross(['ring', 'outline', 'fill', 'stroke', 'decoration', 'accent', 'caret', 'shadow', 'divide', 'placeholder', 'border-t', 'border-b', 'from', 'via', 'to'], colors.filter((c) => /-(500|700)$/.test(c) || !c.includes('-'))),
    ...['bg-red-500/50', 'bg-blue-600/25', 'text-gray-900/75', 'border-black/10', 'bg-white/5', 'text-sky-400/[0.37]'],
    ...cross(['text'], keys('text').filter((k) => !k.includes('shadow'))),
    ...cross(['font'], [...keys('font-weight'), ...keys('font')]),
    ...cross(['tracking'], keys('tracking')),
    ...cross(['leading'], [...keys('leading'), 'none', '3', '4', '5', '6', '7', '8', '9', '10']),
    ...cross(['rounded', 'rounded-t', 'rounded-r', 'rounded-b', 'rounded-l', 'rounded-tl', 'rounded-br', 'rounded-s', 'rounded-e'], [...keys('radius'), 'none', 'full']),
    ...['rounded', 'shadow', 'blur', 'drop-shadow', 'border', 'ring', 'outline', 'transition', 'grow', 'shrink', 'truncate'],
    ...cross(['shadow'], [...keys('shadow'), 'none']),
    ...cross(['inset-shadow'], keys('inset-shadow')),
    ...cross(['drop-shadow'], keys('drop-shadow')),
    ...cross(['text-shadow'], keys('text-shadow')),
    ...cross(['blur', 'backdrop-blur'], keys('blur')),
    ...cross(['ease'], [...keys('ease'), 'linear']),
    ...cross(['animate'], [...keys('animate'), 'none']),
    ...cross(['perspective'], keys('perspective')),
    ...cross(['aspect'], [...keys('aspect'), 'square', 'auto', '4/3']),
    ...cross(['opacity'], ['0', '5', '10', '20', '25', '30', '40', '50', '60', '70', '75', '80', '90', '95', '100']),
    ...cross(['z'], ['0', '10', '20', '30', '40', '50', 'auto']),
    ...cross(['order'], ['1', '2', '3', 'first', 'last', 'none']),
    ...cross(['grid-cols', 'grid-rows', 'col-span', 'row-span', 'columns'], ['1', '2', '3', '4', '6', '12']),
    ...cross(['flex'], ['1', 'auto', 'initial', 'none', 'row', 'col', 'row-reverse', 'col-reverse', 'wrap', 'nowrap']),
    ...cross(['items', 'self'], ['start', 'end', 'center', 'baseline', 'stretch']),
    ...cross(['justify', 'content'], ['start', 'end', 'center', 'between', 'around', 'evenly']),
    ...cross(['border', 'border-x', 'border-t', 'divide-x', 'outline', 'ring', 'ring-offset'], ['0', '2', '4', '8']),
    ...cross(['border'], ['solid', 'dashed', 'dotted', 'double', 'none']),
    ...cross(['duration', 'delay'], ['75', '150', '300', '700', '1000']),
    ...cross(['scale', 'scale-x', 'rotate', '-rotate', 'skew-x'], ['0', '50', '90', '100', '110', '180']),
    ...cross(['overflow', 'overflow-x'], ['auto', 'hidden', 'visible', 'scroll']),
    ...cross(['object'], ['contain', 'cover', 'fill', 'center']),
    ...cross(['whitespace'], ['normal', 'nowrap', 'pre', 'pre-line']),
    ...cross(['text'], ['left', 'center', 'right', 'justify', 'ellipsis', 'clip', 'wrap', 'balance']),
    ...cross(['align'], ['top', 'middle', 'bottom', 'baseline']),
    ...cross(['cursor'], ['pointer', 'default', 'not-allowed']),
    ...cross(['origin'], ['center', 'top', 'top-left']),
    ...cross(['line-clamp'], ['1', '2', '3', 'none']),
    ...['block', 'inline', 'inline-block', 'flex', 'inline-flex', 'grid', 'hidden', 'contents', 'static', 'relative', 'absolute', 'fixed', 'sticky'],
    ...['italic', 'not-italic', 'underline', 'line-through', 'no-underline', 'uppercase', 'lowercase', 'capitalize', 'antialiased', 'tabular-nums', 'sr-only', 'container', 'select-none', 'pointer-events-none', 'visible', 'invisible', 'isolate', 'box-border'],
    ...['border-continuous', 'border-circular', 'h-screen-safe', 'm-safe', 'p-safe', 'pt-safe', 'm-safe-or-4', 'pb-safe-offset-2'],
    // Arbitrary values and properties.
    ...['w-[13px]', 'h-[calc(100%-2rem)]', 'bg-[#123456]', 'text-[length:13px]', 'text-[#abcdef80]', 'grid-cols-[1fr_2fr]', 'm-[-3px]', 'p-[0.3125rem]'],
    ...['[--x:1]', '[color:red]', 'shadow-[0_1px_2px_rgb(0_0_0/0.2)]', 'bg-[url(/a.png)]', 'font-[600]', 'leading-[1.15]', 'tracking-[-0.03em]', 'rounded-[calc(infinity*1px)]'],
    ...['bg-(--my-color)', 'w-(--size)', 'rotate-[17deg]', 'translate-x-[calc(var(--spacing)*3)]', 'opacity-[.33]', 'z-[999]', 'content-[\'x\']'],
    // CSS functions through arbitrary values.
    ...['bg-[light-dark(#fff,#000)]', 'w-[min(10rem,50%)]', 'h-[max(2rem,10vh)]', 'text-[clamp(1rem,2.5vw,3rem)]', 'p-[min(1rem,2vw)]'],
    ...['bg-[hsl(200_50%_50%)]', 'text-[hsl(10deg_80%_40%/0.5)]', 'bg-[lab(50%_40_20)]', 'bg-[oklch(60%_0.1_200)]', 'text-[oklch(70%_0.2_none)]'],
    ...['bg-[color-mix(in_oklab,red_30%,blue)]', 'border-[color-mix(in_srgb,var(--color-red-500)_50%,transparent)]', 'bg-[lch(50%_30_200)]'],
    // Gradients.
    ...['bg-linear-to-r', 'bg-linear-to-b', 'bg-linear-45', 'bg-radial', 'bg-radial-[at_25%_25%]', 'bg-conic', 'bg-conic-180', 'from-10%', 'via-30%', 'to-90%'],
    // The shapes that 1.30.1 writes otherwise (rotate: none, mix-blend-mode, print-color-adjust, container-type).
    ...['rotate-none', 'mix-blend-multiply', 'mix-blend-plus-darker', 'mix-blend-normal', 'bg-blend-multiply'],
    ...['[print-color-adjust:exact]', '[-webkit-print-color-adjust:exact]', '[container-type:scroll-state]', '[mix-blend-mode:var(--blend)]'],
    ...['@container', '@container/main', 'transition-[mix-blend-mode]', 'will-change-transform'],
    // Important, in the prefix and the suffix form.
    ...['!p-4', 'p-4!', '!bg-red-500', 'bg-red-500!', 'hover:!text-white', 'dark:bg-blue-500!', '!rotate-none', 'mix-blend-screen!'],
]
const variants = [
    'dark', 'light', 'ocean', 'sunset', 'active', 'disabled', 'focus', 'hover', 'sm', 'md', 'lg', 'ios', 'android', 'native', 'web', 'rtl',
    'ltr', 'data-[state=open]', 'max-md', 'md:dark', 'dark:active', 'group-hover', 'group-active', 'peer-focus', 'peer-disabled',
    'group-[.is-open]', 'peer-checked', '@md', '@lg', '@max-md', '@min-[400px]', '@md/main', 'starting', 'open', 'print', 'motion-safe',
]
const varied = ['bg-blue-500', 'text-white', 'p-4', 'opacity-50', 'border-red-600', 'rounded-lg', 'scale-95', 'w-1/2']
classes.push(...variants.flatMap((v) => varied.map((c) => `${v}:${c}`)))
// The Q6 screen's own class names (the string literals of its `C` table).
const screen = read(join(out, 'q6.tsx'))
const table = screen.slice(screen.indexOf('const C = {'), screen.indexOf('\n}', screen.indexOf('const C = {')))
for (const [, value] of table.matchAll(/'([^']*)'/g)) classes.push(...value.split(/\s+/).filter(Boolean))
const unique = [...new Set(classes)].sort()
if (unique.length < 2000) throw new Error(`only ${unique.length} class names`)
writeFileSync(join(out, 'classes.txt'), `${unique.join('\n')}\n`)

// The Q6 entry, and uniwind's stylesheet with the theme variants of its four themes.
const entry = read(join(out, 'global.css'))
const themes = ['light', 'dark', ...[...entry.matchAll(/@variant ([a-z]+) \{/g)].map((m) => m[1]).filter((t) => t !== 'light' && t !== 'dark')]
const packaged = read(join(uniwind, 'uniwind.css'))
const base = packaged.slice(0, packaged.indexOf('@custom-variant light {')).trimEnd()
const notOthers = themes.map((t) => `.${t}, .${t} *`).join(', ')
const variantCss = themes.map((theme) =>
    theme === 'light' || theme === 'dark'
        ? [`@custom-variant ${theme} {`, `   &:where(.${theme}, .${theme} *) {`, '       @slot;', '   }', '', `   @media (prefers-color-scheme: ${theme}) {`, `       &:not(:where(${notOthers})) {`, '           @slot;', '       }', '   }', '}', ''].join('\n')
        : `@custom-variant ${theme} (&:where(.${theme}, .${theme} *));`
)
const variables = [...new Set([...entry.matchAll(/^\s*(--[a-z0-9-]+):/gm)].map((m) => m[1]))]
writeFileSync(join(out, 'uniwind.css'), `${base}\n\n${variantCss.join('\n')}\n\n@theme {\n${variables.map((v) => `    ${v}: unset;`).join('\n')}\n}\n`)

// corpus.css, from the `tailwind` crate.
const cargo = spawnSync('cargo', ['test', '-p', 'ferrobase-build', '--test', 'css_ast', 'corpus_css_is_the_tailwind_crates_output'], {
    cwd: repo,
    stdio: 'inherit',
    env: { ...process.env, FERROBASE_WRITE_CSS_AST_CORPUS: '1' },
})
if (cargo.status !== 0) throw new Error('cargo test failed: corpus.css was not written')

// The AST of each case, as uniwind's native processor gets it.
// JSON has no Infinity and no NaN. `1e999` is a number that `JSON.parse` reads as Infinity; NaN (a colour
// component `none`) is the string "\0NaN", the build's mark, which uniwind's `lightningcss` shim reads as NaN.
const mark = (_, v) => (v === Infinity || v === -Infinity ? `\u0000${v}\u0000` : Number.isNaN(v) ? '\u0000NaN' : v)
const json = (value) =>
    JSON.stringify(value, mark).replaceAll('"\\u0000Infinity\\u0000"', '1e999').replaceAll('"\\u0000-Infinity\\u0000"', '-1e999')
const parse = (code) => {
    let sheet
    transform({ filename: 'tailwind.css', code: Buffer.from(code), visitor: { StyleSheet: (s) => void (sheet = s) } })
    return sheet
}
// One rule on each line, also a nested one, so that a regenerated file gives a diff that can be read. The keys
// keep their order.
const RULES = '"\\u0000rules\\u0000"'
const ruleList = (rules) => (rules.length === 0 ? '[]' : `[\n${rules.map(rule).join(',\n')}\n]`)
const rule = (r) => {
    const children = r.value?.rules
    if (!Array.isArray(children)) return json(r)
    return json({ ...r, value: { ...r.value, rules: '\u0000rules\u0000' } }).replace(RULES, () => ruleList(children))
}
const ast = (code) => {
    const sheet = parse(code)
    return json({ ...sheet, rules: '\u0000rules\u0000' }).replace(RULES, () => ruleList(sheet.rules))
}
const caseNames = ['corpus.css', 'global.css', 'shapes.css']
const cases = caseNames.map((name) => `${JSON.stringify(name)}:${ast(read(join(out, name)))}`)
writeFileSync(join(out, 'expected.json'), `{\n${cases.join(',\n')}\n}\n`)

// Stylesheets that the build refuses, with the text that its error names. `npm` is the npm package's result: it
// rejects each of them too.
const refused = [
    { css: '.a { color: red }\n@import "b.css";', names: '@import' },
    { css: '@media foo(bar) { .a { color: red } }', names: 'foo' },
    { css: '@property --x { syntax: "<string>"; inherits: false; initial-value: "a" }', names: '@property --x' },
    { css: '@container name { .a { color: red } }', names: '@container' },
    { css: '@container scroll-state(stuck: top) { .a { color: red } }', names: 'scroll-state' },
]
const errors = refused.map((c) => {
    try {
        parse(c.css)
        return { ...c, npm: 'accepted' }
    } catch (error) {
        return { ...c, npm: String(error.message).split('\n')[0] }
    }
})
writeFileSync(join(out, 'errors.json'), `[\n${errors.map((e) => `    ${JSON.stringify(e)}`).join(',\n')}\n]\n`)
if (errors.some((e) => e.npm === 'accepted')) throw new Error('the npm package accepts a case of errors.json')

// Rules of a kind that uniwind's native processor skips, whose content the 1.30.1 form holds as source tokens that
// the crate's AST no longer has: `npm` is the npm package's rule list, in full (the test compares all but the
// skipped content).
const skipped = ['@position-try --p { top: anchor(bottom); left: 0 }', '.a { color: red; @position-try --q { top: 0 } }']
writeFileSync(join(out, 'skipped.json'), `[\n${skipped.map((css) => `    ${json({ css, npm: parse(css).rules })}`).join(',\n')}\n]\n`)

const sha256 = (name) => createHash('sha256').update(readFileSync(join(out, name))).digest('hex')
// uniwind's own @tailwindcss/node: in its node_modules, else beside it (the package manager decides).
const tailwindNode = [join(uniwind, 'node_modules/@tailwindcss/node'), join(uniwind, '../@tailwindcss/node')].find((dir) =>
    existsSync(join(dir, 'package.json'))
)
writeFileSync(
    join(out, 'versions.json'),
    `${JSON.stringify(
        {
            uniwind: version(uniwind),
            lightningcss: version(lightningcssDir),
            'tailwindcss (of uniwind\'s @tailwindcss/node)': JSON.parse(read(join(tailwindNode, 'package.json'))).dependencies.tailwindcss,
            'tailwindcss (theme.css of the class list)': version(join(fixture, 'node_modules/tailwindcss')),
            classes: unique.length,
            inputs: Object.fromEntries(['global.css', 'q6.tsx', 'shapes.css'].map((name) => [name, sha256(name)])),
        },
        null,
        4
    )}\n`
)
console.log(`wrote ${unique.length} class names, the AST of ${cases.length} cases and ${errors.length} refused cases to ${out}`)
