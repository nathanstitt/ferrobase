// Writes the vectors of One's iOS link-set analysis: for each case (one or more modules of an app), the usage and the
// groups that One's own code finds. The Rust port (`crates/ferrobase-build/src/native/link_set.rs`) must give the same
// result for each case (`cargo test -p ferrobase-build --test integration native_link_set::`).
//
// A developer tool: it needs Node and the fixture's node_modules (`pnpm install --frozen-lockfile` in
// e2e-native/fixture), and no build or test runs it. Run it from anywhere after a change of One or of a case:
//   node tools/one-link-set-vectors.mjs
// It writes crates/ferrobase-build/tests/fixture-ota/link-set-vectors.json:
//   one, oxcParser      the versions of the packages that made the file
//   catalog            One's catalog (`ios-link-set.json`), which the Rust test reads
//   sdk                One's SDK manifest (`ios-bindings/manifest.json`): `generation` and `frameworks`
//   cases              for each case: its modules ({file, code}), and One's result: `all`, `names`, `keys` (sorted),
//                      `groups` (in the order of the catalog), `dom` (a module is a DOM component: One adds `web`)
//   frameworks         for each case: a text of a bundle and the SDK frameworks that One's scan finds in it
//
// The fixture's One has the ferrobase patch (e2e-native/fixture/patches/one@2.24.0.patch): its analysis counts more
// hand-offs of the namespace as `all` and reads decorators (spec section 10, change 11), takes the names of the
// catalog, and its plugin counts every group for a module whose member rewrite reports an escape. The vectors are
// those of the patched One, with the plugin's guard.
//
// Each module goes through the steps of One's plugin (`src/vite/plugins/iosLinkSetPlugin.ts`, `transform`): when
// `mightUseGroups` is true, `analyzeModule` reads it into the usage of its case. Then `groupsForUsage` gives the groups,
// and a module that One's `readDOMDirective` reads as a DOM component adds `web` (`generateBundle`). The SDK scan is the
// regular expression of `generateBundle` (it is not exported, so it is copied here; the tool checks the copy against
// the plugin's source text).
import { readFileSync, realpathSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const repo = join(dirname(fileURLToPath(import.meta.url)), '..')
const fixture = join(repo, 'e2e-native/fixture')
const one = join(fixture, 'node_modules/one')
const out = join(repo, 'crates/ferrobase-build/tests/fixture-ota/link-set-vectors.json')
const version = (dir) => JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8')).version

const analysis = await import(pathToFileURL(join(one, 'dist/esm/cli/iosLinkSetAnalysis.mjs')).href)
const { readDOMDirective } = await import(pathToFileURL(join(one, 'dist/esm/vite/dom/directive.mjs')).href)
const { nativeOneMembers } = await import(pathToFileURL(join(one, 'dist/esm/vite/plugins/oneNativeMembers.mjs')).href)
const membersOut = join(repo, 'crates/ferrobase-build/tests/fixture-ota/one-members-vectors.json')
const catalogText = readFileSync(join(one, 'ios-link-set.json'), 'utf8')
const catalog = JSON.parse(catalogText)
const sdk = JSON.parse(readFileSync(join(one, 'ios-bindings/manifest.json'), 'utf8'))

const SDK_SCAN = /["'`]([A-Za-z_][A-Za-z0-9_]*)_([a-f0-9]{16})["'`]/g
const plugin = readFileSync(join(one, 'src/vite/plugins/iosLinkSetPlugin.ts'), 'utf8')
if (!plugin.includes(String(SDK_SCAN))) throw new Error(`One's plugin no longer has the SDK scan ${SDK_SCAN}: copy it again`)

// The app root of the cases. A module's id is `${ROOT}/${file}`.
const ROOT = '/app'
const R = 'export default function R() { return null }\n'
const one1 = (file, code) => [{ file, code }]

// [name, modules]. The forms of the review probes (`probe_guard` of the review of Task 10) come first.
const cases = [
    // Uses that One counts.
    ['destructured import', one1('app/r.tsx', `import { useAudioPlayer } from 'one'\nexport const c = useAudioPlayer\n${R}`)],
    ['renamed import', one1('app/r.tsx', `import { useAudioPlayer as C } from 'one'\nexport const c = C\n${R}`)],
    ['renamed One', one1('app/r.tsx', `import { One as O } from 'one'\nexport const c = O.iOS.Camera\n${R}`)],
    ['namespace import', one1('app/r.tsx', `import * as N from 'one'\nexport const c = N.One.Camera\n${R}`)],
    ['dynamic import awaited', one1('app/r.tsx', `export async function f() { const m = await import('one'); return m.One.Camera }\n${R}`)],
    ['dynamic import then', one1('app/r.tsx', `export const f = () => import('one').then(m => m.One.Camera)\n${R}`)],
    ['dynamic import handed on', one1('app/r.tsx', `export const f = (g: any) => import('one').then(g)\n${R}`)],
    [
        're-export star through an app module',
        [
            { file: 'src/o.ts', code: "export * from 'one'\n" },
            { file: 'app/r.tsx', code: `import { useAudioPlayer } from '../src/o'\nexport const c = useAudioPlayer\n${R}` },
        ],
    ],
    [
        're-export named through an app module',
        [
            { file: 'src/o.ts', code: "export { useAudioPlayer } from 'one'\n" },
            { file: 'app/r.tsx', code: `import { useAudioPlayer } from '../src/o'\nexport const c = useAudioPlayer\n${R}` },
        ],
    ],
    [
        're-export One through an app module',
        [
            { file: 'src/o.ts', code: "export { One } from 'one'\n" },
            { file: 'app/r.tsx', code: `import { One } from '../src/o'\nexport const c = One.iOS.Camera\n${R}` },
        ],
    ],
    [
        'namespace handed to another module',
        [
            { file: 'src/use.ts', code: 'export const use = (o: any) => o.iOS.Camera\n' },
            { file: 'app/r.tsx', code: `import { One } from 'one'\nimport { use } from '../src/use'\nexport const c = use(One)\n${R}` },
        ],
    ],
    ['computed read', one1('app/r.tsx', `import { One } from 'one'\nconst k = 'Cam' + 'era'\nexport const c = (One as any)[k]\n${R}`)],
    [
        'lazy component',
        [
            { file: 'src/cam.tsx', code: "import { One } from 'one'\nexport default function Cam() { return One.Camera ? null : null }\n" },
            { file: 'app/r.tsx', code: "import { lazy } from 'react'\nexport const L = lazy(() => import('../src/cam'))\nexport default function R() { return null }\n" },
        ],
    ],
    [
        'lazy route',
        [
            { file: 'app/_layout.tsx', code: "import { Slot } from 'one'\nexport default function Layout() { return <Slot /> }\n" },
            { file: 'app/map.tsx', code: "import { One } from 'one'\nexport default function MapRoute() { return <One.iOS.Map /> }\n" },
            { file: 'app/index.tsx', code: "import { lazy } from 'react'\nconst Map = lazy(() => import('./map'))\nexport default function Index() { return <Map /> }\n" },
        ],
    ],
    ['name after a comment in a list', one1('app/r.tsx', `import { Link, /* x */ useAudioPlayer } from 'one'\nexport const c = [Link, useAudioPlayer]\n${R}`)],
    ['name after a line comment in a list', one1('app/r.tsx', `import {\n    Link, // x\n    useAudioPlayer,\n} from 'one'\nexport const c = [Link, useAudioPlayer]\n${R}`)],
    ['destructure from One with a comment', one1('app/r.tsx', `import { One } from 'one'\nconst { Link, /* x */ Camera } = One as any\nexport const c = [Link, Camera]\n${R}`)],
    ['name after a comment after a dot', one1('app/r.tsx', `import { One } from 'one'\nexport const c = One./* x */Camera\n${R}`)],
    ['key in a JSX attribute', one1('app/r.tsx', "export default function R() { const P: any = 'v'; return <P widget /> }\n")],
    // Text that One does not count.
    ['name in a comment', one1('app/r.tsx', `import { Link } from 'one'\n// see One.Camera\nexport const l = Link\n${R}`)],
    ['name in a plain string', one1('app/r.tsx', `import { Link } from 'one'\nexport const label = 'Camera'\nexport const l = Link\n${R}`)],
    ['unrelated object key', one1('app/r.tsx', `import { Link } from 'one'\nexport const t = { Camera: 1 }\nexport const l = Link\n${R}`)],
    [
        'same-named import from another package',
        [
            { file: 'src/audio.ts', code: 'export const Audio = 1\nexport const WebView = 2\n' },
            { file: 'app/r.tsx', code: `import { Link } from 'one'\nimport { Audio, WebView } from '../src/audio'\nexport const a = [Audio, WebView, Link]\n${R}` },
        ],
    ],
    ['identifier with a key word', one1('app/r.tsx', `const widget = 1\nexport const w = widget\n${R}`)],
    ['comment with a key word', one1('app/r.tsx', `// a widget for the list\n${R}`)],
    ['prose string with a key word', one1('app/r.tsx', `export const t = 'the widget is here'\n${R}`)],
    ['global One with no import', one1('app/r.tsx', `export const c = One.Camera\n${R}`)],
    ['import from a package named like one', one1('app/r.tsx', `import { Camera } from 'oneself'\nimport { Map } from '@x/one'\nexport const c = [Camera, Map]\n${R}`)],
    // Each case of One's code that sets `usage.all`.
    ['all: a module that does not parse names one', one1('app/r.tsx', "import { One } from 'one'\nexport const c = One.Camera(\n")],
    ['all: a module that does not parse names a one entry point', one1('src/x.js', "const x = require('one/native') +\n")],
    ['keys only: a module that does not parse with no one', one1('src/x.js', 'const a = { widget: 1, mapStyle: 2 \nwidgets\n')],
    ['all: a computed key in a destructuring of One', one1('app/r.tsx', `import { One } from 'one'\nconst k = 'Camera'\nconst { [k]: c } = One\nexport { c }\n${R}`)],
    ['all: an array pattern of One', one1('app/r.tsx', `import { One } from 'one'\nconst [c] = One as any\nexport { c }\n${R}`)],
    ['all: a computed key in an assignment pattern of One', one1('app/r.tsx', `import { One } from 'one'\nlet c\nconst k = 'Camera'\n;({ [k]: c } = One)\nexport { c }\n${R}`)],
    ['all: an array assignment of require', one1('src/x.js', "let a\n;[a] = require('one')\nexport { a }\n")],
    ['all: export star from one', one1('src/o.ts', "export * from 'one'\n")],
    ['all: export star as from one', one1('src/o.ts', "export * as o from 'one'\n")],
    ['all: export of the namespace', one1('src/o.ts', "import { One } from 'one'\nexport { One }\n")],
    ['all: export of an alias', one1('src/o.ts', "import * as o from 'one'\nconst a = o\nexport { a as b }\n")],
    ['all: a computed read of the module', one1('src/o.ts', "import * as o from 'one'\nexport const f = (k: string) => (o as any)[k]\n")],
    ['all: One passed to a call', one1('app/r.tsx', `import { One } from 'one'\nconsole.log(One)\n${R}`)],
    ['all: One returned', one1('app/r.tsx', `import { One } from 'one'\nexport function f() { return One }\n${R}`)],
    ['all: One in an array', one1('app/r.tsx', `import { One } from 'one'\nexport const a = [One]\n${R}`)],
    ['all: One as a shorthand property', one1('app/r.tsx', `import { One } from 'one'\nexport const a = { One }\n${R}`)],
    ['all: One as the default export', one1('src/o.ts', "import { One } from 'one'\nexport default One\n")],
    ['all: One as an arrow body', one1('src/o.ts', "import { One } from 'one'\nexport const f = () => One\n")],
    ['all: One in a condition', one1('src/o.ts', "import { One } from 'one'\nexport const f = (x: boolean) => (x ? One : null)\n")],
    ['all: One in a template', one1('src/o.ts', "import { One } from 'one'\nexport const t = `${One}`\n")],
    ['all: One spread into JSX', one1('app/r.tsx', "import { One } from 'one'\nexport default function R() { return <div {...One} /> }\n")],
    ['all: One as a JSX value', one1('app/r.tsx', "import { One } from 'one'\nexport default function R() { return <div x={One} /> }\n")],
    ['all: a parameter named like the binding', one1('src/o.ts', "import { One } from 'one'\nexport function f(One: number) { return 1 }\n")],
    ['all: a default value of One', one1('src/o.ts', "import { One } from 'one'\nexport function f(a = One) { return a }\n")],
    ['all: a destructuring default of One', one1('src/o.ts', "import { One } from 'one'\nconst { a = One } = {} as any\nexport { a }\n")],
    ['all: an instantiation of One', one1('src/o.ts', "import { One } from 'one'\nexport const x = One<number>\n")],
    ['an instantiation of a wrapped One', one1('src/o.ts', "import { One } from 'one'\nexport const x = (One as any)<number>\n")],
    ['all: a label named like the binding', one1('src/o.ts', "import { One } from 'one'\nOne: for (;;) { break One }\n")],
    ['all: a class that extends the binding', one1('src/o.ts', "import { One } from 'one'\nexport class X extends One {}\n")],
    ['a class that extends a wrapped binding', one1('src/o.ts', "import { One } from 'one'\nexport class X extends (One as any) {}\n")],
    ['an import-equals of one is all (patch)', one1('src/o.ts', "import One = require('one')\nexport = One\n")],
    ['all: TypeScript export assignment of the binding', one1('src/o.ts', "import * as o from 'one'\nexport = o\n")],
    ['all: a decorator of the binding', one1('src/o.ts', "import { One } from 'one'\n@One\nexport class X {}\n")],
    ['a decorator of a class member is read (patch)', one1('src/o.ts', "import { One } from 'one'\nexport class X { @One mapStyle = 1 }\n")],
    ['a wrapped binding and a member in for-of heads', one1('src/o.ts', "import { One } from 'one'\nfor (const a of One as any) {}\nfor (One.x of []) {}\n")],
    ['all: the binding in a for-of head', one1('src/x.js', "import { One } from 'one'\nfor (const a of One) {}\n")],
    ['all: an update of the binding', one1('src/x.js', "import { One } from 'one'\nOne++\n")],
    ['an update of a wrapped binding', one1('src/x.ts', "import { One } from 'one'\n;(One as any)++\n")],
    ['all: new.target with a binding named target', one1('src/x.js', "import { One as target } from 'one'\nexport function F() { return new.target }\n")],
    ['all: a require call passed on', one1('src/x.js', "use(require('one'))\n")],
    ['all: a require call in an array', one1('src/x.js', "export const a = [require('one/native')]\n")],
    ['all: import of one passed on', one1('src/x.js', "export const p = import('one')\n")],
    ['all: an awaited import of one in parentheses', one1('src/x.js', "export async function f() { return (await (import('one'))).One }\n")],
    ['all: import.meta with a binding named meta', one1('src/x.js', "import { One as meta } from 'one'\nexport const u = import.meta.url\n")],
    // Other branches of the analysis.
    ['a binding and a require as statements', one1('src/x.js', "import { One } from 'one'\nOne\n;(One)\nrequire('one')\nrequire?.('one/native')\n")],
    ['an awaited import as a statement', one1('src/x.js', "export async function f() { await import('one') }\n")],
    ['a binding in a sequence', one1('src/x.js', "import { One } from 'one'\n;(0, One)\n")],
    ['a compound assignment of the binding', one1('src/x.js', "import { One } from 'one'\nlet a = 1\na += One\n")],
    ['an assignment of a member to the binding', one1('src/x.js', "import { One } from 'one'\nconst o = {}\no.x = One\n")],
    ['an accessor and a private field', one1('src/x.ts', "import { One } from 'one'\nexport class A { accessor mapStyle = 1; #widget = 2; static { this.#widget } }\n")],
    ['a getter key and a method key', one1('src/x.ts', "export const a = { get mapStyle() { return 1 }, widget() {} }\n")],
    ['an optional call of a member', one1('src/x.ts', "import { One } from 'one'\nexport const a = One.iOS?.Camera?.()\n")],
    ['default import', one1('app/r.tsx', `import O from 'one'\nexport const c = O.iOS.Camera\n${R}`)],
    ['type-only import', one1('src/t.ts', "import type { Camera } from 'one'\nexport type C = Camera\n")],
    ['string import name', one1('src/t.ts', "import { 'useAudioPlayer' as p } from 'one'\nexport const c = p\n")],
    ['re-export of a renamed name', one1('src/t.ts', "export { Camera as C, default as D } from 'one'\n")],
    ['require of one', one1('src/x.js', "const { One } = require('one')\nexport const c = One.iOS.Map\n")],
    ['require of one/native with a nested pattern', one1('src/x.js', "const { One: { iOS: { Map, Camera: Cam } } } = require('one/native')\nexport const m = [Map, Cam]\n")],
    ['require with a template is all (patch)', one1('src/x.js', 'const o = require(`one`)\nexport const c = o.One.Camera\n')],
    ['awaited import destructured', one1('src/x.js', "export async function f() { const { One: { Camera } } = await import('one'); return Camera }\n")],
    ['alias after use', one1('src/x.ts', "import { One } from 'one'\nexport function f() { return a.iOS.Map }\nconst a = One\n")],
    ['alias of an alias', one1('src/x.ts', "import { One } from 'one'\nconst a = One\nconst b = a\nexport const m = b.UI.Map\n")],
    ['assignment alias', one1('src/x.ts', "import { One } from 'one'\nlet a: any\na = One\nexport const m = a.Android.Location\n")],
    ['assignment pattern of One', one1('src/x.ts', "import { One } from 'one'\nlet Camera: any\n;({ Camera } = One)\nexport { Camera }\n")],
    ['optional chain', one1('src/x.ts', "import { One } from 'one'\nexport const c = One?.iOS?.Camera\n")],
    ['TypeScript wrappers', one1('src/x.ts', "import { One } from 'one'\nexport const a = (One as any).Camera\nexport const b = (One satisfies object).iOS.Map\nexport const d = One!.Location\nexport const e = (<any>One).Video\n")],
    ['string and template member reads', one1('src/x.ts', "import { One } from 'one'\nexport const a = One['Camera']\nexport const b = One[`Map`]\n")],
    ['template member read with a value', one1('src/x.ts', "import { One } from 'one'\nconst x = 'era'\nexport const a = One[`Cam${x}`]\n")],
    ['JSX member of One', one1('app/r.tsx', "import { One } from 'one'\nexport default function R() { return <One.iOS.Map><One.UI.Camera /></One.iOS.Map> }\n")],
    ['JSX member of a namespace import', one1('app/r.tsx', "import * as N from 'one'\nexport default function R() { return <N.One.Video /> }\n")],
    ['JSX of the binding alone is all (patch)', one1('app/r.tsx', "import { One } from 'one'\nexport default function R() { return <One /> }\n")],
    ['JSX attribute string value with a key', one1('app/r.tsx', 'export default function R() { return <div title="widget" data-mapStyle /> }\n')],
    ['object keys of each form', one1('src/x.ts', "export const a = { mapStyle: 1, 'widget': 2, [`translationTask`]: 3 }\n")],
    ['class keys', one1('src/x.ts', 'export class A { mapStyle = 1; widget() { return 1 }; static translationTask = 2 }\n')],
    ['destructuring key of a key word', one1('src/x.ts', "const { mapStyle } = { mapStyle: 1 }\nexport { mapStyle }\n")],
    ['string and template keys', one1('src/x.ts', "export const a = 'mapStyle'\nexport const b = `widget`\nexport const c = `widget${1}`\n")],
    ['a hybrid and a component name as keys', one1('src/x.ts', 'export const a = [OneNativeCamera, OneLocation]\n')],
    ['an enum member with a key', one1('src/x.ts', "export enum E { 'widget' = 1, mapStyle = 2 }\n")],
    ['a module with no one and no key', one1('src/x.ts', 'export const a = { Camera: 1 }\n')],
    ['a key word in a type only', one1('src/x.ts', "import { One } from 'one'\nexport type T = { widget: typeof One }\nexport interface I { mapStyle: number }\n")],
    [
        'a DOM component',
        [
            { file: 'src/web-view.tsx', code: "'use dom'\nexport default function Web() { return <div /> }\n" },
            { file: 'app/r.tsx', code: "import Web from '../src/web-view'\nexport default function R() { return <Web /> }\n" },
        ],
    ],
    ['a directive that is not use dom', one1('src/x.tsx', "'use client'\nexport default function W() { return <div /> }\n")],
    // The probes of the review of Task 20a.
    ['X class field reads One', one1('src/x.ts', "import { One } from 'one'\nexport class A { c = One.iOS.Camera; static m = One.iOS.Map }\n")],
    ['X with statement', one1('src/x.js', "const o = require('one')\nwith (o.One) { Camera }\n")],
    ['X with statement script import', one1('src/x.js', "import { One } from 'one'\nwith (One) { Camera }\n")],
    ['X eval', one1('src/x.js', "import { One } from 'one'\nexport const c = eval('One.Camera')\n")],
    ['X indirect eval', one1('src/x.js', "import { One } from 'one'\nexport const c = (0, eval)('1')\nexport const d = One.Location\n")],
    ['X computed constant key', one1('src/x.ts', "import { One } from 'one'\nconst k = 'Camera'\nexport const c = One[k]\n")],
    ['X computed const in nested', one1('src/x.ts', "import { One } from 'one'\nconst k = 'Map' as const\nexport const c = One.iOS[k]\n")],
    ['X numeric computed', one1('src/x.ts', "import { One } from 'one'\nexport const c = One.iOS[0]\n")],
    ['X optional chain through re-export', [
        { file: 'src/o.ts', code: "export { One } from 'one'\n" },
        { file: 'app/r.tsx', code: `import { One } from '../src/o'\nexport const c = One?.iOS?.Camera\n${R}` },
    ]],
    ['X export default as from one', one1('src/o.ts', "export { default as X } from 'one'\n")],
    ['X export default as used', [
        { file: 'src/o.ts', code: "export { default as X } from 'one'\n" },
        { file: 'app/r.tsx', code: `import { X } from '../src/o'\nexport const c = X.One.Camera\n${R}` },
    ]],
    ['X namespace passed to function', one1('src/x.ts', "import * as N from 'one'\nimport { use } from './u'\nexport const c = use(N)\n")],
    ['X namespace member passed to function', one1('src/x.ts', "import * as N from 'one'\nimport { use } from './u'\nexport const c = use(N.One.iOS)\n")],
    ['X JSX deep member', one1('app/r.tsx', "import { One } from 'one'\nexport default function R() { return <One.iOS.Map.Marker /> }\n")],
    ['X JSX closing member', one1('app/r.tsx', "import * as N from 'one'\nexport default function R() { return <N.One.iOS.Map>x</N.One.iOS.Map> }\n")],
    ['X JSX namespace name', one1('app/r.tsx', "export default function R() { return <svg:widget mapStyle:x='1' /> }\n")],
    ['X import type then typeof', one1('src/x.ts', "import type { One } from 'one'\nexport type C = typeof One.iOS.Camera\n")],
    ['X inline type specifier', one1('src/x.ts', "import { type One, Link } from 'one'\nexport type C = typeof One.Location\nexport const l = Link\n")],
    ['X export type re-export', one1('src/x.ts', "export type { One } from 'one'\n")],
    ['X import type namespace', one1('src/x.ts', "import type * as N from 'one'\nexport type C = N.One\n")],
    ['X satisfies', one1('src/x.ts', "import { One } from 'one'\nexport const c = (One satisfies object).iOS.Camera\nexport const d = One.Location satisfies unknown\n")],
    ['X satisfies binding alone', one1('src/x.ts', "import { One } from 'one'\nexport const c = One satisfies object\n")],
    ['X decorator member', one1('src/x.ts', "import { One } from 'one'\n@One.Print\nexport class X {}\n")],
    ['X decorator call on member', one1('src/x.ts', "import { One } from 'one'\nexport class X { @One.Camera() m() {} }\n")],
    ['X decorator binding on member', one1('src/x.ts', "import { One } from 'one'\nexport class X { @One m() {} }\n")],
    ['X decorator binding on param', one1('src/x.ts', "import { One } from 'one'\nexport class X { m(@One a: any) {} }\n")],
    ['X decorator binding on accessor', one1('src/x.ts', "import { One } from 'one'\nexport class X { @One accessor a = 1 }\n")],
    ['X tagged template', one1('src/x.ts', "import { One } from 'one'\nexport const c = One`x`\n")],
    ['X in operator', one1('src/x.ts', "import { One } from 'one'\nexport const c = 'Camera' in One\n")],
    ['X typeof binding', one1('src/x.ts', "import { One } from 'one'\nexport const c = typeof One\n")],
    ['X Object.keys', one1('src/x.ts', "import { One } from 'one'\nexport const c = Object.keys(One)\n")],
    ['X for in', one1('src/x.js', "import { One } from 'one'\nfor (const k in One) {}\n")],
    ['X spread into object', one1('src/x.js', "import { One } from 'one'\nexport const o = { ...One }\n")],
    ['X spread member', one1('src/x.js', "import { One } from 'one'\nexport const o = { ...One.iOS }\n")],
    ['X rest destructure', one1('src/x.js', "import { One } from 'one'\nconst { Camera, ...rest } = One\nexport { Camera, rest }\n")],
    ['X nested destructure iOS', one1('src/x.js', "import { One } from 'one'\nconst { iOS: { Map } } = One\nexport { Map }\n")],
    ['X call with this', one1('src/x.js', "import { One } from 'one'\nexport const c = One.Location.getCurrentPositionAsync.call(One)\n")],
    ['X comma alias', one1('src/x.js', "import { One } from 'one'\nlet a\nexport const c = (a = One, a.Camera)\n")],
    ['X logical alias', one1('src/x.js', "import { One } from 'one'\nconst a = One || {}\nexport const c = a.Camera\n")],
    ['X var alias redeclared', one1('src/x.js', "import { One } from 'one'\nvar a = One\nvar a = {}\nexport const c = a.Camera\n")],
    ['X shadow then outer read', one1('src/x.js', "import { One } from 'one'\nfunction f(One) { return One }\nexport const c = f(1)\nexport const d = One.Location\n")],
    ['X require.resolve', one1('src/x.js', "export const p = require.resolve('one')\n")],
    ['X require one/package', one1('src/x.js', "const s = require('one/server')\nexport const c = s.Camera\n")],
    ['X import one subpath', one1('src/x.ts', "import { Camera } from 'one/native'\nexport const c = Camera\n")],
    ['X export from then import binding', one1('src/x.ts', "export { One } from 'one'\nimport { One } from 'one'\nexport const c = One.Location\n")],
    ['X globalThis', one1('src/x.js', "export const c = globalThis.One?.Camera\n")],
    ['X arguments', one1('src/x.js', "import { One } from 'one'\nexport function f() { return arguments[0] }\nexport const c = One.Location\n")],
    ['X key in getter key computed', one1('src/x.ts', "export const a = { ['mapStyle']: 1 }\n")],
    ['X key word in regex', one1('src/x.ts', "export const a = /widget/\n")],
    ['X key word in JSX text', one1('app/r.tsx', "export default function R() { return <div>widget</div> }\n")],
    ['X key in JSX attribute name string expr', one1('app/r.tsx', "export default function R() { return <div {...{ mapStyle: 1 }} /> }\n")],
    ['X key in import attributes', one1('src/x.ts', "import d from './d.json' with { widget: 'json' }\nexport const a = d\n")],
    ['X key as label', one1('src/x.js', "widget: for (;;) break widget\n")],
    ['X key as member of non one', one1('src/x.js', "export const a = foo.widget\n")],
    ['X key as private', one1('src/x.ts', "export class A { #widget = 1 }\n")],
    // Hand-offs that the patch of One counts as `all` (review of Task 20a, finding 1): a namespace that a re-export, a
    // member, a wrapper or `await` gives, in a place that neither reads it nor makes an alias of it; a decorator.
    [
        'hand-off: a re-export of One read in another module',
        [
            { file: 'src/o.ts', code: "export { One } from 'one'\n" },
            { file: 'app/r.tsx', code: `import { One } from '../src/o'\nexport const c = One.iOS.Camera\n${R}` },
        ],
    ],
    ['hand-off: a re-export of One as default', one1('src/o.ts', "export { One as default } from 'one'\n")],
    ['hand-off: a re-export of a name that is no namespace', one1('src/o.ts', "export { Link } from 'one'\n")],
    ['hand-off: a platform namespace in a call', one1('src/x.ts', "import { One } from 'one'\nimport { use } from './u'\nexport const c = use(One.iOS)\n")],
    ['hand-off: One of a namespace import in a call', one1('src/x.ts', "import * as N from 'one'\nimport { use } from './u'\nexport const c = use(N.One)\n")],
    ['hand-off: a platform namespace in an object spread', one1('src/x.ts', "import { One } from 'one'\nexport const o = ({ ...One.iOS })\n")],
    ['hand-off: a platform namespace exported', one1('src/x.ts', "import { One } from 'one'\nexport default One.iOS\n")],
    ['hand-off: a platform namespace in a condition', one1('src/x.ts', "import { One } from 'one'\nexport const s = Math.random() ? One.iOS : null\n")],
    ['hand-off: a platform namespace returned', one1('src/x.ts', "import { One } from 'one'\nexport function f() { return One.UI }\n")],
    ['hand-off: One in parentheses in a call', one1('src/x.ts', "import { One } from 'one'\nimport { use } from './u'\nexport const c = use((One))\n")],
    ['hand-off: an awaited import in a call', one1('src/x.ts', "import { use } from './u'\nexport async function f() { return use(await import('one')) }\n")],
    ['hand-off: a platform namespace as a JSX value', one1('app/r.tsx', `import { One } from 'one'\nexport default function R() { return <View s={One.iOS} /> }\n`)],
    ['hand-off: a member decorator call', one1('src/x.ts', "import { One } from 'one'\nexport class X { @One.Camera() m() {} }\n")],
    ['hand-off: a field decorator', one1('src/x.ts', "import { One } from 'one'\nexport class X { @One.iOS.Map f = 1 }\n")],
    ['hand-off: a parameter decorator', one1('src/x.ts', "import { One } from 'one'\nexport class X { m(@One.Camera() a: any) {} }\n")],
    ['hand-off: a parameter decorator of One', one1('src/x.ts', "import { One } from 'one'\nexport class X { constructor(@One a: any) {} }\n")],
    ['hand-off: an update of a platform namespace', one1('src/x.ts', "import { One } from 'one'\n;(One.iOS as any)++\n")],
    ['hand-off: a platform namespace as a for-of target', one1('src/x.js', "import { One } from 'one'\nfor (One.iOS of []) {}\n")],
    ['not a hand-off: an assignment to a platform namespace', one1('src/x.js', "import { One } from 'one'\nOne.iOS = {};\n[One.UI] = [];\n")],
    ['not a hand-off: reads and aliases', one1('src/x.ts', "import { One } from 'one'\nconst S = One.iOS\nexport const a = [S.Map, (One.iOS).Camera, One.iOS!.Map]\nexport async function f() { const m = await import('one'); return m.One.Location }\n")],
    // The closed list of safe uses (review of Task 12, finding 1): a namespace is safe only as the object of a static
    // member read, in an alias that the module does not export, and in the import and re-export forms that One's
    // rewrite follows. Each other use is `all`.
    ['closed: an exported alias of One', one1('src/x.ts', "import { One } from 'one'\nexport const O = One\n")],
    ['closed: an exported alias of a platform namespace', one1('src/x.ts', "import { One } from 'one'\nexport const I = One.iOS\n")],
    ['closed: an exported let assigned later', one1('src/x.ts', "import { One } from 'one'\nexport let O: any\nO = One\n")],
    ['closed: an exported destructure', one1('src/x.ts', "import { One } from 'one'\nexport const { iOS } = One\n")],
    ['closed: an exported destructure of a platform', one1('src/x.ts', "import { One } from 'one'\nexport const { Camera } = One.iOS\n")],
    ['closed: an exported namespace that holds an alias', one1('src/x.ts', "import { One } from 'one'\nexport namespace NS { export const O = One }\n")],
    ['closed: an exported alias of a namespace import', one1('src/x.ts', "import * as N from 'one'\nexport const M = N\n")],
    ['closed: an alias exported by a specifier', one1('src/x.ts', "import { One } from 'one'\nconst I = One.iOS\nexport { I }\n")],
    ['closed: an alias exported as default', one1('src/x.ts', "import { One } from 'one'\nconst I = One.iOS\nexport default I\n")],
    ['closed: export import of a namespace member', one1('src/x.ts', "import * as N from 'one'\nexport import O = N.One\n")],
    ['closed: import equals require', one1('src/x.ts', "import O = require('one')\nexport const c = O.One.Location\n")],
    ['closed: require of a template', one1('src/x.js', "const o = require(`one`)\nexport const c = o.One.Location\n")],
    ['closed: a namespace as a JSX element', one1('app/r.tsx', `import { One } from 'one'\nexport default function R() { return <One.iOS /> }\n`)],
    ['closed: One as a JSX element', one1('app/r.tsx', `import { One } from 'one'\nexport default function R() { return <One /> }\n`)],
    ['closed: a value passed', one1('src/x.ts', "import { One } from 'one'\nimport { use } from './u'\nuse(One)\n")],
    ['closed: a value returned', one1('src/x.ts', "import { One } from 'one'\nexport const f = () => One.iOS\n")],
    ['closed: a decorator of One', one1('src/x.ts', "import { One } from 'one'\n@One\nexport class X {}\n")],
    ['closed: a default parameter', one1('src/x.ts', "import { One } from 'one'\nexport function f(n = One.iOS) { return n }\n")],
    ['closed: a class field value', one1('src/x.ts', "import { One } from 'one'\nexport class X { s = One.iOS }\n")],
    ['closed: an array element', one1('src/x.ts', "import { One } from 'one'\nexport const a = [One.iOS]\n")],
    ['closed: an object value', one1('src/x.ts', "import { One } from 'one'\nexport const a = { s: One.iOS }\n")],
    ['closed: a template element', one1('src/x.ts', "import { One } from 'one'\nexport const a = `${One}`\n")],
    ['closed: a namespace in a sequence', one1('src/x.ts', "import { One } from 'one'\nexport const a = (0, One.iOS)\n")],
    ['closed: reads, aliases and a destructure (all by the rewrite guard, review 13)', one1('src/x.ts', "import { One } from 'one'\nconst I = One.iOS\nconst { Location } = One\nlet U: any\nU = One.UI\nOne.iOS;\nexport const a = [I.Map, Location, U.UiMap, One.iOS.Camera, One['Audio']]\n")],
    // Review of Task 13, finding 1: the safe parents are tightened; the probes of the review.
    ['tight: a static read of a name that is no group', one1('src/x.ts', "import { One } from 'one'\nexport const a = [One.UI.VStack, One.Print]\n")],
    ['tight: a JSX member that is no group', one1('app/r.tsx', `import { One } from 'one'\nexport default function R() { return <One.UI.VStack /> }\n`)],
    ['tight: a member of a namespace import that is no group', one1('src/x.ts', "import * as N from 'one'\nexport const l = N.Link\n")],
    ['tight: an assignment as a statement is an alias', one1('src/x.ts', "import { One } from 'one'\nlet a: any\na = One\nexport const c = a.iOS.Camera\n")],
    ['tight: an awaited import is safe', one1('src/x.ts', "export async function f() { const m = await import('one'); return m.One.iOS.Camera }\n")],
    ['tight: require called directly is safe', one1('src/x.js', "const o = require('one')\nexport const c = o.One.iOS.Camera\n")],
    ['R13 alias reassigned then exported fn', one1('src/x.ts', "import { One } from 'one'\nlet a: any = 1\na = One\nexport const f = () => a\n")],
    ['R13 alias reassigned to other then read', one1('src/x.ts', "import { One } from 'one'\nlet a: any = One\na = {}\nexport const f = () => a.iOS.Camera\n")],
    ['R13 alias captured in exported closure', one1('src/x.ts', "import { One } from 'one'\nconst a = One\nexport const f = () => a\n")],
    ['R13 alias in object', one1('src/x.ts', "import { One } from 'one'\nconst a = One\nexport const o = { a }\n")],
    ['R13 alias in array', one1('src/x.ts', "import { One } from 'one'\nconst a = One\nexport const o = [a]\n")],
    ['R13 alias in Map', one1('src/x.ts', "import { One } from 'one'\nconst a = One\nexport const m = new Map([['k', a]])\n")],
    ['R13 alias passed to fn', one1('src/x.ts', "import { One } from 'one'\nconst a = One\nexport const r = String(a)\n")],
    ['R13 this via call', one1('src/x.ts', "import { One } from 'one'\nfunction f(this: any) { return this.iOS.Camera }\nexport const r = f.call(One)\n")],
    ['R13 this via bind of alias', one1('src/x.ts', "import { One } from 'one'\nconst a = One.iOS\nfunction f(this: any) { return this.Camera }\nexport const g = f.bind(a)\n")],
    ['R13 with', one1('src/x.js', "import { One } from 'one'\nwith (One) { iOS }\n")],
    ['R13 globalThis assign', one1('src/x.ts', "import { One } from 'one'\n(globalThis as any).o = One\n")],
    ['R13 globalThis assign alias', one1('src/x.ts', "import { One } from 'one'\nconst a = One\n;(globalThis as any).o = a\n")],
    ['R13 exported getter', one1('src/x.ts', "import { One } from 'one'\nexport const o = { get x() { return One } }\n")],
    ['R13 default export object', one1('src/x.ts', "import { One } from 'one'\nexport default { One }\n")],
    ['R13 default export object alias', one1('src/x.ts', "import { One } from 'one'\nconst a = One\nexport default { a }\n")],
    ['R13 dynamic prop on alias', one1('src/x.ts', "import { One } from 'one'\nconst a: any = One\nconst k = 'iOS'\nexport const x = a[k]\n")],
    ['R13 assignment as value in declarator', one1('src/x.ts', "import { One } from 'one'\nlet a: any\nexport const b = (a = One)\n")],
    ['R13 assignment as call argument', one1('src/x.ts', "import { One } from 'one'\nlet a: any\nexport const r = String(a = One)\n")],
    ['R13 assignment as value, platform', one1('src/x.ts', "import { One } from 'one'\nlet a: any\nexport const b = (a = One.iOS)\n")],
    ['R13 chained assignment', one1('src/x.ts', "import { One } from 'one'\nlet a: any, b: any\nb = a = One\nexport const f = () => b\n")],
    ['R13 assignment returned', one1('src/x.ts', "import { One } from 'one'\nlet a: any\nexport function f() { return (a = One) }\n")],
    ['R13 await of namespace exported', one1('src/x.ts', "import { One } from 'one'\nexport const b = await One\n")],
    ['R13 await of namespace as argument', one1('src/x.ts', "import { One } from 'one'\nexport const r = String(await One)\n")],
    ['R13 await of platform', one1('src/x.ts', "import { One } from 'one'\nexport const b = await One.iOS\n")],
    ['R13 await alias then read', one1('src/x.ts', "import { One } from 'one'\nconst b: any = await One\nexport const f = () => b.iOS.Camera\n")],
    ['R13 valueOf on platform', one1('src/x.ts', "import { One } from 'one'\nexport const p = One.iOS.valueOf()\n")],
    ['R13 valueOf then read', one1('src/x.ts', "import { One } from 'one'\nexport const p = (One.valueOf() as any).iOS.Camera\n")],
    ['R13 constructor read', one1('src/x.ts', "import { One } from 'one'\nexport const k = One.constructor\n")],
    ['R13 template dynamic import', one1('src/x.ts', "export const f = () => import(`one`).then((m) => m.One.iOS.Camera)\n")],
    ['R13 template dynamic import awaited', one1('src/x.ts', "export async function f() { const m = await import(`one`); return m }\n")],
    ['R13 require alias', one1('src/x.js', "const r = require\nexport const m = r('one')\n")],
    ['R13 module.require', one1('src/x.js', "export const m = module.require('one')\n")],
    ['R13 require.call', one1('src/x.js', "export const m = require.call(null, 'one')\n")],
    ['R13 sloppy global assign in script', one1('src/x.js', "const o = require('one')\nleaked = o.One\n")],
    ['R13 sloppy global read', one1('src/y.js', "export const c = () => globalThis.leaked.iOS.Camera\n")],
    ['R13 yield', one1('src/x.ts', "import { One } from 'one'\nexport function* g() { yield One }\n")],
    ['R13 comma in declarator', one1('src/x.ts', "import { One } from 'one'\nexport const b = (0, One)\n")],
    ['R13 logical or', one1('src/x.ts', "import { One } from 'one'\nexport const b = One || null\n")],
    ['R13 ternary', one1('src/x.ts', "import { One } from 'one'\nexport const b = true ? One : null\n")],
    ['R13 for of over alias', one1('src/x.ts', "import { One } from 'one'\nfor (const x of [One]) {}\n")],
    ['R13 for in', one1('src/x.ts', "import { One } from 'one'\nfor (const k in One) {}\n")],
    ['R13 instanceof', one1('src/x.ts', "import { One } from 'one'\nexport const b = {} instanceof (One as any)\n")],
    ['R13 optional call of alias', one1('src/x.ts', "import { One } from 'one'\nconst a: any = One\nexport const r = a?.()\n")],
    ['R13 import meta hot accept', one1('src/x.ts', "import { One } from 'one'\nexport const r = One.iOS.Camera\n")],
    ['R13 class static block', one1('src/x.ts', "import { One } from 'one'\nexport class K { static { (globalThis as any).x = One } }\n")],
    ['R13 assignment pattern default', one1('src/x.ts', "import { One } from 'one'\nexport const f = ({ a = One }: any) => a\n")],
    ['R13 param default', one1('src/x.ts', "import { One } from 'one'\nexport const f = (a = One) => a\n")],
    ['R13 for declarator init', one1('src/x.ts', "import { One } from 'one'\nfor (let a = One; ; ) { (globalThis as any).x = a; break }\n")],
    ['R13 for declarator init, member', one1('src/x.ts', "import { One } from 'one'\nexport let y: any\nfor (let a = One; ; ) { y = a; break }\n")],
    ['R13 assign to exported let after alias', one1('src/x.ts', "import { One } from 'one'\nexport let y: any\nconst a = One\ny = a\n")],
    ['R13 assign to other local then export list', one1('src/x.ts', "import { One } from 'one'\nlet y: any\nconst a = One\ny = a\nexport { y }\n")],
    ['R13 export function reassigned', one1('src/x.ts', "import { One } from 'one'\nexport function f() {}\n// @ts-ignore\nf = One\n")],
    ['R13 export class reassigned', one1('src/x.ts', "import { One } from 'one'\nexport class K {}\n// @ts-ignore\nK = One\n")],
    ['R13 logical assign', one1('src/x.ts', "import { One } from 'one'\nlet a: any\na ??= One\nexport const f = () => a\n")],
    ['R13 assignment in seq stmt', one1('src/x.ts', "import { One } from 'one'\nlet a: any, b: any\n;(a = One), (b = 1)\nexport const f = () => a\n")],
    ['R13 alias then await in arg', one1('src/x.ts', "import { One } from 'one'\nconst a = One\nexport const r = String(await a)\n")],
    ['R13 paren await', one1('src/x.ts', "import { One } from 'one'\nexport const b = (await (One))\n")],
    ['R13 satisfies await', one1('src/x.ts', "import { One } from 'one'\nexport const b = (await One) as any\n")],
    ['R13 namespace default member', one1('src/x.ts', "import * as N from 'one'\nexport const d = (N as any).default\n")],
    // ruling (b): a member that One's own member rewrite resolves is a safe static read; others stay all
    ['R13b Updates read', one1('src/x.ts', "import { One } from 'one'\nexport const u = One.Updates.check\n")],
    ['R13b FileSystem read', one1('src/x.ts', "import { One } from 'one'\nexport const f = One.FileSystem\n")],
    ['R13b Updates and FileSystem as in the fixture', one1('lib/x.ts', "import { One } from 'one'\nexport const go = async () => { await One.Updates.check(); return One.FileSystem.documentDirectory }\n")],
    ['R13b member that One lacks', one1('src/x.ts', "import { One } from 'one'\nexport const n = One.NotAMember\n")],
    ['R13b toString', one1('src/x.ts', "import { One } from 'one'\nexport const s = One.toString()\n")],
    ['R13b valueOf', one1('src/x.ts', "import { One } from 'one'\nexport const v = One.valueOf()\n")],
    ['R13b iOS member that One lacks', one1('src/x.ts', "import { One } from 'one'\nexport const n = One.iOS.NotAMember\n")],
    ['R13b JSX of Updates', one1('app/x.tsx', "import { One } from 'one'\nexport const X = () => <One.Updates />\n")],
]

const keySet = new Set(analysis.catalogNames(catalog).keys.keys())
const nameSet = new Set(analysis.catalogNames(catalog).names.keys())
const pattern = analysis.keyPattern(keySet)
const sorted = (set) => [...set].sort()
// The member rewrite of the plugin: an escape that it reports for a module counts every group (the patch).
const guardRewrite = nativeOneMembers(join(one, 'dist/esm/one-shared.native.js'))
const results = cases.map(([name, modules]) => {
    const usage = analysis.emptyUsage()
    let dom = false
    for (const { file, code } of modules) {
        const id = `${ROOT}/${file}`
        if (analysis.mightUseGroups(code, keySet, pattern)) analysis.analyzeModule(code, id, keySet, usage, nameSet, guardRewrite.resolves)
        if (/["'`]one["'`]/.test(code)) guardRewrite(code, id, () => (usage.all = true))
        if (readDOMDirective(code, id, { root: ROOT, routerRoot: 'app' })) dom = true
    }
    const groups = analysis.groupsForUsage(usage, catalog)
    if (dom && !groups.includes('web')) groups.push('web')
    return { name, modules, all: usage.all, names: sorted(usage.names), keys: sorted(usage.keys), dom, groups }
})

const g = sdk.generation
const frameworkCases = [
    ['a framework module of this generation', `callSDK("AVKit_${g}",1);registerSDKClass("x",X,{module:"CoreLocation_${g}"})`],
    ['each quote and mixed quotes', `'MapKit_${g}' \`EventKit_${g}\` "Contacts_${g}'`],
    ['another generation', `"AVKit_0123456789abcdef"`],
    ['a name that is not a framework of the manifest', `"NotAFramework_${g}"`],
    ['no quotes', `AVKit_${g}`],
    ['no framework', 'const a = 1'],
]
const frameworks = frameworkCases.map(([name, code]) => {
    const found = new Set()
    for (const match of code.matchAll(SDK_SCAN)) if (match[2] === g && sdk.frameworks.includes(match[1])) found.add(match[1])
    return { name, code, frameworks: sorted(found) }
})

const text = JSON.stringify(
    {
        one: version(one),
        oxcParser: version(join(fixture, 'node_modules/oxc-parser')),
        catalog,
        sdk: { generation: sdk.generation, frameworks: sdk.frameworks },
        cases: results,
        frameworks,
    },
    null,
    2
)
writeFileSync(out, `${text}\n`)
const counts = { all: results.filter((r) => r.all).length, groups: results.filter((r) => !r.all && r.groups.length).length }
console.log(`wrote ${results.length} cases (${counts.all} all, ${counts.groups} with groups) and ${frameworks.length} SDK cases to ${out}`)

// The member rewrite of One's plugin (`oneNativeMembers`, `src/vite/plugins/oneNativeMembers.ts`): in an iOS production
// build, each module that names `one` in quotes is rewritten so that each read of `One.X` imports the module that
// defines X. One's object then leaves the bundle, and with it the SDK frameworks of the namespaces that the app does not
// read. Each vector is a module, the code that the rewrite gives (null: unchanged) and the escapes that it reports. The
// absolute directory of One is written as `<one>` in the code. It is written to one-members-vectors.json.
const rewrite = nativeOneMembers(join(one, 'dist/esm/one-shared.native.js'))
const memberCases = [
    ['a namespace read', 'app/a.tsx', "import { One } from 'one'\nexport const p = One.Location.getCurrentPositionAsync\n"],
    ['two namespaces and one twice', 'app/a.tsx', "import { One } from 'one'\nexport const a = [One.Print, One.Network, One.Print.printAsync]\n"],
    ['a member of a platform namespace', 'app/a.tsx', "import { One } from 'one'\nexport const m = One.iOS.CameraView\n"],
    ['a spread member of a platform namespace', 'app/a.tsx', "import { One } from 'one'\nexport const m = One.iOS.Map\n"],
    ['UI and its members', 'app/a.tsx', "import { One } from 'one'\nexport const a = [One.UI.Fonts, One.UI.SafeArea.View, One.UI.VStack]\n"],
    ['an Android member', 'app/a.tsx', "import { One } from 'one'\nexport const a = One.Android.Menu\n"],
    ['a renamed One', 'app/a.tsx', "import { One as O } from 'one'\nexport const a = O.Haptics.impactAsync\n"],
    ['a namespace import', 'app/a.tsx', "import * as N from 'one'\nexport const a = [N.One.Clipboard, N.Link]\n"],
    ['a JSX member', 'app/a.tsx', "import { One } from 'one'\nexport default function A() { return <One.iOS.CameraView /> }\n"],
    ['a JSX member of a namespace import', 'app/a.tsx', "import * as N from 'one'\nexport default function A() { return <N.One.UI.VStack /> }\n"],
    ['a getter of One', 'app/a.tsx', "import { One } from 'one'\nexport const p = One.platform\n"],
    ['a function of Open', 'app/a.tsx', "import { One } from 'one'\nexport const f = One.openURL\n"],
    ['One alone', 'app/a.tsx', "import { One } from 'one'\nexport const o = One\n"],
    ['a computed read', 'app/a.tsx', "import { One } from 'one'\nexport const o = One['Location']\n"],
    ['an unknown member', 'app/a.tsx', "import { One } from 'one'\nexport const o = One.Teleport\n"],
    ['a module alias', 'app/a.tsx', "import { One } from 'one'\nconst Swift = One.iOS\nexport const a = [Swift.CameraView, Swift.Map]\n"],
    ['a module alias of a namespace', 'app/a.tsx', "import { One } from 'one'\nconst L = One.Location\nexport const a = L.getCurrentPositionAsync\n"],
    ['a let alias is a read', 'app/a.tsx', "import { One } from 'one'\nlet L = One.Location\nexport const a = L\n"],
    ['a shadowing parameter', 'app/a.tsx', "import { One } from 'one'\nexport function f(One: any) { return One.Location }\n"],
    ['a shadowing catch', 'app/a.tsx', "import { One } from 'one'\ntry {} catch (One) {}\nexport const a = One.Print\n"],
    ['a write', 'app/a.tsx', "import { One } from 'one'\n;(One as any).x = 1\nexport const a = One.Print\n"],
    ['an update and a delete', 'src/a.js', "import { One } from 'one'\nOne.x++\ndelete One.y\n"],
    ['a type read', 'app/a.tsx', "import { One } from 'one'\nexport type L = typeof One.Location\nexport const a = One.Print\n"],
    ['an object key and a method', 'app/a.tsx', "import { One } from 'one'\nexport const o = { One: 1, Location: One.Location, m() { return One.Print } }\n"],
    ['an optional chain', 'app/a.tsx', "import { One } from 'one'\nexport const a = One?.Location\n"],
    ['a dynamic import', 'src/a.js', "export const p = import('one')\n"],
    ['a require', 'src/a.js', "const o = require('one')\nexport const a = o.One.Print\n"],
    ['a re-export of One', 'src/a.ts', "export { One } from 'one'\n"],
    ['an export star', 'src/a.ts', "export * from 'one'\n"],
    ['a type import of One', 'app/a.tsx', "import type { One } from 'one'\nexport type O = typeof One\n"],
    ['an import of one/native is no root', 'app/a.tsx', "import { One } from 'one/native'\nexport const a = One.Print\n"],
    ['no root', 'app/a.tsx', "import { Link } from 'one'\nexport const l = Link\n"],
    ['a parse error', 'app/a.tsx', "import { One } from 'one'\nexport const a = One.Print(\n"],
    ['an alias name that the source has', 'app/a.tsx', "import { One } from 'one'\nconst __one_member_0 = 1\nexport const a = [One.Print, __one_member_0]\n"],
    ['a label and an export of One', 'app/a.tsx', "import { One } from 'one'\nOne: for (;;) break One\nexport { One }\n"],
    ['a call of a namespace member', 'app/a.tsx', "import { One } from 'one'\nexport const f = () => One.Clipboard.setStringAsync('x')\n"],
    ['the Updates namespace', 'app/a.tsx', "import { One } from 'one'\nexport const u = One.Updates.check\n"],
    ['two imports and an import after', 'app/a.tsx', "import React from 'react'\nimport { One } from 'one'\nimport { View } from 'react-native'\nexport const a = [One.Print, React, View]\n"],
    ['a text with characters of two UTF-16 units', 'app/a.tsx', "import { One } from 'one'\nconst s = '😀'\nexport const a = [One.Print, s, One]\n"],
    // The probes of the review of Task 20a.
    ['X class field', 'app/a.tsx', "import { One } from 'one'\nexport class A { c = One.Print; static m = One.Location.getCurrentPositionAsync }\n"],
    ['X with statement', 'src/a.js', "import { One } from 'one'\nwith (One) { Print }\n"],
    ['X eval', 'src/a.js', "import { One } from 'one'\nexport const c = [eval('One.Print'), One.Location]\n"],
    ['X computed constant key', 'app/a.tsx', "import { One } from 'one'\nconst k = 'Print'\nexport const c = One[k]\n"],
    ['X optional chain deeper', 'app/a.tsx', "import { One } from 'one'\nexport const c = One.Location?.getCurrentPositionAsync?.()\n"],
    ['X optional chain on iOS', 'app/a.tsx', "import { One } from 'one'\nexport const c = One.iOS?.Map\n"],
    ['X export default as from one', 'src/a.ts', "export { default as X } from 'one'\n"],
    ['X namespace passed', 'app/a.tsx', "import * as N from 'one'\nexport const c = [use(N), N.One.Print]\n"],
    ['X JSX deep member', 'app/a.tsx', "import { One } from 'one'\nexport default function A() { return <One.iOS.Map.Marker /> }\n"],
    ['X JSX closing member', 'app/a.tsx', "import { One } from 'one'\nexport default function A() { return <One.iOS.CameraView>x</One.iOS.CameraView> }\n"],
    ['X JSX UI SafeArea', 'app/a.tsx', "import { One } from 'one'\nexport default function A() { return <One.UI.SafeArea.View /> }\n"],
    ['X import type then value', 'app/a.tsx', "import type { One } from 'one'\nexport const c = One.Print\n"],
    ['X inline type specifier', 'app/a.tsx', "import { type One } from 'one'\nexport const c = One.Print\n"],
    ['X inline type specifier with value import', 'app/a.tsx', "import { type One, Link } from 'one'\nexport type P = typeof One.Print\nexport const l = Link\n"],
    ['X satisfies', 'app/a.tsx', "import { One } from 'one'\nexport const c = (One satisfies object).Print\nexport const d = One.Location satisfies unknown\n"],
    ['X as const wrapper', 'app/a.tsx', "import { One } from 'one'\nexport const c = (One as any).Print\n"],
    ['X non-null', 'app/a.tsx', "import { One } from 'one'\nexport const c = One!.Print\n"],
    ['X decorator member', 'src/a.ts', "import { One } from 'one'\n@One.Print\nexport class X {}\n"],
    ['X decorator call', 'src/a.ts', "import { One } from 'one'\nexport class X { @One.Location.watch() m() {} }\n"],
    ['X call this', 'app/a.tsx', "import { One } from 'one'\nexport const c = One.Print.printAsync()\n"],
    ['X call bare namespace function', 'app/a.tsx', "import { One } from 'one'\nexport const c = One.openURL('x')\n"],
    ['X getter called repeatedly', 'app/a.tsx', "import { One } from 'one'\nexport const f = () => [One.platform, One.platform]\n"],
    ['X tagged template on member', 'app/a.tsx', "import { One } from 'one'\nexport const c = One.Print`x`\n"],
    ['X in operator', 'app/a.tsx', "import { One } from 'one'\nexport const c = ['Print' in One, One.Print]\n"],
    ['X typeof member', 'app/a.tsx', "import { One } from 'one'\nexport const c = typeof One.Print\n"],
    ['X delete member member', 'app/a.tsx', "import { One } from 'one'\ndelete One.Print.x\n"],
    ['X assign member member', 'app/a.tsx', "import { One } from 'one'\nOne.Print.x = 1\nexport const c = One.Print\n"],
    ['X assign iOS member', 'app/a.tsx', "import { One } from 'one'\nOne.iOS.Map = null\nexport const c = One.iOS.Map\n"],
    ['X compound assign', 'app/a.tsx', "import { One } from 'one'\nOne.Print += 1\n"],
    ['X destructure assign target', 'app/a.tsx', "import { One } from 'one'\n;({ a: One.Print } = {})\n"],
    ['X for of target', 'app/a.tsx', "import { One } from 'one'\nfor (One.Print of []) {}\n"],
    ['X spread', 'app/a.tsx', "import { One } from 'one'\nexport const o = { ...One.iOS }\n"],
    ['X shadow by let in block', 'app/a.tsx', "import { One } from 'one'\n{ let One = { Print: 1 }; console.log(One.Print) }\nexport const c = One.Location\n"],
    ['X shadow by function decl', 'app/a.tsx', "import { One } from 'one'\nexport function f() { function One() {} return One.Print }\n"],
    ['X shadow by class decl', 'app/a.tsx', "import { One } from 'one'\nexport function f() { class One { static Print = 1 } return One.Print }\n"],
    ['X shadow by var hoisted', 'app/a.tsx', "import { One } from 'one'\nexport function f() { const p = One.Print; var One = { Print: 2 }; return p }\n"],
    ['X shadow by import alias name', 'app/a.tsx', "import { One } from 'one'\nexport function f(__one_member_0) { return [One.Print, __one_member_0] }\n"],
    ['X alias used in nested fn that shadows', 'app/a.tsx', "import { One } from 'one'\nconst L = One.Location\nexport function f(L) { return L.x }\nexport const g = L.getCurrentPositionAsync\n"],
    ['X alias exported', 'app/a.tsx', "import { One } from 'one'\nexport const L = One.Location\n"],
    ['X alias in export list', 'app/a.tsx', "import { One } from 'one'\nconst L = One.Location\nexport { L }\n"],
    ['X alias destructured', 'app/a.tsx', "import { One } from 'one'\nconst { Print } = One\nexport const c = Print\n"],
    ['X alias from iOS read later', 'app/a.tsx', "import { One } from 'one'\nexport const f = () => S.Map\nconst S = One.iOS\n"],
    ['X alias reassigned elsewhere', 'app/a.tsx', "import { One } from 'one'\nconst S = One.iOS\nexport const f = () => S\n"],
    ['X Updates write', 'app/a.tsx', "import { One } from 'one'\nOne.Updates.check = () => null\nexport const u = One.Updates.check\n"],
    ['X second import of one', 'app/a.tsx', "import { Link } from 'one'\nimport { One } from 'one'\nexport const c = [One.Print, Link]\n"],
    ['X import one default and named', 'app/a.tsx', "import D, { One } from 'one'\nexport const c = [One.Print, D]\n"],
    ['X export from and named', 'app/a.tsx', "import { One } from 'one'\nexport { Link } from 'one'\nexport const c = One.Print\n"],
    ['X side effect import of one', 'app/a.tsx', "import 'one'\nimport { One } from 'one'\nexport const c = One.Print\n"],
    ['X directive first', 'app/a.tsx', "'use strict'\nimport { One } from 'one'\nexport const c = One.Print\n"],
    ['X hashbang', 'src/a.js', "#!/usr/bin/env node\nimport { One } from 'one'\nexport const c = One.Print\n"],
    ['X import after use', 'app/a.tsx', "export const c = () => One.Print\nimport { One } from 'one'\n"],
    ['X unicode escape ident', 'app/a.tsx', "import { One } from 'one'\nexport const c = One.\\u0050rint\n"],
    ['X unicode escape binding', 'app/a.tsx', "import { One } from 'one'\nexport const c = \\u004Fne.Print\n"],
    ['X comment inside member', 'app/a.tsx', "import { One } from 'one'\nexport const c = One /* a */ . /* b */ Print\n"],
    ['X newline member', 'app/a.tsx', "import { One } from 'one'\nexport const c = One\n  .Print\n"],
    ['X ASI hazard', 'app/a.tsx', "import { One } from 'one'\nconst x = 1\nOne.Print\n(x)\n"],
    ['X arrow concise member', 'app/a.tsx', "import { One } from 'one'\nexport const f = () => One.Location\n"],
    ['X shorthand of alias', 'app/a.tsx', "import { One } from 'one'\nconst L = One.Location\nexport const o = { L }\n"],
    ['X template literal member', 'app/a.tsx', "import { One } from 'one'\nexport const c = One[`Print`]\n"],
    ['X string member', 'app/a.tsx', "import { One } from 'one'\nexport const c = One['Print']\n"],
    ['X new of member', 'app/a.tsx', "import { One } from 'one'\nexport const c = new One.Print()\n"],
    ['X typeof One in type and value', 'app/a.tsx', "import { One } from 'one'\nexport const c: typeof One.Print = One.Print\n"],
    ['X enum member name One', 'app/a.tsx', "import { One } from 'one'\nenum E { One = 1 }\nexport const c = [E.One, One.Print]\n"],
    ['X namespace TS', 'app/a.tsx', "import { One } from 'one'\nnamespace NS { export const p = One.Print }\nexport const c = NS.p\n"],
    ['X label same name', 'app/a.tsx', "import { One } from 'one'\nx: for (;;) { break x }\nexport const c = One.Print\n"],
    ['X object method name One', 'app/a.tsx', "import { One } from 'one'\nexport const o = { One() { return 1 }, p: One.Print }\n"],
    ['X member property named One', 'app/a.tsx', "import { One } from 'one'\nexport const o = [x.One.Print, One.Print]\n"],
    ['X JSX attribute name One', 'app/a.tsx', "import { One } from 'one'\nexport default function A() { return <div One={1} p={One.Print} /> }\n"],
    ['X async generator', 'app/a.tsx', "import { One } from 'one'\nexport async function* g() { yield One.Print; await One.Location }\n"],
    ['X class extends member', 'app/a.tsx', "import { One } from 'one'\nexport class A extends One.Print {}\n"],
    ['X default param member', 'app/a.tsx', "import { One } from 'one'\nexport function f(p = One.Print) { return p }\n"],
    ['X default param shadow', 'app/a.tsx', "import { One } from 'one'\nexport function f(p = One.Print, One) { return p }\n"],
    ['X catch param destructure shadow', 'app/a.tsx', "import { One } from 'one'\ntry {} catch ({ One }) { One.Print }\nexport const c = One.Location\n"],
    ['X with on other object', 'src/a.js', "import { One } from 'one'\nwith ({}) { One.Print }\n"],
    // Parameter decorators (review of Task 20a, finding 4): One's walk does not read the decorators of a plain parameter.
    ['a parameter decorator of a method', 'src/a.ts', "import { One } from 'one'\nexport class X { m(@One.Print a: any) { return One.Location } }\n"],
    ['a parameter decorator of a computed method', 'src/a.ts', "import { One } from 'one'\nconst k = 'm'\nexport class X { [k](@One.Print a: any) { return One.Location } }\n"],
    ['a parameter decorator of a constructor', 'src/a.ts', "import { One } from 'one'\nexport class X { constructor(@One a: any) {} }\nexport const c = One.Print\n"],
    ['a parameter decorator with a default value', 'src/a.ts', "import { One } from 'one'\nexport class X { m(@One.Print a = 1) {} }\n"],
    ['a parameter decorator of a parameter property', 'src/a.ts', "import { One } from 'one'\nexport class X { constructor(@One.Print private a: any) {} }\n"],
    ['a parameter decorator of an abstract method', 'src/a.ts', "import { One } from 'one'\nexport abstract class X { abstract m(@One.Print a: any): void }\nexport const c = One.Location\n"],
]
const fromCases = results.flatMap(({ name, modules }) => modules.map(({ file, code }) => [`${name}: ${file}`, file, code]))
const oneDirs = [...new Set([one, realpathSync(one)])].sort((a, b) => b.length - a.length)
const normalize = (code) => oneDirs.reduce((text, dir) => text.split(dir).join('<one>'), code)
const members = [...memberCases, ...fromCases]
    .filter(([, , code]) => /["'`]one["'`]/.test(code))
    .map(([name, file, code]) => {
        const escapes = []
        const result = rewrite(code, `${ROOT}/${file}`, (reason) => escapes.push(reason))
        return { name, file, code, output: result ? normalize(result.code) : null, escapes }
    })
const membersText = JSON.stringify({ one: version(one), oxcParser: version(join(fixture, 'node_modules/oxc-parser')), cases: members }, null, 2)
writeFileSync(membersOut, `${membersText}\n`)
const rewritten = members.filter((m) => m.output !== null).length
const escaped = members.filter((m) => m.escapes.length).length
console.log(`wrote ${members.length} rewrite cases (${rewritten} rewritten, ${escaped} with escapes) to ${membersOut}`)
