# native-modules (TinyCld G94 download to a file, G95 save dialog) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Ferrobase ships its own native modules in a new package `@ferrobase/native` (`native/`), built with Nitro at the version that One bundles, with a generator so that the next module is a small step. The first two modules: `FerrobaseDownload` (G94: URL + headers → a file, the bytes never pass through JS, progress, cancel) and `FerrobaseSave` (G95: the system save dialog: Android SAF "create document", iOS document picker export). The typed JS API is `@ferrobase/client/files`, with a web equivalent.

**Base:** origin/main 719b2e653. TinyCld pin b2088dee (Android API 37 emulator).

## Owner decisions (2026-12-23)
- Ferrobase ships its own native modules, with infrastructure for more.
- H1: **Nitro**, at the exact version One bundles (`react-native-nitro-modules` 0.37.1 from One's `bundledNativePackages`). No second Nitro copy. The generator and a CI check fail clearly when One's Nitro version and ours differ.
- H2: a separate package `@ferrobase/native`; the JS API is in `@ferrobase/client`.
- H3: PR CI builds native code only when `native/` (or its specs or the generator) changes; the daily run always builds it.
- S1 (controller): on a redirect to another origin (scheme + host + port), drop ALL headers that the caller gave; refuse a redirect from https to http; at most 10 redirects.
- S2 (controller): no cookies on either platform (iOS ephemeral session, Android no cookie jar). Callers send auth by a header or a signed URL. Documented.
- S3 (controller): native writes only below the app's cache and documents directories, plus the URI that the user picks in the save dialog. JS gives a file name and a directory kind, never a path.
- Devices: E2DB135D and emulator-5556 only when native-build does not use them; take `device_lock` of e2e-native; tell the controller before each device run. Never 68FA89CD or 4E4D9F43.
- No patch of One or of vendored code.

## Facts (checked on 719b2e653 and TinyCld's installed One 2.24.0)
- One does not cover G94 or G95. `OneFetch.start` (`one/src/platform/specs/OneFetch.nitro.ts`) gives each body chunk to JS (`onChunk: (chunk: ArrayBuffer) => void`): the cause of G94. `OneFileSystem` has no download. `OneDocumentPicker` has only `getDocument` (open).
- One's `react-native-config.cjs` lists `bundledNativePackages` = `@op-engineering/op-sqlite`, `react-native-nitro-image`, `react-native-nitro-modules`, `react-native-nitro-web-image`, resolved from One. One's `package.json`: dependency `react-native-nitro-modules` `0.37.1`, devDependency `nitrogen` `0.37.1`. One commits its nitrogen output (`one/nitrogen/generated/{android,ios,shared}`); the generated files have no version stamp.
- Autolinking is the stock RN community CLI through `one/react-native-config.cjs`: a direct dependency of the app with a root `*.podspec` links on iOS. On Android it links only with `android/build.gradle` (or a manifest) AND a `ReactPackage` class that the CLI finds (`@react-native-community/cli-config-android` `dependencyConfig`: no class gives `null`).
- `ferrobase fingerprint` (`crates/ferrobase-build/src/fingerprint.rs`) hashes each autolinked package: every file except the deny list (`denied`: a script `js jsx mjs cjs ts tsx mts cts map flow` that is no `codegenConfig` source, each `package.json`, Markdown, `LICENSE*`/`README*`/`COPYING*`/`CHANGELOG*`) and skipped names (hidden names, `node_modules`, build output). So `nitrogen/generated/**`, Kotlin, Swift, C++, CMake, podspec and Gradle files are inputs. `nitrogen/generated/shared/` (`.hpp`, `.cpp`, `.json`) is an input of both platforms; a `.cpp` or `.cmake` below `nitrogen/generated/android/` is also both (the top directory is `nitrogen`, not `android`). `*.nitro.ts` specs are TS and are no input while `native/package.json` has no `codegenConfig`; their generated output is. Also inputs of both platforms: `nitro.json`, `tsconfig.json`, `codegen/pnpm-lock.yaml`. The generator templates are in `tools/native-module-templates/`, outside the package (ruling N6), so a template is no input. A native change gives a new runtimeVersion, so OTA never sends JS to a binary with other native code.
- `@ferrobase/client` is private 0.0.0, not published; apps use `link:` (TinyCld `link:../ferrobase/client`, fixture `link:../../client`). `client/src/updates.native.ts` is the pattern for a `react-native`-condition file that client's own tsc does not check (`example/tsconfig.updates.json` checks it).
- `e2e-native/build-binaries.sh` already runs `generateCodegenArtifactsFromSchema` and (through `one prebuild`) pod install; the fixture builds One's own Nitro C++ and Swift.
- CI (`.github/workflows/ci.yml`) builds no native binary today; PR runs are Linux only; macOS (`macos-15`) runs on schedule and `workflow_dispatch`.
- Device harness: `e2e-native/run.sh`, `lib/lock.sh` (`device_lock`), load gate `FERROBASE_E2E_LOAD_MAX` (`lib/device-gate.sh`; its test is `lib/device-gate-test.sh`), Maestro flows in `e2e-native/maestro/`.

## The TinyCld Nitro race ("Failed to install Nitro: ReactApplicationContext.javaScriptContextHolder is null!")
- Where: `react-native-nitro-modules` 0.37.1 `android/.../NitroModules.kt` `install()` returns that text when `context.javaScriptContextHolder` is null. JS calls `install()` once for each JS runtime, at the first import of `NativeNitroModules` (`src/turbomodule/NativeNitroModules.ts:43-45`), and throws `Failed to install Nitro: …`.
- Cause: under bridgeless, the context's JS holder is null while the React host has no live instance. The dev server sent a reload by `/message` while the app was still in its start (G81, plan `docs/plans/2026-12-23-dev-fixes.md` Task 7). React Native tore down the instance, and the JS of the old start then called `install()`. The `[Worklets] JavaScript context is not available yet` twin has the same cause. Fixed in Ferrobase by PR #132 (merged, `native_sockets.rs` `starting`): no `/message` reload to an app that is still in its start.
- Our modules do not make it more likely: One already loads Nitro at every start (`one/src/platform/updates/index.native.ts:40` `NitroModules.hasHybridObject('OneUpdates')` at import; line 36 makes the object lazily; One's global `fetch` is also the Nitro `OneFetch`). Our hybrid objects register in our library's JNI `OnLoad` and are made lazily on the first API call. They add no second `install()` and no work in the start window. A second Nitro copy WOULD add a risk (Nitro's own "Nitro was installed twice" error, `NativeNitroModules.ts:26-31`, when the native and JS versions differ; with equal versions the second copy reuses the proxy, but its native part is a second Gradle project and pod), so Task 1 forbids it.

## Design
### Package layout (`native/`)
```
native/
    package.json          @ferrobase/native, private, 0.0.0, MIT; peerDependencies react-native 0.88.0,
                          react-native-nitro-modules 0.37.1 (exact); no dependencies; files of the exports map
    nitro.json            cxxNamespace ["ferrobase"], ios.iosModuleName FerrobaseNative, android.androidNamespace
                          ["ferrobase"], android.androidCxxLibName FerrobaseNative, one autolinking entry
                          ({ ios: swift, android: kotlin, implementationClassName }) for each module, ignorePaths
                          ["**/node_modules"]. nitrogen puts its fixed prefix before the namespace: Kotlin package
                          com.margelo.nitro.ferrobase, C++ margelo::nitro::ferrobase (as react-native-nitro-image:
                          ["image"] → com.margelo.nitro.image). `org.ferrobase.native` is not possible: `native` is a
                          Java keyword.
    FerrobaseNative.podspec   loads nitrogen/generated/ios/FerrobaseNative+autolinking.rb
    android/build.gradle (AGP namespace com.margelo.nitro.ferrobase; applies FerrobaseNative+autolinking.gradle),
    android/CMakeLists.txt (add_library FerrobaseNative; includes FerrobaseNative+autolinking.cmake),
    android/src/main/cpp/cpp-adapter.cpp (JNI_OnLoad → margelo::nitro::ferrobase::registerAllNatives())
    android/src/main/java/com/margelo/nitro/ferrobase/FerrobaseNativePackage.kt   a ReactPackage whose static init
                          calls the generated FerrobaseNativeOnLoad.initializeNative() (System.loadLibrary); without
                          it autolinking does not link the package on Android (nitro-image: NitroImagePackage.java)
    android/src/main/java/com/margelo/nitro/ferrobase/<module>/…   Kotlin
    ios/<module>/…        Swift
    src/specs/<Name>.nitro.ts     the Nitro specs
    src/index.ts          typed hybrid-object getters (lazy createHybridObject), apiVersion
    nitrogen/generated/   nitrogen output, COMMITTED (Nitro's convention, as One does)
    codegen/              its own package.json + pnpm-lock.yaml: nitrogen 0.37.1 and react-native-nitro-modules
                          0.37.1 (types for nitrogen and tsc). A sibling of src/, never an ancestor, so no bundle
                          resolves a module from it: no second Nitro copy in any app.
    scripts/new-module.mjs, scripts/check-nitro.mjs (+ tests, node:test)
    android/rules-test/   a JVM Gradle build of the pure Kotlin rules (*Rules.kt) with their tests (no Android SDK)
    ios/rules-test/       swiftc tests of the pure Swift rules (*Rules.swift), run.sh (no Xcode project)
    pnpm-workspace.yaml   verifyDepsBeforeRun: false, so that `pnpm --dir native run` installs nothing in native/
    README.md             how to add a module; licence note
```
- `react-native-nitro-modules` in an app resolves from One (hoisted). Gradle: `implementation project(':react-native-nitro-modules')`; podspec: `s.dependency 'NitroModules'`. Both names are those that autolinking gives One's bundled package.
- Ruling N1: nitrogen output is committed and CI checks that a fresh nitrogen run gives the same files. Cost if wrong: one CI step and a regenerate.
- Ruling N2: the JS getters live in `@ferrobase/native/src/index.ts`; `@ferrobase/client/files` wraps them. An app that imports `@ferrobase/client/files` on native and has no `@ferrobase/native` dependency gets a build error that names the dependency to add (Task 7). Cost if wrong: a moved import.
- Ruling N3: one package for all modules now. A module that needs a permission, an entitlement or an Info.plist key gets its own package from the same generator (`--package <dir>`). Cost if wrong: a moved directory.

### Nitro version rule (`scripts/check-nitro.mjs`)
Fails with a message that names each file and version when any differ: `native/package.json` peer `react-native-nitro-modules`; `native/codegen/package.json` and its lockfile `nitrogen` and `react-native-nitro-modules`; the app's installed `one/package.json` dependency `react-native-nitro-modules`; the installed `react-native-nitro-modules/package.json` version. It also fails when the app tree has more than one `react-native-nitro-modules` package directory, or when one is found under `native/` outside `codegen/`. Run by the generator first, by CI, and by `build-binaries.sh` before the native build (the fixture as the app).

### Modules
`FerrobaseDownload` (spec):
```ts
type DownloadDir = 'cache' | 'documents'  // a named alias, as every string union in One's specs
interface Header { name: string; value: string }
interface DownloadRequest { url: string; headers: Header[]; dir: DownloadDir; fileName: string;
  overwrite: boolean; maxBytes?: number }
interface DownloadResult { path: string; size: number; mimeType?: string; finalUrl: string }
interface FerrobaseDownload extends HybridObject<{ ios: 'swift'; android: 'kotlin' }> {
  readonly apiVersion: number
  start(id: number, request: DownloadRequest, onProgress: (received: number, total: number) => void): Promise<DownloadResult>
  cancel(id: number): void
}
```
- Name rule (S3): `fileName` is 1-255 bytes of UTF-8, not `.` or `..`, no `/`, `\`, NUL or control character, not the form of a part file; else `InvalidName`. The target is `<dir>/<fileName>`; an existing file without `overwrite` gives `Exists`.
- Bytes go to `<dir>/.<fileName>.<random 128-bit hex>.ferrobase-part` (created O_EXCL|O_NOFOLLOW, mode 0600), then an atomic rename. A running download holds an exclusive file lock on its part file. Cancel or error deletes the part file; the next `start` in that dir deletes each part file whose lock it can take (its owner is gone). No process-wide state.
- Redirects (S1): the platform does not follow them. Our code follows 301, 302, 303, 307, 308, at most 10 (`TooManyRedirects`). A new origin drops all caller headers. https → http gives `InsecureRedirect`. The method is GET, so 303 is the same as 302. A redirect to `file:` gives `InsecureRedirect` on Android and `Network` on iOS (URLSession refuses it before the delegate).
- Cookies (S2): none sent, none stored.
- Limits: `maxBytes` (an absent value means no limit) checked against `Content-Length` before the first byte and against the count while it writes (`TooLarge`). Free disk space smaller than `Content-Length` gives `NoSpace` before the first byte. The checks before the first byte apply only to an answer with no content coding.
- Content coding: the request sends `Accept-Encoding: identity` unless the caller sets it. The file holds the decoded body: `gzip` and `deflate` (zlib) are decoded; each other value (`br` too, or a list) gives `Network`. With a content coding the total is -1.
- Progress: native calls `onProgress` at most once per 256 KiB or each whole percent (when the total is known), and once at the end. No timer.
- Status other than 2xx gives `HttpStatus` with the code; the body is not kept.
- Android: an `OkHttpClient` from a fresh `OkHttpClient.Builder()` (O2; not `OkHttpClientProvider.createClient().newBuilder()`) (as One's `HybridOneFetch.kt:52-58`: `createClient()` applies the app's `OkHttpClientFactory`; `createClientBuilder()` does not, it is a bare builder with no timeouts) (OkHttp 4.9.2 in RN 0.88, which has `CookieJar.NO_COOKIES`) with `followRedirects(false)`, `followSslRedirects(false)`, `cookieJar(CookieJar.NO_COOKIES)`; the body is copied to disk in 64 KiB blocks on a worker thread (one executor of the module); cancel = `Call.cancel()`. Timeouts (ruling N7): connect 30 s, read (no byte for) 60 s, no limit on the whole download; iOS `timeoutIntervalForRequest` 60 s, no resource limit. Owner O2 (2026-12-23): a fresh `OkHttpClient.Builder()`: the system trust and the network security config apply; the app's `OkHttpClientFactory` (interceptors, certificate pinning) does NOT apply to `downloadToFile`. Task 10 documents that.
- iOS: `URLSession(configuration: .ephemeral)` with `httpCookieStorage = nil`, `httpShouldSetCookies = false`, `urlCache = nil`, a delegate that answers `willPerformHTTPRedirection` with our rule, `URLSessionDataTask` streaming to a `FileHandle` (so `maxBytes` is enforced while it writes), cancel = `task.cancel()`.
- Foreground only (ruling N4): no Android DownloadManager or WorkManager (DownloadManager sends headers on to redirects), no iOS background session. Cost if wrong: a later module.

`FerrobaseSave` (spec):
```ts
interface SaveRequest { path: string; suggestedName: string; mimeType: string }
interface SaveResult { saved: boolean; uri?: string }
interface FerrobaseSave extends HybridObject<{ ios: 'swift'; android: 'kotlin' }> {
  readonly apiVersion: number
  save(request: SaveRequest): Promise<SaveResult>
}
```
- `path` must be a file below the app's cache or documents directory (canonical path check; S3); else `InvalidPath`. One dialog at a time (`Busy`).
- Android: `Intent.ACTION_CREATE_DOCUMENT` with `CATEGORY_OPENABLE`, the type and `EXTRA_TITLE`, started from the current activity with an activity-result listener (as One's `HybridOneDocumentPicker.kt`: the class implements `ActivityEventListener`, `NitroModules.applicationContext?.addActivityEventListener(this)`, `currentActivity.startActivityForResult`); on a URI, a streamed native copy to `ContentResolver.openOutputStream(uri, "wt")`; a copy error deletes the new document (`DocumentsContract.deleteDocument`). When the activity stops while the dialog is open, the promise rejects with `Unsupported`; a later pick can leave an empty document.
- iOS: the file is first copied to a private temporary directory (0700) with the suggested name; then `UIDocumentPickerViewController(forExporting: [url], asCopy: true)` presented from the top view controller on the main thread; the delegate settles the promise; a cancel gives `saved: false`.

### JS API (`@ferrobase/client/files`)
```ts
downloadToFile(opts: { url: string; headers?: Record<string, string>; fileName: string;
  dir?: 'cache' | 'documents'; overwrite?: boolean; maxBytes?: number;
  onProgress?: (p: { received: number; total?: number }) => void; signal?: AbortSignal }): Promise<{ path: string; size: number; mimeType?: string }>
saveFile(opts: { path: string; suggestedName: string; mimeType: string }): Promise<{ saved: true; uri: string } | { saved: false }>
class FilesError extends Error { code: 'InvalidName' | 'InvalidPath' | 'Exists' | 'TooLarge' | 'NoSpace' | 'HttpStatus' | 'TooManyRedirects' | 'InsecureRedirect' | 'Aborted' | 'Busy' | 'Network' | 'Io' | 'InvalidRequest' | 'NotLinked' | 'ApiVersion' | 'Unsupported'; status?: number }
```
- `files-native-core.ts` (with the getters of `@ferrobase/native` from `files.native.ts`): maps `signal` to `cancel(id)` (an already aborted signal never starts), checks `apiVersion` (a mismatch gives `ApiVersion`: a dev binary that the dev server gives newer JS), and maps native error text `<Code>: <message>` to `FilesError`.
- `files.ts` (web): `downloadToFile` streams `fetch` (`credentials: 'omit'`; with any caller header `redirect: 'error'`, so any redirect fails with Network, because a browser sends caller headers other than Authorization again on a cross-origin redirect; with no header `redirect: 'follow'`. So with headers a same-origin redirect also fails on the web, and native keeps headers on a same-origin redirect) into OPFS when `FileSystemFileHandle.prototype.createWritable` exists, and gives `path` = `opfs:<dir>/<fileName>`; otherwise `Unsupported` (ruling N5: no in-memory fallback, because it brings back the G94 failure; cost if wrong: an old Safari user gets a clear error). `saveFile` uses `showSaveFilePicker` and a streamed copy where it exists, else an `<a download>` of the OPFS `File` (disk-backed, no copy into memory).
- The exports map gets `"./files": { "react-native": "./src/files.native.ts", "default": "./src/files.ts" }`.

### Generator (`pnpm --dir native run new-module <Name> [--package <dir>] [--app <dir>]`)
Runs `check-nitro` first (against `--app`, default `e2e-native/fixture`); refuses a name that is not PascalCase ASCII, that exists, that is reserved, or that starts with `Hybrid`. Writes the spec, Kotlin and Swift stubs that compile and reject each call with `Unsupported`, the `nitro.json` autolinking entry, the getter in `src/index.ts` (the client's `files.native.ts` wraps the getters by hand; the generator writes no client file), a fixture page and a Maestro flow stub; then runs nitrogen from `codegen/`. `--regenerate` writes `nitrogen/generated` again after a spec change (it runs `check-nitro` first). `--check` mode runs nitrogen into a private tempdir and compares with `nitrogen/generated` (CI).

### e2e-native
- Fixture: `@ferrobase/native: link:../../native`; pages `files` (download and save controls, results in text that Maestro reads).
- Test server `e2e-native/lib/files-server.py` (python3 -I, free ports from the OS, stdlib only): origin A serves a generated 300 MB body (a fixed seed, so the sha256 is known), a slow body for cancel, redirects to A and to origin B, no TLS listener (ruling N9: the https→http rule is proven by the pure-rules unit tests), a 404; origin B records the request headers and serves a small body.
- Flows `files.yaml` (with `files-open.yaml`, `files-case.yaml`, `files-reload.yaml`) and `files-save-android.yaml` / `files-save-ios.yaml`: the 300 MB download completes on the emulator (the old path dies at ~72 MB) with the right sha256 and progress; cancel leaves no file and no part file; the cross-origin redirect arrives at B with no caller header; a same-origin redirect keeps them; 404 and `maxBytes` give their codes; the save dialog is driven (Android DocumentsUI, iOS Files export) and the saved file has the right bytes.
- Device runs go through `device_lock` and the load gate, never raised. Ask the controller before each run.

### CI (H3)
A workflow `.github/workflows/native.yml` (job `native`; triggers pull_request, the daily schedule of `ci.yml` and `workflow_dispatch`; its own concurrency group). Each run does the cheap checks: the test of the path rule, `check-nitro` against the fixture, `new-module --check` and the generator tests. The native builds run on a PR only when `tools/native-changed.sh` prints true for the diff from the merge base (its header lists the paths: `native/`, `tools/native-module-templates/`, `client/src/files*`, the fixture files that change its native build, `build-binaries.sh` and its native lib files, and `native.yml`; `fetch-depth: 0`; no new third-party action). They always run on schedule and `workflow_dispatch`. Linux: the Kotlin unit tests of the pure rules (redirect, name, part-file name) and Gradle `assembleDebug` (arm64-v8a) of the fixture after `one prebuild`. macOS (daily): the Swift tests of the pure rules (`native/ios/rules-test/run.sh`) and `xcodebuild` Debug for the simulator. Devices stay local.

### Versioning, release, licences
- No own version: 0.0.0, the repo commit is the version; the binary's fingerprint holds the module hash, so the module ships with the binary. `apiVersion` = 1 for each module; a change of a spec raises it.
- MIT, as the repo. Nitro and nitrogen are MIT (Margelo); the generated files keep nitrogen's header; `native/README.md` names that. No code is copied from One or Nitro.

## Security checklist (every implementer brief carries it; every review checks it)
- Threads and races: one executor per module; the id map is behind one lock; cancel against completion settles the promise once; the save dialog is one at a time; promise settle on the right thread (iOS main for UI).
- Scope and authority: no free path from JS (S3); canonical-path check for `saveFile`; caller headers dropped on each origin change (S1); no cookies (S2); https→http refused.
- Limits: 10 redirects, `maxBytes`, disk space before the first byte, file name 255 bytes, progress rate by bytes and percent.
- Durability: part file then atomic rename; stale part files deleted on the next start; a killed app leaves no file that looks complete.
- Descriptors and temp files: every stream closed on each path (Kotlin `use`, Swift `defer`); part files 0600 on Android, in the app sandbox; test server tempdirs 0700.
- Fail closed: an unknown status, a missing `Location`, a bad URL, a non-http(s) scheme (`file:`, `content:`, `data:`) all fail; the web build without OPFS fails with `Unsupported`.

## Tasks

### Task 1: package skeleton and the Nitro version check
- [ ] Red: `native/scripts/check-nitro.test.mjs` (node:test, tempdir trees): equal versions pass; each mismatch (peer, codegen, lock, One's dependency, installed copy) fails and names the file; two installed copies fail; a copy under `native/` outside `codegen/` fails.
- [ ] Implement `check-nitro.mjs`; `native/package.json`, `nitro.json`, `codegen/package.json` + lockfile (`pnpm install --frozen-lockfile` in `codegen/` only), podspec, `android/build.gradle`, `CMakeLists.txt`, `cpp-adapter.cpp`, `tsconfig.json` (`paths` to `codegen/node_modules` for `react-native-nitro-modules` types), README skeleton. No module yet. `check-nitro` also fails when `native/node_modules` exists (the native resolver looks upward from the importer's real path first, so it would win; ruling N8).
- [ ] Commit.

### Task 2: the generator
- [ ] Red: `new-module.test.mjs` in a tempdir copy of `native/` (nitrogen not run: an injected runner): the written set of files for `Probe` (compare sets); refusal of a bad name, an existing name, a Nitro mismatch; `--check` reports a changed generated file.
- [ ] Implement `new-module.mjs` and `--check`; templates under `tools/native-module-templates/` (outside the package, so a template edit is no fingerprint input; ruling N6).
- [ ] Commit.

### Task 3: `FerrobaseDownload` spec, Android
- [ ] Generate the module with the generator (the generator's first real use; fix the generator, not its output).
- [ ] Red: Kotlin JVM unit tests of the pure rules (`DownloadRules.kt`: origin compare, header drop, https→http, redirect count, name rule, part-file name).
- [ ] Implement the Kotlin module as in the design.
- [ ] Commit.

### Task 4: `FerrobaseDownload` iOS
- [ ] The same pure rules in Swift (`DownloadRules.swift`), with the same cases as Task 3 in a test file that the daily macOS job runs (`swiftc` of the rules file plus the test file, no app).
- [ ] Implement the Swift module. Commit.

### Task 5: `FerrobaseSave` Android and iOS
- [ ] Generate; implement both platforms as in the design. Commit.

### Task 6: `@ferrobase/client/files`
- [ ] Red: vitest of `files.native.ts` with a fake hybrid object from a test helper (`client/tests/fake-native-files.ts`; not the public `client/src/testing.ts`): signal → cancel, an aborted signal never starts, `apiVersion` mismatch, error-code mapping, progress shape; vitest of `files.ts` with a fake OPFS and fake `fetch`: stream to OPFS, `Unsupported` without `createWritable`, `saveFile` both branches.
- [ ] Implement; exports map; the fixture's tsconfig checks `files.native.ts` (as `tsconfig.updates.json`). Commit.

### Task 7: build integration
- [ ] Red (Rust, `crates/ferrobase-build/tests`): a native build of an app that imports `@ferrobase/client/files` and has no `@ferrobase/native` dependency fails with a message that names it; a fingerprint test: a change of a file below `nitrogen/generated/shared/` changes both platforms' values, and a change below `src/` (JS) changes neither.
- [ ] Implement the message; fixture dependency, lockfile; `build-binaries.sh` runs `check-nitro` before the native build. Commit.

### Task 8: fixture pages, test server, flows, device runs
- [ ] `files-server.py` with `--self-test` (run by `tools/check-e2e-native-harness.sh`); fixture page; flows; `run.sh` flow names `files`, `files-save`.
- [ ] Ask the controller, then build and run on emulator-5556 (Android) and E2DB135D (iOS) under `device_lock`. Fix every failure at its root. Commit.

### Task 9: CI
- [ ] The `native` job as in the design; the path test is a script with its own test (`tools/native-changed.sh`, cases for each path rule). Commit.

### Task 10: docs
- [ ] README section "Native modules" (the API, web equivalents, S1-S3 and the cookie rule, foreground only, and that app certificate pinning set through `OkHttpClientFactory` does not apply to `downloadToFile`); `native/README.md` (add a module in 5 steps; the Nitro version rule; licences). Commit.

## SDD ledger
| # | Item | Ruling / result | Cost if wrong |
|---|------|-----------------|---------------|
| N1 | nitrogen output | committed; CI checks a fresh run | one CI step |
| N2 | JS getters | in `@ferrobase/native`, wrapped by client | a moved import |
| N3 | packages | one package now; a module with a permission gets its own | a moved dir |
| N4 | background | foreground only | a later module |
| N5 | web without OPFS writable | `Unsupported`, no in-memory fallback | old-Safari users get an error |
| N6 | generator templates | in `tools/native-module-templates/`, not in the package | a moved dir |
| N7 | timeouts | connect 30 s, idle read 60 s, no total limit | a slow link fails or a stall waits 60 s |
| N8 | `native/node_modules` | `check-nitro` fails when it exists | none |
| N9 | https→http test | the pure-rules unit tests (Kotlin JVM, Swift) only; no device TLS listener (it needs `adb root` and the dev CA) | the rule is not proven on a device |
| N10 | Kotlin unit tests | in `native/android/rules-test` (a JVM Gradle build; Task 3 ruling replaced `native/android/src/test`); a test edit gives a new runtimeVersion | extra binary rebuilds |
| N11 | Kotlin package | `com.margelo.nitro.ferrobase` (nitrogen forces the `com.margelo.nitro.` prefix) | none: no choice |
