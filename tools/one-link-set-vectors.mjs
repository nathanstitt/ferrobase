// Writes the vectors of One's iOS link-set analysis: for each case (one or more modules of an app), the usage and the
// groups that One's own code finds. The Rust port (`crates/ferrobase-build/src/native/link_set.rs`) must give the same
// result for each case (`cargo test -p ferrobase-build --test native_link_set`).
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
    ['an import-equals of one is no binding', one1('src/o.ts', "import One = require('one')\nexport = One\n")],
    ['all: TypeScript export assignment of the binding', one1('src/o.ts', "import * as o from 'one'\nexport = o\n")],
    ['all: a decorator of the binding', one1('src/o.ts', "import { One } from 'one'\n@One\nexport class X {}\n")],
    ['a decorator of a class member is not read', one1('src/o.ts', "import { One } from 'one'\nexport class X { @One mapStyle = 1 }\n")],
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
    ['require with a template is no require', one1('src/x.js', 'const o = require(`one`)\nexport const c = o.One.Camera\n')],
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
    ['JSX of the binding alone', one1('app/r.tsx', "import { One } from 'one'\nexport default function R() { return <One /> }\n")],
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
]

const keySet = new Set(analysis.catalogNames(catalog).keys.keys())
const pattern = analysis.keyPattern(keySet)
const sorted = (set) => [...set].sort()
const results = cases.map(([name, modules]) => {
    const usage = analysis.emptyUsage()
    let dom = false
    for (const { file, code } of modules) {
        const id = `${ROOT}/${file}`
        if (analysis.mightUseGroups(code, keySet, pattern)) analysis.analyzeModule(code, id, keySet, usage)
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
