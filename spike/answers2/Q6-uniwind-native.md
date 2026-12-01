yes — for a screen with 86 classes, four themes (two follow the system), `active:`, `disabled:` and `md:`, the adapter (uniwind's own build code in QuickJS, Tailwind and Lightning CSS in Rust, no Node) writes a native style module that is byte-equal to the module that uniwind's Metro transformer writes, on iOS and Android; on the simulator and the emulator 73 scripted checks pass on each platform. Three corrections of the CSS AST were necessary. uniwind has no native code: no binary rebuild. The human looked at the 12 screenshots on 2026-12-01 and accepted them.

# Q6: uniwind on native beyond nine classes

## Question
Does uniwind's native build path run with no Node for a real screen (themes, system dark mode, `active:`, `disabled:`, a breakpoint, about 40 common classes)? Is its output equal to what uniwind's own Metro transformer writes, or what are the differences? What must the native adapter supply, and which uniwind features do not work?

## Answer in short
- **No native code in uniwind.** `node_modules/uniwind` has no `ios/`, `android/`, `cpp/`, podspec or `react-native.config.*`, and `src/` has no `TurboModuleRegistry`, `NativeModules`, `requireNativeComponent` or `codegenNativeComponent`. The fingerprint (Q5) stays `5e9a21c0075632d98638` with the Q6 changes (`target/release/fingerprint --app fixture --bytecode-version 99`). The release binaries of Q0 were used; no native build was made.
- **Equal.** iOS and Android: 32029 bytes each, sha256 `596402f47a14917c…`, the same file as Metro's; the `uniwind.css` artifact is also byte-equal (`evidence/q6/compare.txt`).
- **On the devices**, every check passed on both platforms: the resolved styles, layout sizes, a system dark switch, four run-time theme switches with no reload, `active:` while pressed, `disabled:`, and `md:` in landscape (`evidence/q6/{ios,android}-result.txt`).
- **App code needs no Babel or JSX transform.** `className` is a plain prop. uniwind's component wrappers read it, and the resolver rule gives app code those wrappers in place of React Native's components.

## What was done
1. **Duplicate QuickJS (Task 3 risk), first.** `spike-build` had `tailwind = "0.6.0"` with default features. The features `cli` → `js` compile the crate's own QuickJS C sources. With rquickjs-sys, the link printed 131 `ld: duplicate symbol` lines (`_js_malloc`, `_JS_Invoke`, …; `evidence/q6/link-before.txt`). The fix is `tailwind = { version = "=0.6.1", default-features = false }`, which is the part 5a setting, plus `tailwindcss-oxide = { package = "tailwind-scanner", version = "=0.6.0" }` for the scanner (the crate re-exports it only with the `program` feature). After the fix there are 0 duplicate symbol lines, and `cargo tree -e features -i tailwind` shows no feature (`evidence/q6/link-after.txt`). `tailwind_rust_probe.rs` (spike 1) needed its own stylesheet loader, because the crate's `cli::resolve` is off.
2. **uniwind's native path, read in its source** (uniwind 1.14.0, `node_modules/uniwind/src`):
   - `bundler/adapters/metro/metro.ts` 26-88 (`withUniwindConfig`): it sets `transformerPath` to its transformer, adds `css` to `sourceExts` and removes it from `assetExts`, and sets a file cache store that skips CSS results (`patches.ts` 8-20). It wraps `resolveRequest`: a `uniwind` request resolves from the project's `package.json` (56-72), then `nativeResolver` runs. It also patches Metro's graph (`patches.ts` 32-84), which is for dev and lazy bundles only.
   - `bundler/adapters/metro/resolvers.ts` 69-108 (`nativeResolver`): `react-native` → `uniwind/components`. A request that resolves into `react-native/Libraries/**/<Name>.*`, where `<Name>` is in `SUPPORTED_COMPONENTS` (43-67, 22 components), → `uniwind/components/<Name>`. This happens for app code and every package, but not for uniwind itself, and not for React Native itself, except its `Animated/components/`.
   - `bundler/adapters/metro/transformer.ts`: only the CSS entry (`cssEntryFile`) is transformed (58). Any other `.css` file on native becomes an empty module (72-76). For the entry, the transformer does these steps:
     - It calls `generateArtifacts` (`config.ts` 93-96). This writes `node_modules/uniwind/uniwind.css` (variants, inset utilities, theme variants and `@theme` of the theme variables; `artifacts/css/index.ts` 9-28, `themes.ts` 31-164) and the `.d.ts` file.
     - It calls `compileCSS` = `compileTailwind` + `compileNativeCSS`. `compileTailwind.ts` 7-28 uses uniwind's own `@tailwindcss/node` compile, with the scan sources = the entry's `@source` + the entry's directory `**/*`. There is no `optimize` step. `compileNativeCSS.ts` 4-36 parses with Lightning CSS (`css-processor/processor.ts` 37-49, `StyleSheet` visitor) and writes `({ scopedVars, vars, stylesheet })` as JS source.
     - It writes the module `const { Uniwind } = require('uniwind');Uniwind.__reinit(rt => <code>, <themes>, '<sha256(code \0 themes)>');`. In dev, `require(...)` lines of imported stylesheets go first (86-109).
   - The runtime that the app loads on native: `uniwind` resolves to `src/index.ts` (the `react-native` condition). `uniwind/components` resolves to `src/components/index.ts`: lazy getters for the 22 wrappers, and every other export of `react-native` passed through. Each wrapper calls `useStyle(className, props, state)` → `UniwindStore.getStyles` (`core/native/store.ts` 32-70) and gives the result to the React Native component (`View.tsx` 6-15). `Pressable.tsx` 14-44 resolves again with `isPressed` inside its `style` function. `Text.tsx` keeps its own pressed state. Themes: `core/config/config.common.ts` follows `Appearance` (27-42) while the theme is adaptive. `setTheme` (67-110) sets a named theme, and `'system'` goes back to adaptive. Breakpoints: `store.ts` 267 listens to `Dimensions` changes.
3. **Fixture screen** `fixture/app/q6.tsx` (route `/q6`, a link `go-q6` on the home screen).
   - Themes in `fixture/global.css`: `light`, `dark`, `ocean` and `sunset` in `@layer theme { :root { @variant <theme> { --color-surface; --color-ink; --color-brand } } }`. The extra themes are in `fixture/package.json` `"uniwind": { "extraThemes": ["ocean", "sunset"] }`, the key that part 5a reads.
   - The 86 distinct classes:
     - layout and flex: `flex-1 flex-row flex-wrap items-center justify-between justify-center self-start relative absolute top-1 right-1 overflow-hidden`
     - spacing: `px-4 pt-16 pb-4 gap-3 gap-2 mt-2 p-4 px-2 py-0.5 ml-3 pl-3 pr-4 py-1 px-3 py-2`
     - sizing: `w-16 h-16 w-12 h-12 size-10 w-40 h-12 w-20 h-8`
     - text: `text-2xl text-sm text-xs text-base font-bold font-semibold font-medium tracking-tight leading-6 italic uppercase underline text-center`
     - colour: `bg-surface bg-white bg-red-500 bg-emerald-500 bg-amber-400 bg-ink bg-brand bg-blue-600 bg-pink-500 bg-gray-200 text-ink text-gray-500 text-surface text-white`
     - border: `border border-2 border-brand border-dashed border-gray-300 border-gray-400 rounded-2xl rounded-lg rounded-md rounded-full rounded-xl`
     - opacity and transforms: `opacity-75 rotate-45 scale-110`
     - variants: `dark:text-gray-400 dark:bg-slate-800 dark:bg-gray-700 active:bg-amber-500 active:w-56 disabled:bg-gray-400 disabled:opacity-40 disabled:w-32 md:w-64 md:bg-violet-600`
   - The screen writes these log lines (with `console.error`):
     - `Q6 boot id=<n>`, one line for each JS context;
     - `Q6 theme <name> adaptive=<bool> boot=<n> renders=<n>`;
     - `Q6 style <probe> theme=<t> <json>`: `useResolveClassNames` of each class string, which is the store call that the wrappers make, without component state;
     - `Q6 layout <probe> w= h=`: `onLayout` of the real elements;
     - `Q6 window w= h=`;
     - `Q6 press in/out`.
   - A control `Text` with a plain `style` (no class) changes colour with the theme.
4. **The adapter, with no Node** (`crates/spike-build/src/uniwind_native.rs`, 654 lines, `spike-build uniwind-native`). It runs the transformer's steps:
   - The artifact: uniwind's `buildCSS` runs in QuickJS and writes to memory. If the file on disk is equal, uniwind does not write, and the disk file is used.
   - Tailwind: the `tailwind` crate compiles, set to the version that uniwind's `@tailwindcss/node` depends on (read from its `package.json`: 4.3.3). The stylesheet loader reads files from memory first, and resolves a package by its `style` field. The `tailwind-scanner` crate scans with uniwind's sources.
   - The native processor: uniwind's `compileNativeCSS` runs in QuickJS. The Lightning CSS crate parses, and the AST goes to the script as JSON.
   - The module text and the fingerprint (SHA-256) are made in Rust.
   - The QuickJS context is the part 5a sandbox's: no `Date`, no `Math.random`, no `eval`, and a 64 MiB limit. The shims `fs`, `path`, `crypto`, `lightningcss` and `@tailwindcss/node` are copies of part 5a's files, with no change. The entry `uniwind_native/entry.js` is new.
   - `native.rs` got the full `nativeResolver` port (the Libraries rule and the Animated exception; before, it had only `react-native`).
5. **Reference, generated once with Node and Metro** (`tools/uniwind-metro-reference/generate.cjs`; a developer tool that is not in the build path). It is a real `Metro.runBuild` (Metro 0.87.3) of an entry that imports `global.css` and `app/q6.tsx`. The config is `@react-native/metro-config` `getDefaultConfig`, wrapped by uniwind's `withUniwindConfig({ cssEntryFile: './global.css', extraThemes })`. The transformer is uniwind's own, with one spy (`capture-transformer.cjs`) that saves the text that uniwind gives to `metro-transform-worker` for `global.css.js`. Outputs: `evidence/q6/reference/{ios,android}.uniwind-module.js`, `uniwind.css`, `{ios,android}.resolutions.txt`. One run takes about 5 s.
6. **Devices** (the iOS simulator and the Android emulator were started from the command line and shut down at the end):
   - `scripts/q6-bundle.sh <p> <dir>` makes the adapter module, the native bundle with `--css-module`, and Hermes bytecode 99, all through `no-node.sh`.
   - `scripts/q6-device.sh <p>` puts the bundle into a copy of `reference/bin/Fixture-release.app` / `fixture-release.apk` (as `ios-try.sh` / `android-try.sh` do), installs it clean and runs 12 steps. Each step uses Maestro flows `e2e/maestro/q6-*.yaml` or `simctl ui appearance` / `cmd uimode night`, then asserts that step's new `Q6` log lines (`tools/q6-assert.py`) and takes a screenshot. The script exits non-zero when a check fails. Each check reads the lines of its own step, so a step that does not run makes its checks fail.

## Evidence
### Equal (`scripts/q6-compare.sh` → `evidence/q6/compare.txt`)
```
uniwind native (ios): 32029 bytes, 670 candidates, Tailwind 4.3.3; bundle 198 ms, artifact 11 ms, tailwind 71 ms, native processor 14 ms, total 294 ms
ios: byte-equal to uniwind's Metro transformer (32029 bytes, sha256 596402f47a14917c)
android: byte-equal to uniwind's Metro transformer (32029 bytes, sha256 596402f47a14917c)
artifact uniwind.css: byte-equal
without the npm form of the AST: 60 changed lines (evidence/q6/diff-without-npm-form.txt)
```
The adapter's total time was 39 to 67 ms in most runs, and up to 357 ms when the machine was busy.

The first adapter run was not equal. Every difference had one of three causes (`evidence/q6/diff-without-npm-form.txt`, made with `NPM_FORM=0`, which turns the corrections off). Each cause is a difference between the Lightning CSS crate (1.0.0-alpha.72) and the npm package that uniwind's native processor uses (`lightningcss` 1.30.1 = crate 1.0.0-alpha.67):

| # | Difference in the module | Cause | Correction in the adapter (`parse_css`, `write_json`, `normalize_list`) |
|---|---|---|---|
| 1 | `1 / 0.75` → `1  /  0.75`; `--font-sans` with line ends; `vars["--spacing"]?.(vars) * 2` → `…  *  2` (about 55 lines) | alpha.67's `TokenList::parse_into` (src/properties/custom.rs 373-505, read from the downloaded crate) drops whitespace after a delimiter, replaces whitespace before `,` or a delimiter token, and writes all other whitespace or comments as one `" "`. alpha.72 (custom.rs 363-470) keeps whitespace as written. uniwind joins tokens with its own spaces. | The JSON gets alpha.67's whitespace rule, applied to each `TokenOrValue` list outside selectors. A block's contents restart the rule. |
| 2 | `--tracking-tight`: `-0.025` against Metro's `-0.02500000037252903` | The npm package gives an `f32` to JS as a double; `serde_json` prints the `f32` in its short form | An `f32` is widened to `f64` before it is printed |
| 3 | `rounded-full`: `"null"` against Metro's `99999` | `calc(infinity * 1px)` is an infinite `f32`; `serde_json` writes `null`; the npm package gives `Infinity`, which uniwind maps to 99999 | An infinite number is written as `1e999`, which `JSON.parse` reads as `Infinity` (the AST goes through `serde-content`, not `serde_json`) |

More results:
- **Tailwind version.** uniwind's native path compiles with **its own** `@tailwindcss/node` → `tailwindcss` 4.3.3, not the app's 4.3.5. The crate compiles as 4.3.3 (`CompileOptions.version`). For this screen, 4.3.5 gave the same bytes (`Q6_TAILWIND_VERSION=4.3.5`), so the version difference is not exercised here.
- **The artifact is not read from disk.** The test restored the stale two-theme `uniwind.css` on disk. The adapter's output was still byte-equal, and the disk file did not change.
- **Resolver.** The Metro reference sent 7 requests to uniwind's components (`reference/ios.resolutions.txt`): `app/q6.tsx` `react-native`, and React Native's 6 Animated components (`AnimatedView` `../../Components/View/View` → `uniwind/src/components/native/View.tsx`, and so on). The adapter build has the same 7 lines among its 208 (iOS) / 197 (Android) redirects (`evidence/q6/{ios,android}-adapter-redirects.txt`). The rest are packages that Metro's graph of the reference does not hold, because its entry is smaller.

### On the devices (`evidence/q6/{ios,android}-result.txt`, app logs `{ios,android}-app-log.txt`)
`ios: 73 checks ok, 0 failed` and `android: 73 checks ok, 0 failed`. The same boot id is in every step on each platform; no step printed a second `Q6 boot`.

| Step | What is asserted (from the log) | iOS | Android |
|---|---|---|---|
| 1 open, system light | `theme light adaptive=true`. 26 style values: `root` bg `#ffffff`, `paddingTop` 64, `gap` 12; `title` 24/700/`#111827`; `sub` `#6a7282` italic; `card` border `#2563eb` 2, radius 16; `boxA` opacity 0.75; `boxB` `rotateZ 45deg`; `boxC` `scaleX/scaleY 1.1`, radius 99999; badge absolute; uppercase; underline; dashed; wrap; `bp` 80 `#f6339a`. Layout: boxA 64×64, boxB 48×48, boxC 40×40, bp 80×32, press 160×48, **disabled 128×48** (`disabled:w-32`) | ok | ok |
| 2 `simctl ui appearance dark` / `cmd uimode night yes` | `theme dark adaptive=true`, root `#0b1120`, card `#1d293d` (`dark:bg-slate-800`), border `#60a5fa`, sub `#99a1af` (`dark:text-gray-400`), button `#364153` | ok | ok |
| 3 system light | `theme light adaptive=true` | ok | ok |
| 4 tap `ocean` (`Uniwind.setTheme`) | `theme ocean adaptive=false`, root `#cffafe`, border `#0891b2`, title `#164e63`, no reload | ok | ok |
| 5 system dark while ocean | no theme change (uniwind: not adaptive after `setTheme`) | ok | ok |
| 6, 7, 8 `sunset`, `dark`, `system` | `#ffedd5`/`#ea580c`/`#7c2d12`; `dark adaptive=false`; `light adaptive=true` | ok | ok |
| 9 press and hold `q6-press` (Maestro `longPressOn`) | in order: `press in`, `layout press w=224` (`active:w-56`), `press out`, `layout press w=160` | ok | ok |
| 10 tap the disabled button | no `press` line | ok | ok |
| 11 landscape (Maestro `setOrientation`) | `window w=956 h=440` (iOS) / `w=914 h=411` (Android); `layout bp w=256`; style `bp` 256 `#7f22fe` (`md:`) | ok | ok |
| 12 portrait | `bp` 80 again | ok | ok |

### Screenshots for the human (`evidence/q6/`, 640 px high, 22 to 36 KB each)
| File | Must show |
|---|---|
| `ios-1-light-system.png`, `android-1-light-system.png` | White background. Bold title. Grey italic "theme: light". Pink bar. A white card with a blue 2 px round border and a black "BADGE" at the top right. In the card: a red rounded square (a little transparent), a green diamond (a square at 45°), a yellow circle; the underlined centred text "Forty classes and four themes". A blue "Press and hold" button. A narrower grey, faded "Disabled" button. A small box with a dashed border. Five grey theme buttons. |
| `ios-2-dark-system.png`, `android-2-dark-system.png` | The same screen in dark: a near-black background, a slate card with a light-blue border, white text, and a light-blue button. On Android, no underline (see below). |
| `ios-3-ocean-runtime.png`, `android-3-ocean-runtime.png` | A light-cyan background, dark-teal text, a teal card border and a teal button, "theme: ocean". |
| `ios-4-sunset-runtime.png`, `android-4-sunset-runtime.png` | A light-orange background, brown text, an orange card border and an orange button, "theme: sunset". |
| `ios-5-pressed-active.png`, `android-5-pressed-active.png` | The "Press and hold" button is **amber and wider** (224 against 160) while pressed. |
| `ios-6-landscape-breakpoint.png`, `android-6-landscape-breakpoint.png` | Landscape. The bar under "theme: light" is **violet and wide** (256) in place of pink and narrow (80). |

## What does not work, or is not uniwind's to fix
- **Android: a text loses its underline when its colour changes** (React Native 0.88, New Architecture). In `android-2/3/4`, "Forty classes…" has no underline after the theme changes, but the style log still has `textDecorationLine: "underline"`. The control text, with a plain `style` and no uniwind, loses its underline in the same way. iOS keeps the underline. After a rotation the underline is drawn again. This is React Native behaviour, not the adapter's or uniwind's; it was not followed further.
- **The iPhone release binary of `one prebuild` is portrait only** (`UISupportedInterfaceOrientations` = portrait). The test copy got landscape in its `Info.plist` for the breakpoint step. An app that wants landscape must set this in its native config. That change is part of the fingerprint.
- **By design in uniwind:** after `setTheme('<name>')`, a system dark switch does nothing until `setTheme('system')` (`config.common.ts` 34).
- The `active:` colour while pressed is asserted only by the screenshot. The log asserts `active:w-56` through layout. `useResolveClassNames` has no component state.

## What the native adapter must supply
- **Host functions** (as part 5a): `__readFile` (files written in this run first), `__writeFile`, `__renameFile` and `__removeFile` (memory only), `__parseCss` (in the **npm form**: see corrections 1 to 3), `__tailwindDependencies` (the stylesheets that a Tailwind compile loads; uniwind's theme scan needs them), and `__log`. Also `process.cwd()` = the app directory, `process.pid`, `Buffer.from`, and `structuredClone`.
- **Replaced Node packages** (shims, unchanged from part 5a): `fs`, `path`, `crypto` (`randomBytes` for the temporary name of the artifact), `lightningcss` (`transform` with `StyleSheet`, `Rule` and `Function` visitors and `analyzeDependencies`), and `@tailwindcss/node` (`compile` for dependencies only). `@tailwindcss/oxide` is not needed, because Rust compiles and scans outside the script.
- **Rust steps:** the Tailwind compile at uniwind's own Tailwind version, with uniwind's scan sources (the entry's directory `**/*` + `@source`; part 5a's web rule is `app/`, `lib/`, `packages/`) and no `optimize`; the module text and the SHA-256 fingerprint.
- **Resolver rules:**
  - `react-native` → `uniwind/components`;
  - a file in `react-native/Libraries` named as one of the 22 components → `uniwind/components/<Name>`;
  - React Native's own imports are not redirected, except in `Animated/components/`; uniwind's own imports are never redirected;
  - the CSS entry → the style module; any other `.css` → an empty module;
  - Metro's native conditions (`react-native`, `require`; spike 1).
- **No transform of app files.** There is no Babel or JSX transform for `className`.
- **Options:** `extraThemes`. uniwind's Metro options `polyfills.rem`, `isTV` and `debug` were not used.

## Can part 5a's web adapter be shared?
Yes, for most of it:
- `quickjs.rs` (the sandbox), the five shims, the host functions, `Uniwind::detect` and `themes()` (and the `extraThemes` key), and the artifact step can be shared. The artifact step is the same call with `fromMetroConfig(…, platform)` in place of `fromViteConfig`.
- `tailwind.rs`'s `Stylesheets` loader can be shared, with two parameters: the Tailwind version and the scan sources.

These parts are not shared:
- Web only: the CSS visitor with `$keep`/`rebuild`, `optimize`, the Vite targets, and the web resolve rules.
- Native only: the `compileNativeCSS` call, the module text and its fingerprint, the npm-form AST, and the native resolve rules.

**A risk for part 5a, not checked:** its `parse_css` uses plain `serde_json`. If uniwind's web visitor reads a token list, an `f32` or an infinite value, then the differences 1 to 3 can occur on web too. Part 5a's byte-equal test passed, so its fixture does not show them.

## What was NOT checked
- **Dev mode.** The transformer adds `require()` lines for imported stylesheets only in dev. `__reinit` skips an equal fingerprint only in `__DEV__`. Metro's graph patches, HMR of styles and the dts file were not checked.
- **uniwind features not on the screen:**
  - `ScopedTheme`, `ScopedVariables`, `useCSSVariable` and `updateCSSVariables`;
  - safe-area utilities (`updateInsets`);
  - the platform variants `ios:`, `android:` and `native:`;
  - `focus:`, data attributes, RTL and TV;
  - gradients, shadows, fonts and `rem`;
  - `withUniwind` on third-party components;
  - Tailwind plugins and `@config`.
- **Correction 1 beyond what this screen exercises.** The whitespace rule is a copy of alpha.67's code. It needs a test against the npm package on a large CSS corpus (all Tailwind utilities). An alternative is a Lightning CSS crate that matches uniwind's npm version, but one Cargo graph cannot hold alpha.67 and alpha.72 together.
- **A Tailwind 4.3.3 against 4.3.5 difference** (none on this screen).
- **Expo's transformer path** (`isExpoProject`), a real phone, Linux, and spike 1's `check-native.sh` with the changed `global.css`.
- **Timing of the pressed screenshot.** The screenshot is taken after the log shows `press in`. Both screenshots were looked at by the executor and show the pressed state.

## Problems met
- uniwind's artifact writer does not write when the file on disk is equal. The first adapter run therefore found "no artifact" after the Metro reference had written the file. The adapter now falls back to the disk file, and the stale-file test shows that the disk is not needed.
- Metro's `watchFolders` must also list the project root (else "global.css could not be resolved").
- In the `serde-content` form, an adjacently tagged enum's tag is a unit variant, and its newtype value is wrapped in a struct. The token-list pass must unwrap both.

## Consequence for part 5b
Part 5b needs no native rebuild and no fingerprint input for uniwind. These are its tasks:
1. **Share** part 5a's sandbox, shims, host functions, theme detection and artifact step. Make the Tailwind step take a version and scan sources, and read the version from uniwind's `@tailwindcss/node` dependency.
2. **npm-form CSS AST** (`serde-content`, f32 widening, infinity, the alpha.67 whitespace rule), with a corpus test against `lightningcss` npm at uniwind's version. Check part 5a's web path with the same form.
3. **Native style module**: `compileNativeCSS` in QuickJS, the module text and the SHA-256 fingerprint. The CSS entry becomes the module, and other CSS becomes empty.
4. **Resolver rules** (above), with a test that compares the redirects with the Metro reference generator.
5. **A reference test for each uniwind and Tailwind release**: the Metro reference generator (developer tool) and a byte-equal check of the module.
6. **Device test**: the Q6 screen and `q6-device.sh` (log assertions, Maestro, screenshots) in the 5b test runner.
7. **Dev mode**: stylesheet requires, the fingerprint skip, and a style reload with no app reload. This is not proved.

The design should record two facts:
- On native, uniwind's own `@tailwindcss/node` pins the Tailwind version (4.3.3 for uniwind 1.14.0). On web, the app's `@tailwindcss/vite` (4.3.5) is used. So the build has one Tailwind version for each platform.
- The adapter depends on uniwind's internal source layout (`src/bundler/...`) and on the npm Lightning CSS AST form.
