# Build pipeline, part 5a: production web build: design

Date: 2026-12-01
Status: draft for review
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 8. Builds on the thin slice (`crates/ferrobase-build`).

## 1. Goal

`ferrobase build` writes a complete, production-quality web build of an app: every route, code split by route, minified, with hashed assets, plain CSS, Tailwind with the uniwind adapter, env values, tsconfig paths and source maps. `ferrobase serve --prebuilt <dir>` serves that build with no build at start.

The thin slice builds one small example. Part 5a makes the web build correct for a real multi-screen app and gives numbers for time and memory.

## 2. The parts of sub-project 5

| Part | Contents | Depends on |
|---|---|---|
| 5a | Production web build (this document) | thin slice |
| 5b | Native bundles: React Native transforms, block-scope lowering, Hermes bytecode, bundles for each (platform, fingerprint), uniwind on native | 5a, and a native spike |
| 5c | OTA: One.Updates format, fingerprint, run-time update URL, "the connected server's bundle wins", channels, rollback | 5b, and a native spike |
| 5d | Web dev mode: `ferrobase dev`, file watch, incremental rebuild, React Fast Refresh | 5a |
| 5e | Native dev mode | 5b, 5d |

A short native spike (view-config codegen, One's `node_modules` patches without One's build, the two launcher changes for updates) runs before the plans for 5b and 5c. It is not part of 5a.

## 3. Not in part 5a

- Native bundles and anything that needs a phone or a simulator.
- Dev mode. `serve` keeps its full build at start for development and tests.
- React Compiler. It is step 4 of the design's pipeline; it moves to its own small part after 5a, because it adds a second Oxc version and a separate parse and print step, and nothing in 5a depends on it.
- A build of tinycld. The proof app is a generated fixture (section 9). A port of tinycld is separate work.
- CSS modules, Sass, PostCSS plugins, Tailwind plugins.
- One's `use dom`, route preloads, server-side rendering and API routes. The output is a single-page app.
- The package system: the route tree and registry come from the app directory and its `packages/` directories as they are on disk, not from installed package manifests (sub-project 4).
- Work that belongs to the data, sync or client-adapter code. Part 5a does not edit `crates/ferrobase-data`, `crates/ferrobase-sync`, `crates/ferrobase-migrate`, `client/src/collection.ts` or `client/src/connection.ts`, so that it merges with the data-core branches without conflicts.

## 4. Inputs and outputs

### Input

An app directory, as in the thin slice: `app/` (One's file routes), `packages/<name>/`, `package.json`, `node_modules/`, `tsconfig.json`, optional `.env` files, optional `global.css`.

### Output directory

```
<out>/
    index.html
    assets/
        entry-<hash>.js            the app shell
        route-<name>-<hash>.js     one chunk for each route file
        chunk-<hash>.js            shared chunks
        <name>-<hash>.css
        <name>-<hash>.<ext>        images, fonts
    build.json                     the manifest (below)
    assets/<file>.map              source maps, only with `ferrobase serve --source-maps`
```

`build.json`:

```json
{
    "formatVersion": 1,
    "buildId": "<sha256 of the inputs>",
    "entry": "assets/entry-ab12.js",
    "styles": ["assets/app-cd34.css"],
    "routes": { "/": "assets/route-index-ef56.js", "/notes/[id]": "assets/route-notes-id-0a1b.js" },
    "files": { "assets/entry-ab12.js": { "bytes": 123456, "sha256": "..." } }
}
```

- Every file name under `assets/` has a content hash. The same inputs give the same bytes and the same names on every machine (no timestamps, no absolute paths, a fixed order).
- `buildId` is a SHA-256 over the Ferrobase build-pipeline version, the version of the build crate, the options that change the output (`minify` and the source-map mode, not the map directory), the public env values, and the path and SHA-256 of every output file except `build.json`. It follows the content of the output, not a list of input files: a list of inputs must name every file that a build reads (a source, a lock file, a package of `node_modules`, a `.env`, a font), and one that it misses would give two different builds one id. Equal outputs have equal ids, so a change of the lock file that changes no output does not change the id. It depends on no absolute path, no time and no machine. Part 5c uses the same idea for native bundle ids.
- `files` lists every file of the output except `build.json`: `index.html`, everything under `assets/`, every copied `public/` file, and the source maps when they are in the output (`serve --source-maps`). `routes` has one entry for each route file of the app, layouts included, keyed by One's route key.
- Source maps of `--source-maps <dir>` are not in the output directory and not in `files`; the directory is replaced as a whole as the output is.

### Serving

One static handler serves both cases. At start `serve` has a verified manifest (`read_manifest`: its own build in `<data>/web`, or the `--prebuilt` directory) and builds an in-memory index from it. The handler serves **only** paths that the manifest lists; a request path is looked up in the index and never joined to a directory (so `..`, encoded slashes, a NUL byte, a backslash, `//` and `/build.json` are 404). `build.json` is not served.

- `ferrobase serve --prebuilt <dir>` reads and verifies `build.json` (a format version that it does not know, a changed, missing or unlisted file, or a hostile path stops the start with the manifest error and a non-zero exit code; there is no fallback to a build), does no web build, and writes nothing in the directory. **It covers the web output only**: `--app` is still required, because the schema and the server bundle are built from the app at start. `--prebuilt` and `--source-maps` together are a usage error.
- Files are held in memory when their total size is at most 64 MiB (the 300-route output is about 1.3 MB), so serving does not depend on the directory after the start (each file is re-hashed when it is read). Above the limit, each request reads the file and checks its size and SHA-256 against the manifest first (a changed file is a 500, never changed bytes).
- Headers: files under `assets/` get `Cache-Control: public, max-age=31536000, immutable`; `index.html`, the SPA fallback and the copied `public/` files get `no-cache`. Every file has a strong `ETag` (its SHA-256, quoted); `If-None-Match` gives 304 with no body; `HEAD` works. Every static response has `X-Content-Type-Options: nosniff`. `Content-Type` comes from a fixed table by extension (text types with `charset=utf-8`; unknown: `application/octet-stream`). No `Range` support: a range request gets 200 with the whole file, and there is no `Accept-Ranges`. No compression layer and no precompressed files yet (later work; the 300-route output is about 1.3 MB raw). No `Content-Security-Policy` yet (later part).
- Fallback: a GET or HEAD for a path that is not a file, not `/ws`, and not One's preload pattern gets `index.html` with 200 when the path is not under `assets/`, its last part has no extension, and the request accepts HTML (`Accept` has `text/html`, `application/xhtml+xml`, `text/*` or `*/*`, or is absent). Otherwise it is 404: a missing `/assets/x.js` or `/foo.png` is never `index.html`.
- One's preload requests (`/assets/…_<digits>_preload.js`, `…_<digits>_preload_css.js`, `…_vxrn_loader.js`) are answered by `ferrobase serve` by pattern, with One's stub modules: their names hold the link's URL and a key that One's client makes at run time, so no build can write them. A plain static file server of a prebuilt directory answers 404 for them, and the page then logs console errors, so a prebuilt directory must be served by `ferrobase serve --prebuilt`.
- At start, one info line: the build id, the number of files, and the source (`built now` or `prebuilt <dir>`). The ready line has `buildId`.
- `serve` builds at start with no source maps; `--source-maps` serves them (see step 8).

## 5. Build steps

1. **Routes.** Walk `app/` by One's file-route rules: `index`, nested directories, `[param]`, `[...rest]`, `_layout`, route groups `(name)`, `+not-found`, `.web` platform files, render-mode suffixes. Every `.ts` and `.tsx` file under `app/` is a route, as in One. `+api` files, `_middleware` files and a root `+html` file are ignored with a warning. The build generates the route table that One's router reads at start, with one dynamic `import()` for each route file, so that each route is its own chunk. Two files that One's router cannot hold together (one route with two extensions or render-mode suffixes; a page beside a directory of the same name with an index page or a layout) and an import of server code (`packages/<name>/server.ts` or `ferrobase:server`) from app code are build errors. Two files that One accepts for the same URLs (one name in two groups, `[id]` beside `[slug]`) and a route file with no component are warnings. The rules, with the One source line of each, are in `crates/ferrobase-build/src/routes.rs`.
   - A route that imports a package's `schema.ts` (for its collection handles) ships the schema builder and the rule functions, with their literals, to the browser: access rules are not hidden from users. The server checks them, so they must not hold secrets.
2. **Resolve.** Platform files for web (`.web.tsx` before `.tsx`); the `browser` and `import` conditions; `compilerOptions.paths` and `baseUrl` from `tsconfig.json`; the uniwind resolver rule (`react-native` resolves to uniwind's components where uniwind asks for it, step 5).
3. **Transform.** TypeScript and JSX with Oxc inside Rolldown, with the automatic JSX runtime and production mode.
4. **Env values.** `process.env.NODE_ENV` and `import.meta.env.MODE` are `production`. From `.env`, `.env.production` and the process environment, only names that start with `FERROBASE_PUBLIC_` are defined in the bundle, as `process.env.<NAME>` and `import.meta.env.<NAME>`. Any other `process.env.X` in app code is `undefined`, and the build prints one warning for each such name with its file. A value is never read from `.env.local` in a production build.
5. **Styles.**
   - A plain `.css` import (`import './global.css'`, from an app module or from a package in `node_modules`) is bundled and minified with Lightning CSS. Rolldown has no CSS support at the pinned version, so the web plugin takes each CSS import out of the JS graph and records the file. Part 5a writes **one stylesheet for the whole app**, `assets/app-<hash>.css`, linked from `index.html` with `<link rel="stylesheet">` before the entry script; an app with no CSS import gets no stylesheet and no link. Per-route CSS chunks are not part of 5a; a later part can split the file.
   - The order is the import order, which does not depend on the file system: a depth-first walk of the static imports from the entry, then from each route file in route order (the order of the route table); a file counts at its first place. `@import` is resolved by Lightning CSS, for relative files and for package files (`@import "some-pkg/styles.css"`, resolved from the importing file through `node_modules`, with `exports` and the `style` condition); a remote `@import` stays; a file that two `@import`s reach is in the output once, at its last place (as in Lightning CSS and esbuild).
   - Targets are one constant in `css.rs` (`TARGETS`): Chrome, Edge, Firefox and Opera 120/120/120/106, Safari and iOS Safari 17, Android 120, Samsung Internet 23. The JS build sets no target, so this is the only floor. Vendor prefixes and syntax lowering follow it; whitespace is removed when the build minifies. A syntax error is a build error with the file, line and column, never a dropped rule.
   - `url()`: a relative URL is resolved from the CSS file that holds it (also in an `@import`ed file), the target is copied to `assets/<name>-<hash>.<ext>` and the URL becomes `/assets/...` (a `?query` or `#fragment` stays). `http:`, `https:`, `//`, `data:`, `#fragment` and root-absolute paths (`/logo.png`: a file of `public/`) stay as they are. A missing target, a directory, a type outside the asset list below, and a target outside the app directory that is not in a `node_modules` package are build errors with the CSS file and line. The same rule bounds `@import`.
   - Not supported in this version, each a build error that names the importer: CSS modules (`*.module.css`), `.scss`, `.sass`, `.less`, `.styl`, and the `?inline` and `?raw` forms. `import url from './x.css?url'` gives the hashed URL of the file as it is.
   - Tailwind v4: a CSS file that the app imports and that has `@import "tailwindcss"` is a Tailwind entry. The Rust `tailwind` crate (0.6.1) compiles it; the `tailwind-scanner` crate finds the class names; Lightning CSS does `optimize` with the options of `@tailwindcss/node`. No JavaScript runs for plain Tailwind. The compiled CSS takes the place of the entry file in the one stylesheet; `url()` and minification then apply to it as to any CSS file (`crates/ferrobase-build/src/tailwind.rs`).
   - The class scan reads `app/`, `lib/` and `packages/` of the app, and each path that an `@source` of the entry names. `node_modules` is scanned only where an `@source` names it. `@import "tailwindcss" source(none)` removes the three default directories; `source("<dir>")` replaces them. A source outside the app directory is a build error. The class list is sorted. (Tailwind's own default, all files below the CSS file, is not used.)
   - `@plugin` and `@config` are build errors in this version: they run a package's JavaScript.
   - The installed `tailwindcss` must be 4.3.5 and, with uniwind, `uniwind` must be 1.14.0: the adapter uses uniwind's internal source files. Another version is a build error that names the installed and the supported version.
   - uniwind on web (`crates/ferrobase-build/src/uniwind.rs`): it is on when the app's `package.json` lists `uniwind` in `dependencies` or `devDependencies`. Its options come from the `uniwind` key of the same file: `{"extraThemes": ["ocean", "forest"]}` is the only option (theme names: a letter, then letters, digits, `-`, `_`). The CSS entry is the one imported CSS file with `@import "uniwind"`; no such file, two such files, or such a file in an app that does not list uniwind are build errors. An app without uniwind and Tailwind (the example) does no Tailwind work and starts no QuickJS run. `vite.config.ts` is not read.
   - uniwind's own build code makes its theme artifact (`uniwind.css`) in QuickJS, bundled by Rolldown from `node_modules/uniwind/src`, with a 30-second limit for the whole run, 64 MiB of memory, no clock, no random source, no `eval`. Its host functions: file reads inside the app (not its hidden files) and its `node_modules` packages only, writes to memory only (16 MiB at most, never to disk), the Lightning CSS parse, the list of stylesheets that Tailwind's compile loads, and console lines (they become build warnings). `process.cwd()` is the app directory, `process.pid` is 1, `crypto.randomBytes` gives zeros (uniwind names a temporary file with it, in memory). Tailwind then compiles the entry in Rust; uniwind's CSS visitor runs in QuickJS on the Lightning CSS AST (only the rules that a visitor returns come back through JSON); Lightning CSS minifies with Vite's targets.
   - uniwind's resolver rule on web, as its Vite plugin: `react-native` is `uniwind/dist/module/components/web/index.js`, except for imports from uniwind's own `dist`, where it is `react-native-web`; react-native-web's `./createOrderedCSSStyleSheet` is uniwind's version of that file. uniwind's `config.js` gets `;Uniwind.__reinit(() => ({}), ['light', 'dark', <themes>])` appended, so that `Uniwind.setTheme` accepts the app's themes at run time. uniwind's `.d.ts` file of theme names is not written: it is for the editor, not the build.
   - A check (`crates/ferrobase-build/tests/tailwind.rs`) compares the adapter's CSS for `tests/fixture-uniwind` with the CSS that uniwind's own Vite plugin writes, byte for byte, minified and not. The fixture has light, dark and two themes of its own, system dark mode, theme, hover, active and breakpoint variants, and uniwind's four CSS functions. The expected files are checked in; `tools/regenerate-uniwind-expected.mjs` regenerates them with Node (a development tool, not part of the build or of a test). `e2e/uniwind.spec.ts` checks the classes, the themes, dark mode and the variants in a browser.
6. **Assets.** An import of an image, font, media file or PDF is copied to `assets/<name>-<hash>.<ext>` and the import is its absolute URL (`import logo from './logo.png'` is `"/assets/logo-<hash>.png"`; `?url` is the same). The types are `png jpg jpeg gif webp avif svg ico`, `woff woff2 ttf otf eot`, `mp4 webm mp3 wav ogg` and `pdf`; any other type that is not code, JSON, text or CSS is a build error that names it. `<hash>` is the first 16 hex characters of the SHA-256 of the bytes: one file imported from several places (or the same bytes under two paths) is one output file, and two different files with one base name get two names. The base name keeps only `[A-Za-z0-9._-]`. SVG is copied as it is; an SVG that the browser opens directly from the app's origin can run script, so an app must not serve user-made SVG from its own origin.
   - One read rule (`crates/ferrobase-build/src/sources.rs`) covers every file whose bytes the build copies or inlines: an asset import, `?url`, `.json` and `.txt` modules, a CSS `@import`, a CSS `url()` target, and the reads of build code. The path is made canonical; from app code it must be inside the app and not under `node_modules`; from a package file it must be inside that package's root; by a package name (`pkg/logo.png`) it must be inside that package's root. The type of a file is judged on the canonical target, so a symlink cannot rename a file. A refusal is a build error that names the importer and the path relative to the app, never an absolute path. A CSS import with a query other than `?url` is a build error.
   - `public/`: every file under `<app>/public/` is copied to the output root with the same relative path and no hash (`public/favicon.ico` is `/favicon.ico`), in sorted order. Names that start with a dot are skipped with no warning, except `.well-known/` in the root of `public/` (app links need it). These are errors that name both sides: a path under `assets/` or `maps/`, `index.html` or `build.json` (case-insensitive), two paths that differ only by case, and any symlink under `public/` (also `public` itself): the build never follows one, so it cannot copy a file from outside the app.
7. **Bundle.** Rolldown, ES module output, code splitting by route, shared chunks, minify, tree shaking. A missing export or an unresolved import in app code is an error that names the file; inside `node_modules` a missing export stays a warning (thin slice rule).
8. **Source maps.** With `--source-maps <dir>`, a map for each `.js` and `.css` file is written to that directory, and the files have no `sourceMappingURL` comment. Without the flag, no maps are written. `serve` builds at start with no maps either; `serve --source-maps` serves them at `/assets/*.map` and lists them in the manifest. A served map holds the source text of every bundled client module (`sourcesContent`), so that text becomes public: the flag is for development and tests.
9. **Write.** The output directory is written to a temporary directory beside it and then moved into place, so that a failed build leaves the old build untouched.

## 6. No module cache in part 5a

Part 5a has no module cache and no cache option: `BuildOptions` and `ferrobase build` have none. The cache moves to part 5d (web dev mode), for these reasons (Task 1, Fact B; release build, macOS arm64, median of 5):

- The `rolldown` crate (1.3.2) has no disk cache. Its only seam for a caller is the `load` hook, which lets a plugin give a module already transformed. That skips only the TypeScript and JSX transform. It saves about 23 % (3.4 ms of 14.9 ms) for 300 TSX modules; parse, link, minify and write still run for every module.
- A build of 300 modules takes about 15 ms (27.9 ms for the first build in a process). The web build of the example app (a real One app with `node_modules`) takes 177 ms, and most of that is in `node_modules`, where no TypeScript transform runs. A cache has little to save.
- A cache at the `load` seam changes the output: Rolldown inlines the members of a TypeScript `enum` into other modules only when it transforms the enum's own module.
- `Bundler::incremental_write` does the real work of a rebuild (about 55 % of a build), but it keeps the module graph in the memory of one process. It helps a long-running dev engine, not a new `build` process. That is part 5d.

A cache would also need an invalidation rule for the build pipeline, the options and the environment, a size limit and safe use by two builds at once. It is not worth that cost for the gain above.

## 7. Limits and build resources

- One web build at a time for each server; a second request waits.
- `--max-memory <MB>` for `build` (default: no limit). The plan measures peak memory on the proof app and the docs state a minimum server size.
- A build has a time limit (default 10 minutes) and stops with an error that says which step was running.

## 8. Errors and output of `ferrobase build`

- Exit 0 and one line on stdout with the output path; `--json` prints `build.json`'s content plus `durationMs` and `peakMemoryBytes`.
- Exit 1 on an error; each error names a file relative to the app, a line and column when known, and the reason, once. Warnings go to stderr.
- A build never executes code from `node_modules` on the host: no plugin, no config file, no postinstall output. The only JavaScript that runs is uniwind's build code and the app's schema and server bundles, each in QuickJS with limits.
- `vite.config.ts` in an app is not read. If it exists, the build prints one note that says so.

## 9. Proof app and numbers

- A generator in the test support writes a fixture app with N route files (default 300), nested layouts, route groups, dynamic segments, 20 shared components, Tailwind classes, images and one package under `packages/`. It is deterministic.
- A CI job builds the 300-route fixture on the three targets and prints: build time (cold: each build is a new process), peak memory, the count and total size of chunks, the size of the entry chunk. The job fails on an error, not on a number; the numbers go into the README.
- Browser tests (Playwright) on a 12-route fixture: every route kind loads by direct URL and by client-side navigation; a route's chunk is fetched only when the route is opened; a 404 route; an image and a font load; Tailwind classes, a theme and dark mode apply; `FERROBASE_PUBLIC_` values are in the page and a secret is not in any file of the output.
- The example app and its six browser tests keep passing, on the build-at-start path and on the `--prebuilt` path.

## 10. Decisions made in this spec

| Decision | Reason |
|---|---|
| The proof app is a generated fixture | A port of tinycld is large work of its own; a generated app gives the route count and the numbers. |
| React Compiler is not in 5a | It needs its own parse and print step with a second Oxc version; nothing in 5a depends on it. |
| One public prefix for env values | A secret cannot reach a bundle by a naming mistake, and the rule is easy to audit. |
| Source maps are never referenced from production files | A production site does not publish its source by default. |
| `serve --prebuilt` | A production start must not depend on a build that can fail or take minutes. |
| The output is written beside its target and moved | A failed build leaves the old build in place. |
| No module cache in 5a; it moves to 5d | The only seam of the `rolldown` crate saves about 23 % of a 15 ms build and changes the output for enums; the real saving (`incremental_write`) lives in one process, so it belongs to dev mode. |

## 11. Open risks

1. **One's router and code splitting.** One's router may expect its own generated route manifest form. The plan's first task reads One 2.24's router entry and proves one lazy route in a browser before the rest is planned in detail.
   - **Proved (Task 1):** One's router takes a plain object: the key is `/app/<file path>` (for example `/app/notes/[id].tsx`), the value is a function that returns `import(<file>)`. Layouts and pages take the same form. One's own Vite build makes this object with a lazy `import.meta.glob` (not eager): `one/src/vite/plugins/virtualEntryPlugin.ts`, about line 318; `createApp` declares `routes: Record<string, () => Promise<unknown>>` (`one/src/createApp.tsx`, line 33). The router calls a loader only when it renders that route; a pending import suspends the route (`one/src/router/useViteRoutes.tsx`, `resolve`, lines 248 to 356; `one/src/router/getRoutes.ts`, `loadRoute`, line 142). At start, an SPA loads only the root layout (`one/src/createApp.tsx`, line 276).
   - **Proved (Task 1):** the thin slice's entry already has this form: `entry_code` in `crates/ferrobase-build/src/web.rs` writes one `() => import(...)` for each route file. Rolldown makes each route file its own chunk; the entry chunk has no route code. `crates/ferrobase-build/tests/facts.rs` checks this for 5 route files, and `e2e/routes.spec.ts` checks it in a browser: the `[id]` chunk loads only when a link opens `/notes/7`, a direct load of `/notes/7` shows both layouts and the param, and the console has no error. Task 1's test server answered One's three preload paths (below) with stub modules itself; `ferrobase serve` answered them with 404 until Task 2. No change to the route table is necessary.
   - **Done (Task 2):** `crates/ferrobase-build/src/routes.rs` scans the routes by One's rules and writes the table. The chunks are `entry-<hash>.js`, `route-<name>-<hash>.js` (named through the `rolldown` crate's `chunk_filenames` function, from the chunk's facade module) and `chunk-<hash>.js`. The preload file names hold the URL of the link and a key that One's client makes at random at start (`one/src/constants.ts`, line 37), so a build cannot write them: `ferrobase serve` answers a missing `/assets/…_<digits>_preload.js`, `…_<digits>_preload_css.js` or `…_vxrn_loader.js` with One's stub modules (`ferrobase_build::one_artifact_stub`). `e2e/routes.spec.ts` now runs the release binary on the route fixture, with no stub of its own: each preload request gets 200 with a JavaScript type, and a link click and a direct load of each route kind give no console error and no failed request.
   - **Found (Task 1):** before a link opens a route, One's client asks for three files that an SPA build does not have: `/assets/<route>_<key>_preload.js`, `<route>_<key>_preload_css.js` and `<route>_<key>_vxrn_loader.js` (`one/src/router/router.ts`, `doPreload`, line 895). One's own server answers each with a small 200 module when the file does not exist (`one/src/server/oneServe.ts`, from line 1003). With a 404, the page logs console errors. One's preload also loads every route whose path is a prefix of the target, so `notes/index.tsx` comes with `/notes/7`.
   - **Consequence for Task 2 (routes):** keep the route table as it is; give each route chunk its name (`route-<name>-<hash>.js`) and list it in `build.json`. `ferrobase serve` must answer the three preload paths as One's server does (empty module, `export default Promise.resolve()`, `export function loader() { return undefined }`), or the build must write those files. The 12-route browser test must assert "no console error" with a link click.
2. **The cache seam** (section 6: the cache moved to part 5d).
   - **Proved (Task 1):** a plugin's `load` hook can give a module as JavaScript with a source map and `module_type: Js`. Rolldown then skips only its TypeScript and JSX transform (`rolldown` 1.3.2, `src/utils/pre_process_ecma_ast.rs`, step 3). It still parses the code, runs the defines, the dead-code pass, the scan, the link, the minify and the write for every module. `facts.rs` checks that TypeScript in such a module is a parse error.
   - **Proved (Task 1):** the crate has no disk cache. It has an in-process incremental build: `Bundler::incremental_write(ScanMode::Partial(changed))`, behind the crate feature `experimental` and the option `experimental.incremental_build` (`src/bundler/impl_bundler_incremental_build.rs`). `rolldown_dev`'s engine uses it. It keeps the module graph of the last build in the `Bundler`, so it does not help a new process.
   - **Measured (Task 1, release, macOS arm64, median of 5; `cargo test --release -p ferrobase-build --test facts -- --ignored --nocapture`):** 300 TSX modules and `react`, minified. Cold (first build in the process) 27.9 ms. Second build with a new `Bundler` 14.9 ms. `incremental_write` with no change 8.2 ms (55 %), with one changed file 8.8 ms (59 %). Oxc's transform of all 300 modules alone, on one thread, 3.8 ms (26 %). A build where a plugin serves every app module already transformed 11.5 ms (77 %): the transform-level cache saves about 23 %, 3.4 ms. For scale, the web build of the 5-route One fixture takes 43.0 ms; most of it is `node_modules`, where no TypeScript transform runs.
   - **Refuted (Task 1):** "the cached build writes the same bytes". Rolldown inlines a TypeScript `enum`'s members into the modules that use them only when it transforms the enum's module itself. A module served as JavaScript keeps the enum object, and the output differs (still correct). Without an enum the output is the same. `facts.rs` checks both cases.
   - **Consequence for Task 9 (cache):** the seam is the `load` hook, and it saves about 23 % of a build that already takes about 15 ms for 300 modules; the rest of the cost is in parse, link, minify and write. No `load`-hook seam reaches them; `incremental_write` does, in process only, so it belongs to dev mode (part 5d). The 15 ms figure is for a synthetic input of 300 modules on one machine; pre-transformed modules save about 23 % of the app-module part, and less of a real build, where most modules are in `node_modules`. A disk cache at this seam is not worth its complexity in 5a, and it changes the output for enums unless enum modules are excluded. **Decision:** part 5a has no disk module cache. **Done (Task 9):** section 6 says so, the cache option and the warm-cache numbers are out of the design, and `BuildOptions` and the command have no cache option. Measured on the example app (release binary, macOS arm64, new process each run, 5 runs): the web build step takes 158, 170, 177, 178 and 179 ms (median 177 ms); the whole `ferrobase build` command (schemas, server code and web) takes 193, 207, 208, 230 ms and, with a cold file cache, 741 ms (median 208 ms). The 300-route fixture is Task 11's: its numbers go into the README.
3. **uniwind themes on web** were not proved in the spike.
   - **Proved (Task 1):** with uniwind 1.14.0 and Tailwind 4.3.5 (the spike's versions), uniwind's own build code in QuickJS gives the same web CSS, byte for byte, as a Vite 8.4 production build with `@tailwindcss/vite` and `uniwind({ extraThemes })`, minified and not minified. The fixture (`crates/ferrobase-build/tests/fixture-uniwind`) has light, dark, two themes of its own, dark mode by system setting, and classes with theme, hover, active and breakpoint variants. The expected files come from `tools/regenerate-uniwind-expected.mjs`. The test adapter is `crates/ferrobase-build/tests/support/uniwind`.
   - What uniwind's Vite plugin does for themes on web (`uniwind/src/bundler/adapters/vite/vite.ts`): `buildStart` writes `node_modules/uniwind/uniwind.css` (`buildCSS`: the theme variants from the `@variant <theme>` blocks of the CSS entry, scanned with Lightning CSS and `@tailwindcss/node`); `@tailwindcss/vite` compiles the CSS entry (which imports that file) and optimizes it with Lightning CSS; Vite's Lightning CSS step runs uniwind's CSS visitor (`Rule` for `layer-block` and `style`, `Function`, `StyleSheet`), which turns theme rules into `.theme` classes and `@scope` rules; Vite minifies. The plugin also appends `Uniwind.__reinit(() => ({}), [themes])` to uniwind's `config.js` in the JS bundle, and aliases `react-native` to uniwind's components.
   - What the adapter replaces: `fs` (`readFileSync`, `existsSync`, `promises.readFile`, and `writeFileSync`/`renameSync`/`rmSync` of the artifact, kept in memory), `path`, `crypto.randomBytes`, `process.cwd`/`pid`, `Buffer.from`, `console`; the `lightningcss` native binding (Rust's `lightningcss` crate parses and prints; the AST goes to QuickJS as JSON, and a JS walk calls uniwind's visitors as the npm package does); `@tailwindcss/node` (`compile`, with Tailwind's own compiler from `node_modules/tailwindcss` in QuickJS and stylesheet paths from Rust; `optimize`, done by the crate with Tailwind's options); `@tailwindcss/oxide` (the scanner, from the `tailwind-scanner` crate).
   - Three details were necessary for equal bytes: only the rules that a visitor returns go back through JSON (the crate's JSON loses the integer form of a number token, so `50%` prints as `50.0%`); a JSON number must not reach the crate through `serde_json` with `arbitrary_precision`, which the workspace turns on (it breaks the untagged `CssColor`); Vite's targets (`chrome 111, edge 111, firefox 114, safari 16.4`) and Tailwind's targets and flags must be the same as theirs, and Vite adds a line end to the minified file.
   - **Consequence for Task 6 (uniwind):** the plan's path works; build the production adapter from the test adapter. Keep the comparison check, with one expected file for each pinned uniwind and Tailwind version. The test adapter runs Tailwind's compile step with Tailwind's own compiler in QuickJS; the `tailwind` crate in its place (the human's choice for the compile step) was not compared here.
   - **Decision (compile step):** Task 6 first compares the output of the Rust `tailwind` crate with the checked-in expected files of the uniwind fixture. If the bytes are equal, Task 6 uses the crate. If not, Task 6 uses Tailwind's own compiler in QuickJS, which Task 1 proved byte-equal.
   - **Not covered by Task 1, so Task 6 must add it:** uniwind's `Function` visitors (`pixelRatio`, `fontScale`, `hairlineWidth`, `platform-color`), with a fixture case for each; the `react-native` resolver alias to uniwind's components; and the JS `__reinit(themes)` transform of uniwind's `config.js`, if the web build needs it. Tailwind plugins and `@config` are also not covered.
   - **Outcome of the compile-step comparison (Task 6):** the Rust `tailwind` crate 0.6.1 (no default features: no JavaScript engine of its own), in the place of Tailwind's JS compiler in the whole adapter path, gives CSS that is **byte-equal** to both expected files (`web.css` and `web.unminified.css`). Production uses the crate; Tailwind's JS compiler is not bundled or run. `tests/tailwind.rs` keeps the comparison, so a later crate version is checked again.
   - **Done (Task 6):** uniwind's `Function` visitors (`hairlineWidth`, `pixelRatio`, `fontScale`, `platform-color`): the fixture has one utility for each, and the output is byte-equal to the Vite build (uniwind's `pixelRatio(24px)` gives `calc(24px*1px)`, which a browser drops; that is uniwind's output, kept as it is). The `react-native` rule and the `__reinit` suffix are in the web build (section 5); `tests/tailwind.rs` checks that the bundle has uniwind's components and its `createOrderedCSSStyleSheet`, and the `__reinit` call with the four themes; `e2e/uniwind.spec.ts` switches between the four themes at run time with no reload.
   - **Measured (Task 6, release, macOS arm64):** the Tailwind and uniwind step for the fixture takes 29 ms on the first run in a process (bundle of uniwind's build code, QuickJS, compile, visitor) and 16 ms on the second. The release binary grows from 35,773,856 to 49,963,136 bytes (the `tailwind` and `tailwind-scanner` crates, QuickJS in the build crate, `serde-content`).
   - **Still not covered:** Tailwind plugins and `@config` (build errors), `url()` in a stylesheet that the Tailwind entry `@import`s from another directory (Tailwind inlines the file and the URL is then resolved from the entry's directory; `@tailwindcss/node` rewrites such URLs), and uniwind's native build (part 5c).
4. **Lightning CSS and the `tailwind` crate versions** against Tailwind v4 output: the comparison check of section 5 is the guard.
