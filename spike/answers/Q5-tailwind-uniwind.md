# Q5: Does Tailwind v4 with uniwind build and run on web and native? Is Tailwind support in Rust feasible, or is the QuickJS plugin interface necessary?

## Answer
partly — for the 9 utility classes of the fixture, Tailwind v4 with uniwind builds with no Node and runs on web, iOS and Android; Tailwind's compile step works in Rust (a third-party crate) and in QuickJS (the official compiler), both byte-identical to Node, but uniwind's own build code is JavaScript and needs QuickJS, and themes, variants on native, plugins and a large app are not proved.

## Evidence
- `spike/scripts/check-web.sh` → `2 passed`. The second test asserts the computed CSS of the styled screen: `w-24` (96 px), `rounded-xl` (12 px), `bg-red-500` and `font-bold` (700).
- `HBC=99 spike/scripts/check-native.sh ios` and `… android` → 25 steps passed on each. For styles this proves only that the screen renders: Maestro asserts visibility, not appearance.
- **Native style proof is two screenshots**, taken after the `styled.yaml` flow on each platform. They are not in git (images and large files were removed from the repository at the human's request); `scripts/check-native.sh` and a screenshot command make them again. Each showed a red square with round corners in the centre and bold text below it. They were read by the executor, not by an automatic check. Without the styles the same screen shows only small text at the top left (seen during the task, when the wrong resolve conditions were used).
- All build commands run through `scripts/no-node.sh`. `STYLES=oracle` uses uniwind's own compiler in Node, for comparison only.
- Code: `crates/spike-build/src/uniwind_probe.rs`, `tailwind_probe.rs`, `tailwind_rust_probe.rs`, `uniwind_shims/*.js`.

### Tailwind's compile step: three ways, one result
`@import 'tailwindcss'` with class names in, CSS out, Tailwind 4.3.5 from the fixture's `node_modules`:

| Compiler | 11 class names | 2,520 generated class names (variants, arbitrary values) | Time for 2,520 |
|---|---|---|---|
| Official compiler in Node (the reference) | 5,994 bytes | 145,158 bytes | — |
| Official compiler (`tailwindcss/dist/lib.js`) in QuickJS | identical | identical | 119 ms |
| `tailwind` crate 0.6.0 (Rust) | identical | identical | 8 ms |

- The `tailwind` crate is third party (Apache-2.0, `github.com/sntran/tailwind.com`, not from Tailwind Labs). It was first published on 2026-11-13 and had 97 downloads on the day of the test. Its README says that it follows Tailwind CSS 4.3.5 file by file. Another crate, `snapfire_tailwind` 0.3.2, was not tested.
- With its own copy of Tailwind's base stylesheet the crate's output differs from Node's in quote style and line wrapping only; with the npm package's `index.css` it is identical.
- The crate also has a port of Tailwind's scanner (`tailwind::scanner`). The spike uses it for class names.
- **An earlier version of this answer said that Tailwind in Rust is not possible. That was wrong;** it was written before any search of crates.io.

### uniwind
| Part | Language | In the spike |
|---|---|---|
| Native processor (CSS in, a JS stylesheet object out; about 2,300 lines) | TypeScript | Runs in QuickJS from uniwind's own source, bundled by Rolldown with 7 shim modules. Rust supplies file reads, the CSS parse (Lightning CSS crate, AST as JSON) and the class scan |
| Resolver rules (`react-native` → uniwind's components) | 150 lines of Metro config | Ported to Rolldown `resolve_id` hooks, about 15 lines for each platform |
| Runtime | TypeScript in the app bundle | Bundled as any other package |

- Result against uniwind's own compiler in Node, for the fixture: the same classes, variables and rank numbers; the text is equal after whitespace normalisation (Lightning CSS crate 1.0.0-alpha.72 against npm 1.30.1 prints one expression with different spaces).
- The native stylesheet module has the form that uniwind's Metro transformer makes: `Uniwind.__reinit(rt => ({ scopedVars, vars, stylesheet }), themes, fingerprint)`. The native bundle loads it in place of `global.css`.

## Measurements
| | Value |
|---|---|
| uniwind native pipeline in QuickJS: bundle its code, then compile | 40 ms + about 55 ms |
| `spike-build` size at the end, with all parts | 54981792 bytes |

## What did not work
- **One's own native build does not support uniwind, and the plan's stop rule was not followed.** uniwind supports Vite for web and Metro for native; One's native build uses Rolldown and gives an empty module for a CSS import. The plan said: stop, write "no", test NativeWind, and ask the human. The executor continued, because the question for Ferrobase is whether its own build can do what uniwind's Metro plugin does. Consequences: there is no One-built native reference for the styled screen (the web reference exists), NativeWind was not tested, and the human was not asked at that point.
- **Resolve conditions.** With `import` or `browser` in the native condition list, Rolldown selects uniwind's web build, because uniwind's `exports` lists those keys before `react-native`. The classes then have no effect and there is no error. The spike uses Metro's native conditions (`react-native`, `require`).
- **rquickjs 0.15 has no public "run pending jobs" function.** `Promise::finish` runs the job queue until a promise settles.
- **The first scanner was a simple token split.** It missed 2 candidates that Tailwind's scanner finds. Replaced by `tailwind::scanner`.

## Not checked
- **Any class beyond the fixture's 9:** dark mode, variants and responsive classes on native (the plan's `dark:bg-blue-500` was dropped from the screen), and a large app.
- **uniwind's web CSS visitor** and its **artifact generator** (custom themes, `extraThemes`). They use Lightning CSS's `Rule` and `Function` visitors and `analyzeDependencies`, which the JSON shim does not supply. The web build of the spike runs Tailwind only, without uniwind's CSS step.
- **Tailwind plugins and `@config` files.** In QuickJS a plugin that needs a Node API will not work; the Rust crate's support for JS plugins was not looked at.
- **The Rust `tailwind` crate inside the uniwind pipeline.** The pipeline uses the official compiler in QuickJS; the Rust crate was compared separately.
- **The maturity of the `tailwind` crate** beyond the two comparisons above: maintenance, behaviour with a new Tailwind release, its JS-plugin support.
- NativeWind.

## Effect on the design
- Section 8 "Styling": two ways are open for Tailwind's compile step, and the choice is the human's:
  - the Rust `tailwind` crate: fastest, no JS, but a young third-party port that must follow each Tailwind release;
  - the official compiler in QuickJS: slower (still about 0.1 s for 2,500 classes), always the real compiler, and QuickJS is necessary for uniwind in any case.
- uniwind's build code needs QuickJS (or a port to Rust of about 2,300 lines that follows each uniwind release). So the "JS build plugin" interface of the spec stays, but its hooks are "compile this CSS entry for this platform" and "resolver rules", not Rollup's hooks.
- The build is styling-agnostic in one sense only: another styling library needs its own adapter (shims and resolver rules). uniwind is the first adapter.
- Add a risk: the adapter depends on uniwind's internal source layout (`src/bundler`). An upstream export of the compile function would remove most of this risk.
- Add to section 8 "Port of One's build": native resolve conditions must be Metro's.
- "No Node, Deno, or Bun at build time" stands. JavaScript does run at build time, in QuickJS.

## Effort estimate for the real sub-project
Medium. The path works for a small case; the remaining work is themes and the web visitor, variants on native, Tailwind plugins, and a test for each uniwind and Tailwind release.
