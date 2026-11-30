# Q6: Can the One.Updates client take its update URL at run time? If not: an upstream patch, or a Ferrobase native module?

## Answer
partly — One.Updates has no run-time URL, but a patch of 8 lines in each of One's two native launchers gives one, and the app then takes an update that `spike-build` made (no Node) from a server whose URL was written at run time, on iOS and Android.

## Evidence
- `spike/scripts/check-updates.sh ios` → `ios updates: 12 of 12 steps passed`.
- `spike/scripts/check-updates.sh android` → `android updates: 12 of 12 steps passed`.
- The script publishes two updates with `spike-build` (bundle, Tailwind and uniwind styles in QuickJS, Hermes bytecode, manifest), serves them with `spike-build serve`, and runs two Maestro flows against One's release binary, which shows `build:v1`:
  - `update-a.yaml`: the URL in the binary (port 4180). Press "Update" → the app reloads and shows `build:v2`.
  - `update-b.yaml`: press "Server B". The app writes `http://localhost:4181` to a file, then checks, fetches and reloads → `build:v3`.

### How One.Updates works (from its source)
- The URL and the runtime version are fixed in the binary: `Info.plist` keys `OneUpdatesURL` and `OneUpdatesRuntimeVersion` on iOS, `<meta-data>` `dev.onejs.updates.url` and `dev.onejs.updates.runtimeVersion` on Android. `one prebuild` writes them from `native.app.updates` in `vite.config.ts`.
- The manifest URL is `<url>/<platform>/<runtimeVersion>/manifest.json`.
- JS API (`One.Updates`): `isEnabled`, `runtimeVersion`, `updateId`, `isEmbeddedLaunch`, `manifest`, `check()`, `fetch()`, `getStaged()`, `reload()`. No function takes a URL.
- Updates are off in a debug build.
- `check()` reports an update only if the manifest's `runtimeVersion` is equal to the binary's **and its `createdAt` is later than the running bundle's**.

### The patch
- File: `spike/patches/one-2.24.0-updates-runtime-url.patch` (37 lines of diff).
- `OneUpdatesLauncher.swift` and `OneUpdatesLauncher.kt`: the URL function first reads a file `ferrobase-updates-url` in the app's documents directory; if it is absent or empty, the binary's value is used.
- The app writes that file with One's own `One.FileSystem.writeFile`. No new native module and no change to One's JS API were necessary.
- The patch was made in `node_modules` and the binaries were built again. A real project would apply it with `pnpm patch`, or One would take it upstream.

### The Rust publish step
- `spike-build publish` writes `manifest.json` with the same fields as `one updates publish` (`id`, `createdAt`, `runtimeVersion`, `launchAsset`, `assets`, `metadata`) and each file as `assets/<SHA-256, base64url>`. The asset hash of the logo is equal to the one in One's own manifest.
- The app accepted the Rust-made manifest with no change.
- `metadata.bundleId` is written; the client does not use it.

## Measurements
none.

## What did not work
- **One failed run with no known cause.** The first run of `check-updates.sh ios` failed at "build:v2 is visible" (the built-in URL). 6 later iOS runs passed, 2 of them from a fully uninstalled app, and the cause was not found. The flows now wait for an end state (`build:vN`, `none` or `error:…`) and keep a screenshot, so the next failure shows which state the app reached. Treat the update path as not yet reliable until this is explained.
- **Android refuses plain HTTP in a release build.** For the test, `android:usesCleartextTraffic` was set to `true` in the generated manifest, and `adb reverse` maps the ports. This confirms the dev TLS section of the spec: a release-like binary cannot use a plain HTTP test server.
- **Maestro's `clearState`** is necessary between update tests, because the downloaded update and the URL file stay in the app's data.

## Not checked
- **One's own published update in the app** (plan step 2). `one updates publish` was run to read its manifest format, but the app was never given a One-made update; only updates made by `spike-build`.
- **A typed URL.** The plan asked for a text input. The fixture has a button that writes a fixed URL (`http://localhost:4181`); the file-write path is the same.
- **The "same bundle id, no download" rule.** One.Updates has no such comparison. The app could do it in JS (compare `check().manifest.metadata.bundleId` with the running manifest's) before it calls `fetch()`; the embedded manifest (`one-updates-embedded.json`, written when the binary is built) would need the id too. Not built.
- **A server whose bundle is older than the running one.** One's "later `createdAt` wins" rule means that the app ignores it. This matters for Ferrobase: a user who changes from server B to server A, or whose server has an older build than the store binary's base bundle, gets no bundle change. Ferrobase needs "the server's bundle is the right one", not "the newest one".
- Roll back after a failed start, channels, a real phone, an HTTPS server.
- App Store review of an app that changes its update server at run time.

## Effect on the design
- Section 8 "OTA" "Update URL": the method is a patch of One's launchers (or an upstream change), with the URL in a file that the app writes. It is not a Ferrobase native module.
- Add to section 8 "OTA": One's `createdAt` rule does not fit "one binary, many servers". Ferrobase must change the selection rule (a second patch or upstream option), or give each published manifest a `createdAt` that makes the server's bundle win; the second option breaks when a user changes servers. This needs a decision in the sub-project 5 spec.
- Add: Ferrobase now carries patches of One's native code. Each One release needs them applied again; an upstream option ("runtime URL" and "server decides") removes this.
- Section 8 "Bundle id": keep it, and note that the comparison is app code on top of One.Updates.

## Effort estimate for the real sub-project
Medium. The publish step is small; the work is in the selection rule, the patches for each One release, and the tests for server changes and roll back.
