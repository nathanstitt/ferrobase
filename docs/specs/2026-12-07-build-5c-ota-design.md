# Build pipeline, part 5c: OTA updates: design

Date: 2026-12-07
Status: built (2026-12-11; plan `docs/plans/2026-12-07-build-5c-ota.md`, Tasks 1 to 21; facts `docs/plans/2026-12-07-build-5c-ota-facts.md`)
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 8 ("OTA", "Hermes bytecode") and section 2 ("Version skew"). Builds on part 5b (`docs/plans/2026-12-05-build-5b-native-bundles.md`: `ferrobase build-native`, `ferrobase fingerprint`, `e2e-native/`) and on the two spikes (`spike/answers/Q6-update-url.md`, `spike/answers2/Q3` to `Q5` and `Q7`).

## 1. Goal

A Ferrobase server gives each native app binary the bundle that fits it, and the app runs the bundle that its server names.

- `ferrobase serve --native ios --native android` builds the native bundles of the app and serves them as One.Updates updates, one for each (channel, platform, fingerprint).
- The app takes its update URL at run time from the server URL that the user typed.
- The app runs the update that the connected server names: a newer one, an older one (a release rollback, a change of server), or the bundle in the binary. It downloads nothing when it has that update.
- A binary that the server has no update for gets a refusal, and the app shows "Update the app". It downloads nothing and keeps its bundle.
- An update that fails before its first screen is not started again, and is not downloaded again in a loop.
- An operator can release an update to a channel, and go back to an earlier release, with no restart of the server.

## 2. The parts of sub-project 5

| Part | Contents | State |
|---|---|---|
| 5a | Production web build | built |
| 5b | Native bundles, Hermes bytecode, the fingerprint, a local native e2e runner | built |
| 5c | OTA updates (this document) | built |
| 5d | Web dev mode | built |
| 5e | Native dev mode: the dev server for phones, dev TLS | |

## 3. Not in part 5c

- **A build of the app binary.** Xcode and Gradle stay with the app project (design, "Out of scope"). Part 5c gives the binary build three things: the patch of One, the embedded manifest and the fingerprint (section 12).
- **The package system.** An install or an upgrade that releases an update (design section 7, step 8) is sub-project 4. It calls the library function of section 8.
- **An admin API and remote publish.** No HTTP request can change the update store in part 5c (section 13). Sub-project 7 adds an admin API with scoped tokens.
- **The dev transport for real phones.** `serve` listens on 127.0.0.1 only (`crates/ferrobase/src/lib.rs`, line 378). An iOS simulator and an Android emulator reach it. A listener on a LAN address, dev TLS and the Android network config by build type are part 5e and sub-project 8.
- **`ferrobase test native` and the test server.** Sub-project 8. Part 5c extends the local runner `e2e-native/run.sh`.
- **The comparison of the client's bundle id with the server's in `hello`** (sync spec 2a, section 3, gave it to 5c). The native client sends its update id in `hello.bundleId`; the server logs it, as today. The refusal of a stale client needs a web path ("reload") and a protocol version, and only an upgrade makes a stale client. It moves to sub-project 4 (decision 19).
- **A report of a failed launch to the server.** The client logs it. An unauthenticated write endpoint is not acceptable, and auth is part 1c.
- **Signed manifests** (design, "Rejected options").
- **Plain JavaScript in production.** A plain JavaScript bundle is served only with a test flag.
- **Compression and `Range`** for update files. A later part measures first.
- **Source maps of native bundles.**

## 4. What exists

| Thing | Where | State |
|---|---|---|
| The native bundle: `bundle.hbc`, the assets in One.Updates' layout, `native.json` with `bundleId`, `fingerprint`, `bytecodeVersion`, and the size and SHA-256 of each file | `crates/ferrobase-build/src/native/output.rs` (`build_native`, `read_native_manifest`, `NativeManifest`) | built |
| The bundle id: a hash of the options, the Hermes tag, the fingerprint, the plain JavaScript and the assets. The bytecode is not an input | `native/output.rs`, `bundle_id` | built; equal on the three CI targets |
| The fingerprint for each platform | `crates/ferrobase-build/src/fingerprint.rs`; `ferrobase fingerprint` | built |
| The embedded Hermes compiler; `hermesc::install(data)` writes it to `<data>/hermes/hermesc` | `crates/ferrobase/src/hermesc.rs` | built; `serve` does not call it yet |
| A static handler that serves only paths of a verified manifest, from an in-memory index | `crates/ferrobase/src/static_files.rs`, `http.rs` | built (web) |
| The binary of the e2e fixture: `main.jsbundle` is `bundle.hbc`, the runtime version is the fingerprint, the `id` of the embedded manifest is the bundle id, no update URL | `e2e-native/build-binaries.sh` | built |
| The run-time URL patch of One's two launchers (8 lines each) | `spike/patches/one-2.24.0-updates-runtime-url.patch` | spike; 12 of 12 steps on each platform |
| The "server's bundle wins" patch, with the `stage()` hash fix (iOS +39/-32, Android +39/-29) | `spike/patches/one-2.24.0-updates-server-wins.patch` | spike; 3 of 3 runs of 8 steps on a simulator and an emulator, and one real iPhone |
| The refusal: the server answers 426, the app reads it with a `fetch` before One's check | `spike/scripts/update-server.py`, `spike/fixture/lib/spike-updates.ts` | spike; the `check()` patch is not built |
| `hello.bundleId` | `crates/ferrobase-sync/src/server.rs`, lines 1535 to 1540 | logged only |

Nothing of the spike is product code. The fixture of 5b has no update code (`e2e-native/fixture`, plan 5b Task 13).

## 5. The facts that the design depends on

"One" is the npm package `one` 2.24.0. `swift` is its `ios/Nitro/OneUpdatesLauncher.swift`, `kt` is its `android/src/main/java/com/margelo/nitro/one/OneUpdatesLauncher.kt`, both as published (no patch). Line numbers are of those files.

### Proved

| # | Fact | Evidence |
|---|---|---|
| F1 | The manifest request is `GET <url>/<platform>/<runtimeVersion>/manifest.json`. The launcher adds no header and no query. A path prefix in `<url>` stays | `swift` 137-147; `kt` 131-136; spike 2 Q5 ("Wire shape") |
| F2 | The launch has no network. The launcher reads `state.json` and the embedded manifest, and it runs again at each reload | `swift` 264-348, 356-362, 936-959 |
| F3 | A manifest must have `id`, `createdAt` (ISO 8601), `runtimeVersion`, `launchAsset`, `assets` and `metadata` (values: text, number or boolean). The `id` must be a plain name. Each asset path must be relative with no `.` or `..` part | `swift` 51-58, 208-228; One's `src/platform/updates/validate.ts` 24-44 |
| F4 | An asset hash is the SHA-256 of the bytes in base64url with no padding. An asset URL can be relative to the manifest URL | `swift` 198-206, 849; `kt` 944 |
| F5 | `check()` and `fetch()` refuse a manifest whose `runtimeVersion` is not the binary's | `swift` 675, 733; spike 2 Q4 (table) |
| F6 | `check()` gives `none` for 404, and rejects with `E_UPDATES_CHECK` for each other status that is not 2xx. The body never reaches JavaScript | `swift` 662-673; `kt` 736-757, 791-807 |
| F7 | A native error reaches JavaScript as the text `<code>: <message>`. One's `rethrowNativeError` reads the code with the pattern `(E\|ERR)_[A-Z0-9_]+` and keeps the rest as the message. So a new code with a JSON message needs no change of the Nitro spec or of generated code | One's `src/platform/nativeError.ts` 6-14; `ios/Nitro/OneNativeError.swift` 5-7; `src/platform/specs/OneUpdates.nitro.ts` |
| F8 | One proves a launch when the root layout of the router commits (`markLaunchSuccessful`). Before that, a fatal JavaScript error (iOS) or an instance exception (Android) marks the update `failed`, skips it once and reloads. A cold start that finds `launching` set marks an update with no proven launch as `failed` | `swift` 285-294, 376-429; One's `ios/Nitro/OneUpdatesLauncherBridge.m` 10-62; `kt` 466-534; One's `src/router/useScreens.tsx` 436-439 and `src/platform/updates/launchProof.native.ts` 7-14 |
| F9 | In the spike's patch, a `selected` update that is `failed` with no proven launch is no candidate, and the launch falls to the embedded bundle, not to `previous` | `spike/patches/one-2.24.0-updates-server-wins.patch` (`select()`); `swift` 314 |
| F10 | With the spike's patch, a failed update is downloaded again at the next check: `stagedIsComplete` is false for a failed entry, and `finishStaging` writes a new entry with `failed: false` and `successes: 0`. So a bundle that fails at each start is a loop of download, start and failure | `swift` 567-571, 897-904; the patch (`fetch()`) |
| F11 | The iOS fatal handlers are installed once in a process, and only when updates are enabled at the first launch. `isEnabled` needs an update URL. So a binary with no build-time URL has no handler in the process in which the user first types a server | One's `OneUpdatesLauncherBridge.m` 10-15; `swift` 114-122 |
| F12 | Updates are off in a debug build | `swift` 114-117; `kt` 118-123 |
| F13 | The iOS launcher stops a request after 30 s. The Android launcher has a connect limit of 30 s and a read limit of 120 s | `swift` 600-602; `kt` 729-730; spike 2 Q3 |
| F14 | `stage()` reuses a file on disk by its hash and checks only that the file exists. A damaged update can then never be fetched again. The spike's fix hashes the file first | `swift` 768-782, 832; spike 2 Q4 ("The damaged-file defect") |
| F15 | The patched launcher runs the update that the server names: newer, older, of another server, and with no download when the update is on disk. With no server, the last selected update runs | spike 2 Q4 (8 steps, 3 runs on each platform); Q7 (one real iPhone) |
| F16 | A phone can only run the bytecode version of its Hermes runtime; another version is a fatal error at start. The version is the little-endian u32 at byte 8 of the file. The app reads its version as `HermesInternal.getRuntimeProperties()['Bytecode Version']` | spike Q3; `spike/answers2/evidence/q0-wrong-bytecode.log`; `crates/ferrobase-build/src/native/hermes.rs` (`bytecode_version`); spike 2 Q5 |
| F17 | No list of native modules with versions exists at run time. So the fingerprint is made when the binary is built and is the One.Updates `runtimeVersion` | spike 2 Q5 ("Where the app gets it at run time") |
| F18 | An equal fingerprint means: the same platform, bytecode version, React Native and Hermes versions, native app name, Vite config files, the app's `react-native.config.*`, listed native files, and for each autolinked package the same version, the same files anywhere in the package except those of a deny list (JavaScript and TypeScript sources and maps other than codegen specs, `package.json`, Markdown, licence and document texts; and `node_modules`, Gradle and CocoaPods build output, `DerivedData`, hidden, editor and patch-copy files), so a file is an input when in doubt (the target of a link is read under the link's path, by the rules of that path), the same `codegenConfig` and codegen specs (the scripts below `jsSrcsDir`, or below the package root when it has none), and the same pnpm patches of packages with native code (so also the patch of One of this part). Each fixed name is looked up with the case of the disk, so macOS and Linux give one value (N4). **iOS: the same link set.** In a release binary One's pod compiles only the feature groups of the app's `ios/one-link-set.json`, and the SDK bindings pod only its SDK frameworks; `one prebuild` writes the file from One's analysis of the production bundle. The iOS fingerprint has the line `ios-link-set groups=[…] frameworks=[…]`. For the binary (`ferrobase fingerprint`) it is the app's `ios/one-link-set.json`; with no file the value is not known (`ios_link_set_missing`: no release binary may link every group by chance). For an update it is the set of its own bundle (`native.json` `iosLinkSet`), which the build computes with a port of One's analysis (One's `iosLinkSetAnalysis.ts`, and One's member rewrite of the iOS bundle, `oneNativeMembers.ts`, then One's rule for the SDK frameworks); vectors written by One's own code check the port. The analysis is One's with the ferrobase patch (section 10, change 11), which counts each hand-off of the namespace (a re-export of `One`, a namespace given to a place that does not read it, a decorator) as every group; the port does the same. A debug binary's line is `ios-link-set all` (its pod compiles every group), so debug and release binaries have other values. Accepted (review of Task 20a): the run-time behavior of the member rewrite is One's, also for a write to `One.X`, for the removal by tree shaking of the iOS namespace modules that the bundle does not read, and for `eval`; a `'use dom'` route adds the group `web`, which is safe (more is linked, not less). So an update that uses another set than the binary links has another fingerprint (section 6). Android has no link set. A native file that One's prebuild patched in place (`<file>.vxrn.original` beside it) counts with its installed bytes only when the table of the installed One version (`crates/ferrobase-build/src/depfix/one-dep-patches-published.lock`) has the file, the original is a regular file in the package with the SHA-256 of the published file, and the file has the SHA-256 of vxrn's patch of it; else it counts with its own bytes (Task 20 follow-up; review 20). It does not cover a package's own `react-native.config.js`, a JavaScript file that a native build script reads, or the Xcode and Gradle tools | `crates/ferrobase-build/src/fingerprint.rs` (module text); `crates/ferrobase-build/src/native/link_set.rs`, `native/one_members.rs`; `tools/one-link-set-vectors.mjs`; spike 2 Q5 ("What was NOT checked") |
| F19 | For the generated app of 300 routes, `bundle.hbc` is byte-equal on Linux x64, Linux arm64 and macOS arm64 | `README.md`, "What CI proves" |
| F20 | iOS takes each file of an update from the app bundle when the hash is equal; Android downloads each file | `swift` 783-793; spike 2 Q3 |

### Not proved

Each was a first task of the plan (section 17), with what the design does if it is false. The column "Result" is from the facts file (`docs/plans/2026-12-07-build-5c-ota-facts.md`).

| # | Fact | If it is false | Result |
|---|---|---|---|
| N1 | The refusal carrier works on both devices: a rejection `E_UPDATES_REFUSED: <JSON>` reaches JavaScript with the code and the whole JSON text (F7 is source reading only) | The JSON goes into the `manifestJson` field of a `none` result, which the Nitro spec already has. The patch changes; the client module reads the other field | True on the iOS simulator and the Android emulator (2026-12-09; then each run of the flow `ota`, step `ota-refusal`) |
| N2 | A server can name the bundle in the binary, and the launcher then selects it with no download (spike 2 Q4: not checked) | iOS still downloads nothing (F20). Android downloads the files one time. No design change | True on both: no request below `/assets/`, also on Android (2026-12-09; step `ota-embedded`) |
| N3 | The fallback to `previous` and the refused list (section 10, changes 7 and 8) work for the three failures: a JavaScript error before the root layout, a native crash, and a kill before the proof | The launcher falls to the embedded bundle, as the spike's patch does (F9). The refused list stays: it is necessary against the loop (F10) | True on both for a throw and a kill (steps `ota-throws`, `ota-again`, `ota-killed`). A native crash was not a step; one iOS run had a real crash before the proof (the worklets 0.13 crash), and the next start fell back and refused the update. That crash made `react-native-worklets` 0.14 a requirement (`worklets_reload_crash`) |
| N4 | The fingerprint of one app is equal on macOS and on Linux (spike 2 Q5: not checked on Linux). `serve --native` on Linux needs it to equal the fingerprint of a binary built on a Mac | Find the input that differs and remove it. Until then, `serve --prebuilt-native` takes the fingerprint from `native.json` | First false (the case of `Common/` on APFS), then fixed: equal on macOS arm64 and Linux x86_64 (2026-12-10). Later values were computed on the Mac only; the CI job `fixture-id-agree` compares the three targets on the pull request |
| N5 | The bytecode of the e2e fixture, a real app, is byte-equal on the server's machine and on the Mac that built the binary (F19 is one generated app) | The update id of the server is not the id in the binary, and each phone downloads the bundle one time after the install. No design change | True on macOS arm64 and Linux x86_64 (2026-12-10); the three CI targets print it on the pull request |
| N6 | The bundle of `build-native` calls One's launch proof when updates are on. A probe on Linux showed that the call is in the bundle (section 17, S0); a run on a device with updates on is not done | The client module calls the native `markLaunchSuccessful` itself after its first render | True on both devices (2026-12-09): an update with no proof is refused at the next start, one with the proof is not |
| N7 | Everything on a real Android phone, and the App Store review of such an app (design: accepted risk) | Owner's checklist; not a gate of this part | Not run. The owner's checklist is `docs/plans/2026-12-07-build-5c-ota-phone-checklist.md` |

## 6. Terms and ids

- **Bundle:** an output directory of `build-native` (part 5b).
- **Bundle id:** the id of part 5b, in `native.json`. It names a build: it does not cover the bytecode. The server uses it to find a bundle that it already compiled.
- **Update:** a bundle as a phone gets it: a One.Updates manifest and the files that the manifest names.
- **Update id:** the `id` of the manifest. It is a hash of what the phone downloads (below).
- **Release:** an update that is, or was, the current one of a (channel, platform, fingerprint).
- **Launcher:** One's native launcher with the Ferrobase patch (section 10).
- **Release rollback:** the operator makes an earlier release current. **Launch rollback:** the launcher leaves an update that failed.

### The update id

```
update id = the first 32 hex characters (lower case) of SHA-256 over:
    "ferrobase-update-1\n"
    <runtimeVersion> "\n"
    <launchAsset.hash> "\n"
    for each asset, in the order of the manifest:  <path> "\n" <hash> "\n"
```

- The server writes the assets sorted by the bytes of the path. A path with a control character is refused when a bundle enters the store.
- **The grammar of each field.** The text joins the fields with a line feed and has no length prefix, so a field must not hold a line feed. Else two lists of fields give the same text: the assets `("a", H1), ("b", H2)` and the one asset `("a\nH1\nb", H2)` give one id. The launcher (`contentVerdict`) and the server (Task 9) use these rules, and a manifest that breaks one is refused (section 14):
  - `runtimeVersion`: no control character (U+0000 to U+001F, U+007F). The server writes the fingerprint, `[0-9a-f]{20}`.
  - `launchAsset.hash` and each asset `hash`: exactly 43 characters of `[A-Za-z0-9_-]` (base64url of the 32 bytes of a SHA-256, no padding).
  - Each asset `path`: no control character (U+0000 to U+001F, U+007F); relative, each part not empty and not `.` or `..` (One's rule, F3). The parts are cut at each `/` (U+002F), also when a combining mark follows it (a cut at user-perceived characters keeps `/` and the mark together, and then `../` + mark leaves the update directory). No UTF-16 surrogate that is not one half of a pair (a JSON escape `\ud800` that a reader keeps; UTF-8 has no form for it, so it becomes `?` and gives the id of another path). Other characters, also non-ASCII ones, are permitted and are hashed as UTF-8.
  - `id`: the 32 lower-case hex characters of the formula above.
- The launcher computes the same value from each manifest that it reads, and refuses a manifest whose `id` is another value. So an id that two servers name is the same bytes: a server cannot give its own content the id of another server's update (section 13).
- The id covers the bytecode. Two servers with the same bundle id and byte-equal bytecode have the same update id (F19, N5).
- `ferrobase_build::update_id(&NativeManifest)` computes it from `native.json` (the SHA-256 of each file is there). `native.json` does not change.
- This replaces the design's "the app compares the bundle id". The bundle id stays in `metadata.bundleId` for logs.

### The iOS link set (decision 28)

- **The binary's value comes from what Xcode linked; an update's value from the JavaScript being built.** The binary's fingerprint reads `ios/one-link-set.json`, the file that the Release pod compiled (the app commits it; `one prebuild` writes it again, and the binary build checks that it writes the committed file). An update's fingerprint uses the link set of its own bundle. Both sets are a line of the iOS fingerprint (F18), so an update reaches only binaries that link exactly its set.
- **The bundle's set.** `build-native --platform ios` writes `iosLinkSet {groups, frameworks}` into `native.json`: the groups of One's analysis of each module of the bundle (and `web` for a DOM component), and the SDK frameworks by One's rule: the framework modules that the output names, and when no read of One escapes the member rewrite, only those of the modules that the bundle reaches without One's object. As in One's own iOS production build, the native build rewrites each `One.X` read of app code into an import of the module that defines it (iOS only; the Android bundle and the web build keep One's object), so One's object, and the backends of each namespace that the app does not read, leave the iOS bundle.
- **`build-native --platform ios --fingerprint <value>`** computes the fingerprint of the native tree with the bundle's set and refuses another `<value>` (`fingerprint_mismatch`). A server whose app directory has no `ios/one-link-set.json` computes the value from its bundle, so it needs no generated file.
- **A debug binary has its own value.** A debug pod of One compiles every group (One's `compiledGroups`), so the iOS line of a debug binary is `ios-link-set all` (`ferrobase fingerprint --configuration debug`, `ferrobase_build::debug_fingerprint`), and it reads no `ios/one-link-set.json`. Debug and release binaries of one app have other values and so other records. No update has the debug value (an update's line lists its groups): a debug binary gets no update.
- **The binary's record.** The binary build writes its link set beside the embedded manifest: `{"groups": [...], "frameworks": [...]}` from what the Release pod compiled, or `"all"` for a debug binary (`ferrobase_build::LinkedSet`). `ota embed` writes it (Task 16) from the compiled output (the flags of `One.release.xcconfig` and `OneSDKBindings.release.xcconfig` that One's pod writes at `pod install`), not from `ios/one-link-set.json`; it refuses (`ios_link_set_mismatch`) a compiled set that is not the set of `ios/one-link-set.json` (then the fingerprint would not describe what the binary links) and a bundle whose set is not the compiled set. A Release build with no compiled xcconfig fails (`ios_link_set_missing`). The store keeps the record for each iOS fingerprint that an operator registers from a binary; `serve --native ios`, `serve --prebuilt-native` and `ota publish` check an iOS update's `iosLinkSet` against the record of its fingerprint with `ferrobase_build::check_linked` (`ios_group_not_linked`), never against the app directory, and refuse a fingerprint with no record (Tasks 13, 15, 16).
- **Cost.** An update that only drops a group is refused too: it needs a new binary.

## 7. Wire format

All paths are under `/ota/v1`. The app writes `<server>/ota/v1/<channel>/hbc-<n>` as its update URL, where `<n>` is the bytecode version of its Hermes runtime. One's launcher adds the rest (F1).

### Requests

| Request | Answer |
|---|---|
| `GET /ota/v1/<channel>/hbc-<n>/<platform>/<fingerprint>/manifest.json` | 200 and the manifest; or a refusal |
| `GET /ota/v1/<channel>/hbc-<n>/<platform>/<fingerprint>/assets/<hash>` | 200 and the bytes; or 404 |

- `HEAD` works for both. Another method is 405.
- Path parts: `<channel>` matches `[a-z][a-z0-9-]{0,31}`; `<n>` is 1 to 5 digits with no leading zero (`hbc-0` is valid, `hbc-099` is not: one number has one path; review of Task 14); `<platform>` is `ios` or `android`; `<fingerprint>` matches `[0-9a-f]{20}`; `<hash>` is 43 characters of base64url. A part that does not match is 400 `invalid_request`. The server looks each part up in memory. It never joins a part to a directory.
- No request starts a build. Each answer comes from memory or from one file of the store.
- No auth: the launcher cannot send a header (F1). A bundle is public, as the web bundle is.

### The manifest

```json
{
    "id": "5d1f0c3b9a2e47c58d1f0e2b3a4c5d6e",
    "createdAt": "1970-01-01T00:00:00.000Z",
    "runtimeVersion": "5e9a21c0075632d98638",
    "launchAsset": { "hash": "Q7nlV…", "url": "assets/Q7nlV…", "path": "main.jsbundle" },
    "assets": [{ "hash": "p0Zk…", "url": "assets/p0Zk…", "path": "assets/lib/logo.png" }],
    "metadata": { "bundleId": "0351b02325de91f4a17a", "bytecodeVersion": 99, "format": 1 }
}
```

- `runtimeVersion` is the fingerprint. `assets` holds each file of the bundle other than the launch file and `native.json`, with its path in the bundle (iOS `assets/…`, Android `drawable-<density>/…` and `raw/…`).
- `createdAt` is a constant. Under "the server's update wins" the date has no meaning, and a constant makes the manifest a pure function of the bundle.
- The manifest is written one time, when the bundle enters the store. Its bytes do not depend on the channel.
- Headers: `Content-Type: application/json`, `Cache-Control: no-cache`, a strong `ETag`. `If-None-Match` is checked in each header line and each value of its list.
- An asset answer has `Content-Type: application/octet-stream`, `Cache-Control: public, max-age=31536000, immutable`, a strong `ETag` and `X-Content-Type-Options: nosniff`. No `Range`.
- An asset is served when its hash is a file of a verified release that an active (channel, platform, fingerprint) keeps (section 8). So a download that began before a new release can end. A retired line serves only the retire directive (426): no asset (review of Task 14; a file that is open already is sent to its end). A file that is gone when the server opens it (a sweep) is 404.

### Refusals

A refusal is a JSON object `{"error": <code>, "message": <text>}`, at most 1024 bytes.

| Status | `error` | When | What the app does |
|---|---|---|---|
| 426 | `update_app` | The channel has a release for the platform, but none for this fingerprint and bytecode version. The body also has `fingerprint` and `bytecodeVersion` of the request | Shows "Update the app". Downloads nothing, keeps its bundle |
| 404 | `no_update` | The channel does not exist, or has no release for the platform | Shows "This server has no app for this device" |
| 400 | `invalid_request` | A path part does not match | Logs it; shows the server error screen |
| 503 | `ota_unavailable` | The store does not load (each request below `/ota/v1`), or the current release of this active line does not verify, is damaged, or does not fit the link-set record of its fingerprint (this line's manifest). Fail closed: the server offers no update that it cannot prove (review of Task 14) | Keeps its bundle, as for a proxy's 502: offline |

- The server cannot know if the binary is older or newer than the server. The text of 426 says both: "This version of the app does not fit this server. Install the current version of the app. If the app is current, the server needs an upgrade."
- The server logs the first 426 of each (platform, fingerprint) since its start at `warn`. The operator then sees that a binary in use needs an update.
- The server logs each OTA request at `debug` with the path, the status and `length`, the length of the answer body (its `Content-Length`; 0 for HEAD and 304). It is not a count of the bytes that reached the client. The e2e runner reads these lines.

## 8. The update store

```
<data>/ota/
    lock                        an exclusive lock, held only during a change
    index.json                  the releases; replaced by a rename
    generation                  the generation of the index: `<number> <nonce>` and a line end; replaced by a rename after it
    updates/<update id>/        a copy of a bundle, never changed
        native.json, bundle.hbc, assets/… or drawable-*/… and raw/…
        manifest.json           the One.Updates manifest of section 7
    binaries/ios/<fingerprint>.json   the link-set record of an iOS binary (section 6); written by a rename
```

`index.json`:

```json
{
    "formatVersion": 1,
    "generation": 12,
    "nonce": "3f9c0a7d51e2b846",
    "channels": {
        "production": {
            "ios": {
                "5e9a21c0075632d98638": {
                    "active": true,
                    "current": "5d1f0c3b9a2e47c58d1f0e2b3a4c5d6e",
                    "releases": [
                        { "updateId": "9a2e…", "bundleId": "0e7e…", "releasedAt": "2026-12-01T10:00:00Z", "source": "serve" },
                        { "updateId": "5d1f…", "bundleId": "0351…", "releasedAt": "2026-12-07T09:30:00Z", "source": "publish" }
                    ]
                }
            }
        }
    }
}
```

### Rules

- **Import.** A bundle enters the store through `read_native_manifest` (each file has its listed size and SHA-256, no other file is there). It must have a fingerprint. A plain JavaScript bundle is refused (`plain_js_refused`) without the test flag. The store copies the bundle to a new directory beside `updates/`, writes `manifest.json`, syncs each file and the directory to the disk, renames the directory to its update id, and syncs `updates/`. So a power loss leaves the update complete or absent. A copy that does not verify is the bundle's fault (`ota_bundle_invalid`, which names the bundle and the file). An update that is already in the store and verifies is not copied again; **an import of an id whose directory does not verify deletes that directory and imports the bundle again, under the lock** (the bundle proves the content of the id). The store never repairs on a read: `verify_update` and the server only report `ota_store_invalid`. The store verifies an update directory as `read_native_manifest` does, with the one file `manifest.json` permitted beside the files of `native.json`; the bytes of `manifest.json` must be the manifest of that `native.json`, and the directory has no other entry (no empty directory either). `updates/` must be a directory, not a symlink; a missing update is `ota_unknown_update`, and an update directory that cannot be read is `io_error`.
- **Release.** `release(channel, update id, source)` adds the update at the end of `releases` of its (platform, fingerprint) and makes it `current`. When the update is already in the list, only `current` changes, and only for the source `publish`.
- **A release of `serve` never undoes a release rollback.** `serve` moves `current` to the bundle that it built at start only when the update is not in the list. So a restart after a release rollback keeps the rollback.
- **`serve` owns the lines that it builds (ruling 2026-12-10, Task 15).** A `serve` release of fingerprint X sets X's line `active: true`, also when the update is already in the list (`current` does not move then). So a server that builds fingerprint A, then B, then A again gives its own binary of A its update, not 426. When this sets an inactive line active, the store logs one warning (`ota: serve set the line <channel> <platform> <fingerprint> active again`), because it can undo an operator's `ota retire`.
- **`serve` never sets another line inactive (review of Task 15, item 2).** A `serve` release activates only its own line. A binary of an old fingerprint keeps its update until the operator retires its line (`ota retire`). A `--prebuilt-native` bundle whose fingerprint is not the one that the app of the server gives such a bundle (for iOS: with the bundle's own link set) is one `warn` line that names both values; the release goes on.
- **A new line of `ota publish` retires the others.** When `ota publish` makes a new line (an update for a new fingerprint of a channel and platform), it sets `active: false` for each other line of that channel and platform. The command writes one `warning:` line on stderr for each line that it sets inactive (`--json`: the list `retired`); the store's log line of it is `info`, so at the default level the operator sees each line one time (review 17). A binary of such a fingerprint then gets 426. Reason: the old bundle was built for other native code and for an older server. An operator who knows that an old binary still fits publishes to its line again (`ota publish --id` of its current update, or a new bundle), which sets `active: true`.
- **History.** A list holds at most 10 releases (`MAX_RELEASES`). A release beyond that removes the oldest one that is not `current`. An update directory that no list names is deleted in the same change.
- **Release rollback.** `rollback` makes the release before `current` in the list the current one, or the release that `--to` names. It refuses when there is none (`no_earlier_release`). On an iOS line it refuses a release that the link-set record of the fingerprint does not hold now (a narrower record replaced the record of its import): `ota_record_conflict` (review of Task 15, item 3). A release rollback moves only the client bundle: the server code and the schema stay. The operator must know that the earlier bundle works with the present schema.
- **Channels.** A channel exists when it has a release. At most 16 channels (`MAX_CHANNELS`). `production` is the default.
- **A change** takes `lock`, reads `index.json`, writes the new file beside it and renames it. Each step leaves a readable store: a new update directory with no release is swept by the next change.
- **A read** (`ota status`, the load of a server) takes the shared lock of `lock` over the read of the index and its checks (and, for a server, the verification of its updates), so no sweep deletes an update that the read names (review of Task 13). A change keeps the exclusive lock.
- **A damaged update** (a release whose update has no `native.json`, or one of another platform, fingerprint or bundle id) stops a publish. It does not stop `ota status` (the line is marked `damaged`, with a warning line for each damaged release), `ota retire`, `ota register`, or `ota rollback` to a release whose update is intact. A publish of the same bundle repairs it (the import above). **A release whose update directory is missing** (an index put back from a backup names an update that a sweep deleted; final review, S4) is a damaged release too, but it does not stop a release: a publish or a `serve` release to its line takes it out of the list and replaces it (the new release becomes `current` when the missing one was `current`, also for a `serve` release of an update that is in the list). A missing release of another line stays, and that line stays closed at the server until a release to it.
- **The load of a server works line by line (review of Task 14).** One bad OTA file must not take down the web app and sync, and the server must never offer an update that it cannot prove. So:
  - An index that does not read (or does not parse, or breaks a rule of the index) does not stop `serve`: each request below `/ota/v1` is 503 `ota_unavailable`, with one `error` line for each generation, and the web app and sync start.
  - A retired line (`active: false`) is not verified: it serves only the retire directive (426).
  - An active line whose current release is damaged, does not verify, is plain JavaScript without the test flag, or does not fit the link-set record of its fingerprint (or has no record) is closed: its manifest is 503 `ota_unavailable` and it serves no asset, with one `error` line at each load. Each other line serves. An earlier release of a live line that does not verify is one `error` line, and its files are not served.
  - A `serve --native` or `--prebuilt-native` release that the damaged store refuses (`ota_store_invalid`) is one `error` line; the start goes on without that release.
- **A record that a live release does not fit is refused (review of Task 14).** `ota register` (also `--replace`) refuses a record of an iOS fingerprint when the current release of an active line of that fingerprint, in any channel, uses a group or a framework that the record does not hold (`ota_record_conflict`, which names each such release). A current release whose `native.json` does not read (or has no `iosLinkSet`) is not known to fit, and is refused the same way (review of Task 15, item 3). `ota register` with the record `"all"`, with or without `--replace`, is one `warn` line (final review, S8): only a debug binary links every group. The operator retires those lines first. The server also checks the record of each line at each load, so a hand edit closes the line.
- **The generation (ruling of Task 14; review of Task 15, item 1).** Each change (`release`, `rollback`, `retire`, `register`) adds one to `generation` of the index under the lock, writes a new random `nonce` (16 hex characters) into the index, renames the index, and then writes the same pair to the file `generation` (`<number> <nonce>`). So a counter that comes back to a number that a server loaded (a backup put back, then as many changes) comes back with another nonce. A call that changes nothing writes nothing else.
- **The reconcile (review of Task 14; review of Task 16, item 3).** Each `ota` command that changes the store (`publish`, `rollback`, `retire`, `register`, also one that fails) and each server start take the lock and compare the index's own pair with the file `generation`. When the file is not the index's pair, in either direction (an older number: a change that stopped between the two renames; the same number with another nonce; a newer number: only `index.json` was put back from a backup), or the file does not read, they write the file again with the index's pair: the index is what the store holds. `ota status` only reads: it writes and deletes nothing, and does not reconcile (final review, S3).
- **The size of the index (review of Task 15, item 4).** A read takes at most 64 MiB of `index.json` (`MAX_INDEX_BYTES`); a larger file is a damaged index (`ota_store_invalid`). A store that does not exist is not made. An index that does not read is not reconciled: the command or the start then reports it.
- **A missing index (final review, S3).** An absent `index.json` is the empty index only in a store that never had a change and holds no update. When the file `generation` is above 0 (or does not read), or `updates/` has an entry, the store is damaged (`ota_store_invalid`): `ota status` reports it, a publish refuses it and sweeps nothing, and the load of a server fails closed. A change writes the empty index before the first update enters `updates/`, so a store with updates and no index is never a new store. The operator puts `index.json` back from a backup.
- **The server reads a change with no restart.** At each OTA request the server reads the file `generation` (one small file; never the index, never a `native.json`). The server keeps the index's own pair (`generation` and `nonce`) of what it loaded, and the pair of the file at its last good load. When the file is another pair than both, in either direction (a store put back from a backup goes back; review of Task 14), also the same number with another nonce (review of Task 15), it loads the index again (with its checks, line by line, above), verifies each update that it did not hold, and then serves the new index. **The stamps (final review, S6).** At its verification the server keeps the stamp of each file of an update (its size, modification time and inode, taken before the hash). A load that keeps a verified update of the last load, and each asset answer (GET and HEAD, on the opened file), compare the stamp of the file now with it; a file whose stamp changed is hashed again: the same bytes are served (the load keeps the new stamp), other bytes fail closed (the load closes the line; the asset answer is 503 `ota_unavailable`, with one `error` line). A late file of an index that it loaded already does not load the index again. One load runs at a time, in a task of its own: each request that needs it waits for its end, and a request that is dropped does not stop it. **Fail closed:** a load that fails leaves no index: each request is 503 `ota_unavailable` (one `error` line for each generation) until a load succeeds; each request tries the load again. The server never serves the old index after it saw a newer generation. A generation file that does not read is 503 too. A change that does not change the size of `index.json` is seen too.
- **The window that is left.** A change that stops after the rename of the index and before the write of the file `generation` is in the index, but a running server does not see it. The window closes at the next `ota` command, at the next server start, or at the next change, whichever comes first. A crash in this window is rare (the two renames are next to each other), and the change itself is complete: no update or release is lost.
- **The window of a record (review of Task 14, item 7).** `ota register` writes the record file (a rename), then (`--replace` only) its audit line, and then commits the index with the next generation. A crash between the rename of the record and the commit leaves the new record in the store with no new generation: a running server keeps the lines that it loaded with the old record until the next change of the store or its next start, when it checks each line against the new record. `ota register` of the same record again commits the index with the next generation (and writes no record), so the operator closes the window by running the command again (final review, S7). The record and the index are two files, so one rename cannot cover both; the check of `ota register` against the live releases (above) runs before the write, so the new record never refuses a live release that the server serves.
- The `ferrobase ota` commands do not take the lock of the data directory (`<data>/lock`), which a running server holds. They take only `<data>/ota/lock`.

## 9. The server and the commands

### `ferrobase serve`

| Flag | Meaning |
|---|---|
| `--native <ios\|android>` | Build the native bundle of the app for this platform at start, and release it. Any number of times. Default: none |
| `--native-channel <name>` | The channel of that release. Default `production` |
| `--prebuilt-native <dir>` | Release this bundle (an output of `build-native --fingerprint`) at start, and build none for its platform. Any number of times. The directory must verify, or the server does not start |

At start, after the web build and before the database opens:

1. With `--native`: install the embedded Hermes compiler in `<data>/hermes` (`hermesc::install`). A binary with no compiler stops with the text of `build-native` (exit 2).
2. For each platform: compute the fingerprint of the app (`ferrobase_build::fingerprint`), and build the bundle with it into `<data>/native/<platform>`, with the React Compiler cache of the web build.
3. The Hermes step does not run when the store holds a bundle with the same bundle id: the build takes that bundle's `bundle.hbc`. A bundle id fixes the plain JavaScript and the compiler version, so the bytecode is the same (F19). A start with no change then costs the JavaScript bundle step only (about 0.4 s for each platform in the spike, against 3.4 s for the Hermes step).
4. Import and release (section 8), source `serve`.
5. Load the index. The ready line gets `"updates": {"ios": {"fingerprint", "updateId", "bundleId"}, "android": {…}}`.

A failed native build stops the start, as a failed web build does. A damaged store does not (section 8). A release whose line the load after it does not find (the index does not read) has no entry in `"updates"`: it is one `error` line, the start goes on, and the OTA requests are 503 (review of Task 15, item 5). An iOS bundle whose fingerprint has no record stops the start (`ios_link_set_missing`); when the app's `ios/one-link-set.json` is another set than the bundle's, the message names the binary's fingerprint (of that file) and the bundle's, and says to build the binary again or to change the code back: no binary has the bundle's value, so it does not say to register a record under it. Without `--native` and `--prebuilt-native`, the server still serves the store as it is when the store has a line at start (or does not load). Final review, S10: with no native flag and no line, the server serves no updates: `/ota/v1` is not reserved (a web route below it gets the page of the web app, as before part 5c), and the ready line has no `updates`. Else `/ota/v1` and each path below it are reserved, and the ready line has `updates` (`{}` with no native flag).

### `ferrobase ota`

Each command takes `--data <dir>` and `--json`, never asks a question, and works beside a running server. Exit 0: done. Exit 1: failed, with `{"error": {code, message}}` on stdout with `--json`. Exit 2: a usage error.

| Command | Does |
|---|---|
| `ota publish (--bundle <dir> \| --id <update id>) [--channel <name>]` | Imports the bundle, or takes an update of the store, and releases it to the channel (source `publish`). `--id` is how an update moves from `staging` to `production` |
| `ota rollback --platform <p> [--channel <name>] [--fingerprint <f>] [--to <update id>]` | A release rollback. `--fingerprint` is necessary only when the platform has more than one active fingerprint |
| `ota retire --platform <p> --fingerprint <f> [--channel <name>]` | Sets `active: false` |
| `ota status` | Prints the index: each channel, platform and fingerprint with its releases and the current one |
| `ota register --fingerprint <f> --record <file>` | Keeps the link-set record of an iOS binary (the file that `ota embed` wrote) under its fingerprint (section 6). Another record for a fingerprint that has one is refused; the same record is no change. With `--replace` it replaces the record that the store has (also one that does not read), with a warning and a line in `<data>/ota/audit.log` |
| `ota embed --app <dir> --bundle <dir> [--record-out <file>] [--debug]` | Prints the embedded manifest of the bundle for the binary build (section 12): `{"id","createdAt","runtimeVersion"}` and a line feed, the same bytes with and without `--json`. It reads the installed One of the app for the patch check (section 10). Needs no `--data`. For an iOS bundle `--record-out` is necessary: it writes the binary's link-set record there (section 6), `"all"` with `--debug`. An iOS bundle with no `--record-out`, or an Android bundle with `--record-out` or `--debug`, is a usage error (exit 2) |
| `ota patch --app <dir> [--check]` | Writes the patch of One into `<app>/patches/` (only when its bytes differ) and prints the `patchedDependencies` lines and `add these lines to pnpm-workspace.yaml and run pnpm install` (section 10). An app with no installed One is `package_missing`. With `--check`: `ok`, or exit 1 when the installed One does not have the patch (an app with no One passes) |

`ota patch` (also with `--check`) and `ota embed` print the warning `worklets_reload_crash` on stderr when the app's `react-native-worklets` is below 0.14.0 (facts file, N3). The exit code does not change.

`build-native --json` and its text result also give `updateId` when the build has a fingerprint.

## 10. The launcher patch

Ferrobase carries one pnpm patch of `one` for the pinned One version: `crates/ferrobase/src/ota/one-<version>.patch`, embedded in the binary. It changes `OneUpdatesLauncher.swift` and `OneUpdatesLauncher.kt` (changes 1 to 10), and One's iOS link-set analysis in `src/cli/iosLinkSetAnalysis.ts`, `dist/esm/cli/iosLinkSetAnalysis.mjs` and `dist/cjs/cli/iosLinkSetAnalysis.cjs`, and its Vite plugin in `src/vite/plugins/iosLinkSetPlugin.ts`, `dist/esm/vite/plugins/iosLinkSetPlugin.mjs` and `dist/cjs/vite/plugins/iosLinkSetPlugin.cjs` (change 11). Three copies of that module are not changed: `dist/esm/cli/iosLinkSetAnalysis.native.js`, `dist/cjs/cli/iosLinkSetAnalysis.native.js`, `dist/cjs/cli/iosLinkSetAnalysis.native.cjs` (and their maps). That is safe: they are the module as One's React Native build of its own package compiles it, and only the `.native` copies of One's Vite plugin import them, which a resolver loads only under the `react-native` condition. The analysis runs in Node (`one prebuild`, and the Vite plugin of a production build), which resolves the `import` and `require` conditions: the patched `.mjs` and `.cjs`. Ferrobase runs none of these files (it has its own port). It changes no Nitro spec and no generated file. Each launcher file gets the line `// ferrobase-ota-patch 1`; each changed line of the analysis source has a comment that starts with `ferrobase:`.

| # | Change | From |
|---|---|---|
| 1 | **Run-time URL.** The URL is the text of the file `ferrobase-updates-url` in the app's documents directory; else the value of the binary. The rule (`updatesURL`, the same on both platforms): when the file exists, its text decides: a file that cannot be read, bytes that are not valid UTF-8, an empty text after the trim, or a text that is no update URL, is "no URL" (the value of the binary is not used). The trim removes ASCII space, tab, CR and LF at both ends, and nothing else. When the file does not exist, the value of the binary is the URL if it is an update URL. An update URL is `http://` or `https://` (lower case), a host (letters, digits, `.` and `-`, or an IPv6 address in brackets), an optional port 1 to 65535, and an optional path of the characters `A-Za-z0-9-._~!$&'()*+,;=:@%/`; no user, no query, no fragment | spike Q6, built |
| 2 | **The server's update wins.** The state file gets `selected` and `previous`. `check()` is `available` when the manifest id is not the running id. `fetch()` only selects an update that is on disk and intact. `select()` launches `selected`, else the embedded bundle. `reap()` keeps the running, the selected and the previous update | spike 2 Q4, built |
| 3 | **`stage()` hashes a file before it reuses it** (F14). Also sent to One as a defect fix | spike 2 Q4, built |
| 4 | **Refusal.** `check()` and `fetch()` reject a manifest answer whose status is not 2xx (404 too) with `E_UPDATES_REFUSED: {"status": <n>, "body": "<the first 4096 bytes>"}`. The launcher reads at most 4097 bytes of such a body and then stops the request. A character that byte 4096 cuts is left out. A body that is not valid UTF-8 is not decoded leniently: the rejection is `E_UPDATES_CHECK` ("the server answered <n> with a body that is not UTF-8 text"). A request that fails with no answer stays `E_UPDATES_CHECK`. A 2xx manifest body is read up to 8 MiB + 1 byte; a longer one is refused with the code of an unusable manifest (`E_UPDATES_CHECK` from `check()`, `E_UPDATES_FETCH` from `fetch()`; `answerLimit`, `bodyVerdict`) | new (F6, F7, N1) |
| 5 | **The id is the update id.** `parseManifest` refuses a manifest whose `id` is not the update id of its content, or whose fields break the grammar of section 6. A manifest body that is not valid UTF-8 is refused too | new |
| 6 | **The server names the bundle in the binary.** When the manifest id is the embedded id and a download runs, `fetch()` clears `selected`, sets `previous` (to the running update when `selected` was set) and resolves `fetched`. It downloads nothing. **The server names the running update** (a download or the embedded bundle): `check()` and `fetch()` set `selected` to it (nil for the embedded bundle) and answer `none`. So a staged update that the server no longer names (a release rollback) is not launched; `previous` does not change, and the files of the staged update are deleted by the next `reap()` after a proven launch. **The server names another update** (not the running one, not the embedded bundle, not on disk): when `selected` is set and is not that update, `check()` and `fetch()` set `selected` to the running update (nil for the embedded bundle) under the lock, before a download starts; `previous` does not change. So a staged release that a rollback to an older release left is not launched, also when the download of the older release fails or does not end; the app launches what it runs now until the named update is staged. The rules are the pure functions `afterNamed`, `afterChecked` and `notNamed` | new (N2) |
| 7 | **Fallback.** When `selected` is set but is not a candidate, `select()` launches `previous` when it is a valid candidate, else the embedded bundle. When `selected` is nil, the embedded bundle (`winner`) | new (F9, N3) |
| 8 | **Refused list.** An update that fails before its first proven launch (the fatal handler, the instance exception, a stale `launching` at a cold start), and an update that `select()` drops before its first proven launch (files that do not have their hashes, a manifest that does not read, another runtime version: final review, S1; the pure function `launchPlace`) goes into `refused` in the state file, with the time and the reason cut to 1024 bytes at a character boundary. `check()` and `fetch()` reject a manifest whose id is in the list with `E_UPDATES_BAD_UPDATE: {"id", "reason"}`, and download nothing. An entry leaves the list after 24 hours, when its time is later than the present time (a clock that was ahead and was set back), or when the list has more than 16 entries (the oldest first). `refused` is required in the state file: a state file without it is invalid as a whole and is read as no state (the app starts with the embedded bundle). An entry of it that is not an object with a text `id`, a number `at` and a text `reason` is dropped, and the rest of the state stays | new (F10, N3) |
| 9 | **Bytecode check.** When `metadata.bytecodeVersion` is a number, the u32 at byte 8 of the downloaded launch file and of the embedded launch file must both equal it. When it is absent or not a number, the launch file must not be Hermes bytecode (its first 8 bytes are not the Hermes magic; final review, S5). Else `fetch()` rejects with `E_UPDATES_FETCH` and stages nothing (the pure function `bytecodeFits`) | new (F16) |
| 10 | **Enabled with no build-time URL.** `isEnabled` is true in a release build that has a runtime version. With no URL, `check()` and `fetch()` reject with `E_UPDATES_DISABLED`. So the fatal handlers and the selection are active from the first start (F11). With no URL, `select()` launches the embedded bundle and clears `selected` and `previous` (the pure function `launch`; ruling after Task 19): an app that disconnected runs the bundle of its binary | new |
| 11 | **The link-set analysis counts each hand-off of the namespace.** One's `analyzeModule` gave no groups (a false "equal" fingerprint, so an update could reach a binary without the native code of a group) for: `export { One } from 'one'` read through the app module that re-exports it; a member that gives a namespace in a place that does not read it (`use(N.One.iOS)`, `({ ...One.iOS })`, `return One.UI`, a condition, a JSX value, an update or `for … of` target); and a decorator of a class member (`@One.Camera() m() {}`) or of a plain parameter. The patch: a re-export of `One` or of `default` from a `one` entry point (not a type re-export) is `all`; a member, a chain, parentheses, a TypeScript wrapper or `await` that gives a namespace in a place that is not safe (One's `safeParent`) is `all`, as an identifier and a call already were; decorators of class members and of plain parameters are read. **A closed list of safe uses (review of Task 12).** A namespace (`One`, a platform namespace, `import * as N`, `await import('one')`, `require('one')`) is safe only as the object of a static member read, in an alias that the module does not export, as a statement of its own, and in the import and re-export forms that One's rewrite follows; each other use is `all`. So also: an exported alias (`export const O = One`, `export const I = One.iOS`, an exported `let` assigned later, an exported destructure, an alias exported in a namespace, `export const M = N`, `export import O = N.One`); `import O = require('one')`; `` require(`one`) `` (the test for a `one` entry point also takes a backtick); and a JSX element whose type is a namespace (`<One />`, `<One.iOS />`). **Tighter safe places (review of Task 13).** An assignment of a namespace is an alias only as a whole statement (`(a = One)`, `b = a = One`, `return (a = One)` are `all`); `await` is safe only on `import('one')` (`await One` is `all`); a static member read of a namespace is safe only for a step into a namespace (`One`, `iOS`, `UI`, `Android`), a name of the catalog, or a member that One's own member rewrite resolves (ruling (b) of the review of Task 14: `One.Updates` and `One.FileSystem` are safe; `One.valueOf()`, `One.constructor`, `One.NotAMember`, `N.Link` are `all`). `analyzeModule` takes the catalog's names and `resolves`, a function that `nativeOneMembers` gives from the member table of the rewrite, so there is one source of truth and the two lists cannot drift; the port takes the same function from its `OneMembers`; any `require` that is not a direct call of the global name is `all` (`const r = require`, `require.call`, `module.require`). **A second guard:** the plugin counts every group for a module whose member rewrite (`oneNativeMembers`) reports an escape, so the analysis and the rewrite never disagree in the unsafe direction. Ferrobase's port (`native/link_set.rs`) does the same, and the vectors are written by the patched One (`tools/one-link-set-vectors.mjs`). One's member rewrite (`oneNativeMembers`) does not change its output; the patch only adds `resolves` to the function that it returns | new (reviews of Tasks 20a and 12) |

Also in One's code that the patch touches: each fetch stages into its own temporary directory (`.tmp-<id>-<uuid>`), so two fetches of one id never write into the same files. When a fetch ends and an intact copy of that id is already recorded, its own copy is deleted and the recorded copy is selected. When a fetch ends and the manifest URL is no longer the one that the fetch read (a connect to another server, or a disconnect, during the download), the fetch records and selects nothing and rejects with `E_UPDATES_FETCH`, as a launch with no URL drops the selection (the pure function `keepsFetch`; review 20). `reap()` keeps the running, the selected and the previous update only.

**The glue is in the pure block (final review, S2).** The decisions of the glue are pure functions that the host proof runs with vectors: `servedVerdict` (the size, the text, the content and the runtime version of a 2xx manifest body, for the runtime version of the binary: a manifest of another runtime version is `other-runtime`), `usableFields` (the gate of `contentVerdict` for each manifest that the launcher reads, also each entry of the state file), `finishAction` (the end of a download: the manifest URL first, then a copy that another fetch staged, then the hashes), `launchPlace` (change 8) and `bytecodeFits` (change 9). The mutation "pass the manifest's own runtime version" fails the vectors on both platforms.

- Size: the spike's two patches are about 45 changed lines for each platform. The whole patch is about 120 lines for each platform (estimate).
- The patch is a native change: a new patch is a new fingerprint and new store binaries (spike 2 Q5). So a bundle always knows the patch level of its launcher, and the app needs no version value at run time.
- Each One release needs the patch again. A test holds the SHA-256 of the eight unpatched (and patched) files of the pinned One (`one-ota-patch.lock`); a One version with other files fails the test, and `ota patch` refuses another One version (`unsupported_version`).
- `ferrobase fingerprint` and `ota embed` refuse an app whose installed One has no marker line (`ota_patch_missing`), so no binary is built without the patch.
- Changes 1, 2, 3, 4 and 6 are also proposed to One as options (run-time URL; selection by the server; the status and body from `check()`).

## 11. The client module

`@ferrobase/client/updates`: `client/src/updates.native.ts`, and `updates.ts` for web, where each function answers `disabled`. It calls One's `Updates` object and writes the URL file with One's file API, as the spike did.

```ts
type UpdateState =
    | { status: 'disabled' }                    // web, a debug binary
    | { status: 'no-server' }                   // no URL is written
    | { status: 'current'; updateId: string }
    | { status: 'staged'; updateId: string }    // downloaded at run time; runs at the next start
    | { status: 'offline'; code: string; usable: boolean }
    | { status: 'refused'; reason: 'update_app' | 'no_update' | 'bad_update' | 'server_error'; message: string; httpStatus?: number; stale?: true }

connectUpdates(options: { server: string; channel?: string; allowPunycode?: boolean }): Promise<UpdateState>
confirmConnect(request: ConnectRequest): ConnectOptions   // after the user agreed to the server of a link
checkUpdates(): Promise<UpdateState>
checkAfterStale(): Promise<UpdateState>   // the `onStale` of the sync connection (close 4005): checkUpdates, then the rule of section 14
applyUpdate(): Promise<void>          // reload onto a staged update
disconnectUpdates(): Promise<void>    // writes the URL file empty ("no URL") and clears the module's state file
running: { updateId: string; embedded: boolean; fingerprint: string; bytecodeVersion: number }
```

### At start

The app shell calls `checkUpdates()` before it opens the app's screens:

1. No URL file, or an empty one (after `disconnectUpdates`): `no-server`. The app shows its "connect to server" screen.
2. `check()` gives `none`: `current`. The module stores `{url, updateId}` as the last current pair.
3. `check()` gives `available`: `fetch()`, then `reload()`. The new JavaScript context starts at step 1 and gets `none`.
4. `E_UPDATES_REFUSED` with a refusal body of section 7: `refused`, with the reason from the status and the body (426 `update_app`, 404 `no_update`, 400 `server_error`). `E_UPDATES_REFUSED` with another answer (the body is no refusal of section 7: a 502 of a proxy, the page of a captive portal): `offline` with the code `E_UPDATES_REFUSED`, as step 6. That answer is not from the Ferrobase server, so it must not close an app that runs the right update.
5. `E_UPDATES_BAD_UPDATE`: the pair rule of step 6 (final review, S1). When the URL and the running update id are the last current pair, `offline` with the code `E_UPDATES_BAD_UPDATE` and `usable: true`: the bundle that runs was current with this server, and the app opens on it. Else `refused` with `bad_update`. The module logs the id and the reason. `usable` opens the screens only: while the server names the refused update, the sync server refuses the bundle that runs with 4005 (ruling 18 of plan 4c), so the app has no sync until the operator acts (section 14).
6. Another error (no network, a slow server, a hash that fails): `offline` with the error code. `usable` is true only when the URL and the running update id are the last current pair.

**The app opens its screens only for `current`, and for `offline` with `usable: true`.** For each other state it shows a screen with the message and a way to change the server. So a bundle of one server never works on the data of another server (section 13).

- The module reloads at most one time for one update id. Before `reload()` it stores the id. When the next check is `available` for that id again (the launcher did not start it), the module does not reload: the state is `offline` with the code `E_UPDATES_NOT_APPLIED` and `usable: false`. An `E_UPDATES_BAD_UPDATE` clears the stored id: the refused list of the launcher is then the guard. The guard holds only for its id (ruling after Task 18): a check that gives another id clears it, and the next start tries that newer release. A start that found the guard reloads no more, so there is at most one reload in each start sequence (a start and the start that its reload gives).
- The shell waits for the check at most `CHECK_GATE_MS` (3000). After that it goes on as for `offline`, and the check continues. A `fetch` that then ends gives `staged`. A check at run time that is in flight when the gate starts (a foreground event before the gate) is not taken over: the gate waits for its end and then runs its own check (review 18).
- `connectUpdates` refuses a URL that is not `https:`, except `http:` to `localhost`, a `.local` name, or an IP address of a private or link-local range. iOS ATS and the Android release config refuse such a URL too (spike 2 Q7); the module gives the error before a request. It also refuses a host that is not a DNS name or a dotted IPv4 address, a path with an empty, `.` or `..` part or the parts `ota/v1`, and a host with a punycode label (`xn--`) unless the app gives `allowPunycode` (ruling after Task 18; review 18).

### At run time

- When the app comes to the foreground and the last check is older than `CHECK_INTERVAL_MS` (15 minutes), the module checks again. An `available` update is fetched in the background: the launcher selects it, so it runs at the next cold start. The state is `staged`, and the shell can offer "restart now" (`applyUpdate`). The module never reloads a running app by itself: the user can have work that is not saved.
- When the sync connection stops with `unsupported_protocol`, the shell calls `checkUpdates()` at once, and reloads when an update was fetched.
- When the sync connection stops with 4005 (`onStale`), the shell calls `checkAfterStale()`: a new update is fetched and the app reloads; `E_UPDATES_BAD_UPDATE` gives `refused` with `bad_update` and `stale: true` (the rule of section 14).
- A failed check is logged with its code and tried again at the next start, or at a foreground at most one time in `RETRY_MS` (60 000; review 18) (spike 2 Q3).
- The 15 minutes and the 60 seconds have passed when the monotonic clock (React Native's `performance.now()`) or the wall clock (`Date.now()`) moved forward by them since the last check (review 19). A change of the wall clock cannot stop the checks (review 18): a wall clock that steps back is ignored. On Android the monotonic clock stops while the phone sleeps; the wall clock covers that time.

### A change of server

`connectUpdates({server, channel})` writes `<server>/ota/v1/<channel>/hbc-<n>` to the URL file and runs the steps "At start". The caller must delete the session of the old server first (section 18). The channel is a run-time value that the app keeps with the server URL; the default is `production`. A deep link can carry both (`<scheme>:///?server=<url>&channel=<name>`).

**A link never changes the server by itself** (review 18). Anyone can send a link. `parseConnectLink` gives only a pending request (`{kind: 'connect-request', server, channel}`; only the query before a `#` is read). The app must show the server to the user and ask the user to confirm the change; only then does it call `connectUpdates(confirmConnect(request))`. The UI is the app's. The request is a branded type that only `parseConnectLink` makes, and `connectUpdates` does not take it (a type error, and a `TypeError` at run time): `confirmConnect(request)` gives the options (review 19). A test app can confirm with no UI. **`confirmConnect` is a convention for the app's own code, not a security boundary** (ruling of review 20): the app's own code can always call `connectUpdates` with any URL. It stops a link from changing the server with no question to the user; it does not stop code of the app.

`disconnectUpdates` writes an empty URL file and clears the module's state: the state is `no-server`. At the next cold start the launcher has no URL, so `select()` launches the embedded bundle and clears `selected` and `previous` in its state file (change 10, `FerrobaseOta.launch`). So a disconnect resets the app to the embedded bundle (review 18; ruling after Task 19). The files of the earlier updates are deleted by the next `reap()` after a proven launch. A server that the app connects to later starts from the embedded bundle.

## 12. The binary

The app project builds its binary with its own tools. For updates it must do this, and `e2e-native/build-binaries.sh` does it for the fixture:

1. Apply the patch of One: `ferrobase ota patch --app <dir>`, then the `patchedDependencies` line, then `pnpm install`.
2. Set One's `updates: { runtimeVersion }` to the output of `ferrobase fingerprint`, and set no `url`.
3. Build the bundle with `build-native --fingerprint <value>` and put it into the binary as the launch bundle, with its assets.
4. Write the output of `ferrobase ota embed --app <dir> --bundle <dir>` as `one-updates-embedded.json`: `{"id": <update id>, "createdAt": "1970-01-01T00:00:00.000Z", "runtimeVersion": <fingerprint>}`.
5. iOS: commit `ios/one-link-set.json` (the iOS fingerprint reads it), and put the binary's link-set record (`{"groups": [...], "frameworks": [...]}` of what the Release pod compiled, `"all"` for a debug binary) into the app beside the embedded manifest (section 6). The operator registers that record in the store of each server that serves the binary.

The embedded id is then the update id of the files in the binary. A server that has the same bundle names that id, and the app downloads nothing (design section 2).

## 13. Security

**Who can publish.** Only a process that can write the data directory: the server itself (`serve --native`, from the app directory that the operator gave), and the `ferrobase ota` commands on the server's machine. No HTTP request changes the store. The store is trusted as the database is: a person who can write `<data>/ota` can give code to each phone.

**Who can read.** Everyone who can reach the server. A bundle holds only what the web bundle holds: no secret (part 5a allows only `FERROBASE_PUBLIC_` values in a bundle).

**How the app knows that an update is authentic.**

1. The manifest comes over public HTTPS from the server that the user typed. There is no signature (design: one store binary serves all orgs, so no org key can be in it).
2. The launcher checks that the manifest `id` is the update id of the manifest's content, and that each field has the grammar of section 6 (no control character; each hash 43 characters of base64url), so that one id names one content (change 5).
3. The launcher checks the SHA-256 of each file against the manifest: after the download, again over the whole staged directory, and for the launch file again at each launch (F3, F14, change 3).

**How the app knows that an update fits its binary.**

1. The request carries the binary's fingerprint and the bytecode version of its Hermes runtime. The server answers only with an update of that fingerprint and that bytecode version.
2. The launcher refuses a manifest of another `runtimeVersion`: `check()` rejects with `E_UPDATES_CHECK`, `fetch()` with `E_UPDATES_FETCH` (One's own code answered `none`, F5; then the app would open its screens for a server that did not name the running update).
3. The launcher refuses a launch file of another bytecode version before it stages it (change 9).
4. The limits of the fingerprint are those of F18.

**One binary, many servers.** A bundle is code that runs with the app's rights. Three rules keep a server's bundle away from another server's data:

1. An id is content (change 5). Without it, server A could give its own code the id of server B's update; the app would keep A's code when it changes to B, because B names an id that it has.
2. The app opens its screens only when the connected server named the running update (section 11).
3. The caller deletes the old server's session before `connectUpdates` (section 18).
4. The app changes the server only after the user confirms it (review 18). A link gives a pending request (section 11); it never calls `connectUpdates`. So a link that someone sends cannot move the app to their server. This is a convention for the app's own code (`confirmConnect`), not a security boundary: the app's code can call `connectUpdates` with any URL (review 20).

**Accepted risk: plain HTTP to `<name>.local`.** `connectUpdates` allows `http://` to a `.local` name, for development on a local network (review 18). Any device on that network can answer for such a name (mDNS), and plain HTTP protects nothing; the user still has to confirm the server.

**Accepted risk.** A hostile server's bundle controls the app while it runs. It can refuse to leave: it can show its own "connect to server" screen and read what the user types. Only a path that no bundle controls can end that (a native reset, or a new install). Part 5c has no such path (decision 8). The user typed that server, as a user of a browser opens a site.

**The server.** No request starts a build or writes a file. Each path part is checked by a pattern and looked up in memory. Limits: section 14.

**Development.** Plain HTTP on a local network protects no manifest (design, accepted for development). The update id and the hashes then only prove that the files fit the manifest.

## 14. Bad updates

| Failure | What happens |
|---|---|
| A file fails its hash, or the download stops | Nothing is staged. The running update stays. The state is `offline` (F14, spike 2 Q3: 10 fault cases on each platform) |
| The manifest `id` is not the update id, a field breaks the grammar of section 6, the body is not valid UTF-8, or the `runtimeVersion` is not the binary's | The manifest is refused: `E_UPDATES_CHECK` from `check()`, `E_UPDATES_FETCH` from `fetch()`. Nothing is downloaded |
| A refusal (not 2xx) whose body is not valid UTF-8 | `E_UPDATES_CHECK` from `check()` and from `fetch()` (no refusal of section 7 can be read). Nothing is downloaded |
| The launch file has another bytecode version | `E_UPDATES_FETCH`. Nothing is staged (change 9) |
| The update throws before the root layout commits | Launch rollback in the same session: the launcher marks the update, puts it into the refused list, and reloads onto `previous`, else the embedded bundle (F8, changes 7 and 8) |
| The update crashes the app or hangs before the proof | At the next cold start the launcher finds `launching` set, and does the same (F8) |
| The server still names the refused update | `E_UPDATES_BAD_UPDATE`: no download. With the last current pair the app opens on the bundle that runs (`offline`, `usable: true`); else it shows "This update failed on this device" and does not open its screens (final review, S1). "Opens" means the screens only: the sync server refuses the bundle that runs with 4005 while the server names another update (ruling 18 of plan 4c), so the app has no sync until the operator acts. At that 4005 `checkAfterStale()` gives `refused` with `bad_update`, `stale: true` and the message "This update failed on this device. Wait until the server withdraws it.": the app waits, it does not ask for an update (`stateAfterStale`). A check at run time that is in flight is not taken over (as the gate, review 18); a later check keeps the wait state while the refusal stays; a change of server drops it. The stale sync connection does not connect again, so when a check gives `current` the shell reloads or connects again. The server is not told; the operator finds the bad release by other means and runs `ferrobase ota rollback` or publishes a new release. After 24 hours the phone tries one time again |
| An update fails after its first proven launch | It stays a candidate (One's rule: it proved itself). The fix is a new release or a release rollback |
| The operator finds a bad release | `ferrobase ota rollback`. Each phone gets the earlier update at its next check; a phone that still has it downloads nothing. A phone that already staged the bad release and still runs the earlier update (or the embedded bundle): its next `check()` or `fetch()` sees that the server names the running update, sets `selected` to it (nil for the embedded bundle) and answers `none`; the next start does not launch the staged release, and the next `reap()` after a proven launch deletes its files (change 6). When the earlier update is not the running one (the phone runs the embedded bundle, staged the bad release, and the server now names an earlier downloaded release), the next `check()` or `fetch()` drops the staged release from the selection before it downloads the earlier one; until that download ends, the phone launches what it runs now (change 6). A phone that starts again before a `check()` or `fetch()` ends launches the staged release. When that release fails before its proof, the launcher refuses it and falls back (the row "throws" or "crashes" above), so it runs one time. When it proves its launch (it renders), it is a proven update, and it launches at each cold start until a `check()` or `fetch()` ends while the server names another update |

A bad update cannot make a phone unusable for ever: the embedded bundle is always a candidate, and the refused list stops the loop of F10.

## 15. Limits and constants

| Name | Value | Where |
|---|---|---|
| `MAX_RELEASES` | 10 for each (channel, platform, fingerprint) | store |
| `MAX_CHANNELS` | 16 | store |
| Channel name | `[a-z][a-z0-9-]{0,31}` | store, URL |
| Files of one update | at most 10 000; one file at most 256 MiB | import |
| Refusal body | at most 1024 bytes (server); the launcher reads at most 4096 bytes | wire, patch |
| Manifest body | at most 8 MiB; the launcher refuses a longer one | wire, patch |
| Refused list | 16 entries, 24 hours each | launcher |
| Updates on a phone | 3 at most: running, selected, previous | launcher (`reap`) |
| `CHECK_GATE_MS` | 3000 | client module |
| `CHECK_INTERVAL_MS` | 900 000 | client module |
| Manifest answer | from memory; no build, no database read | server (F13) |

Update files are read from disk for each request (a bundle can be large), not held in memory. The phone checks each hash.

## 16. Error codes

| Code | Where | Meaning |
|---|---|---|
| `update_app`, `no_update`, `invalid_request`, `ota_unavailable` | HTTP body | Section 7 |
| `ota_record_conflict` | `ota register` (also `--replace`) | The current release of an active iOS line of the fingerprint uses a group or a framework that the new record does not hold; the message names each such release (section 8) |
| `ota_bundle_invalid` | `ota publish`, `serve --prebuilt-native` | The directory does not verify against its `native.json`; the message has the cause |
| `ota_no_fingerprint` | import | The bundle was built without `--fingerprint` |
| `plain_js_refused` | import | A plain JavaScript bundle, without the test flag |
| `ota_unknown_update` | `publish --id`, `rollback --to` | The store has no such update |
| `no_earlier_release` | `rollback` | The list has no release before the current one |
| `ota_ambiguous_fingerprint` | `rollback` | More than one active fingerprint and no `--fingerprint` |
| `ota_unknown_line` | `retire`, `rollback --fingerprint` | The index has no line of that channel, platform and fingerprint |
| `line_retired` | `rollback` | The line (or each line of the platform, with no `--fingerprint`) is retired: publish to it first |
| `ota_limit` | import, `publish` | A limit of section 15 |
| `ota_store_invalid` | each command; the `error` lines of `serve` | `index.json` does not parse or has another `formatVersion`, or an update does not verify (`serve` does not stop: section 8) |
| `ota_patch_missing` | `fingerprint`, `ota embed`, `ota patch --check` | The installed One does not have the patch (also: it is another version than the pinned one). The message names the file and `ferrobase ota patch --app <dir>` |
| `unsupported_version` | `ota patch` | The installed One is not the pinned version |
| `package_missing` | `ota patch` | The app has no installed One |
| `patch_conflict` | `ota patch` | The workspace root has another patch for this One: a key `one`, or `one@<version or npm range>` that includes the installed One (`one@^2`): in `patchedDependencies` of `pnpm-workspace.yaml` (each YAML form: block or flow map) or in `pnpm.patchedDependencies` of `package.json`. Nothing is written (review of Task 16; rulings after Tasks 17 and 18). `ferrobase fingerprint` reads `pnpm-workspace.yaml` with the same YAML reader (ruling after Task 18) |
| `workspace_invalid` | `ota patch` | The `pnpm-workspace.yaml` of the workspace root is not YAML, or its `patchedDependencies` is not a map of texts; or the root `package.json` is not JSON, or its `pnpm.patchedDependencies` is not a map of texts; or a key `one@<text>` has no version or npm range after the name. Nothing is written (rulings after Tasks 17 and 18) |
| `patch_outside_app` | `ota patch` | The app's `patches` is a link to a directory out of the app. Nothing is written (review of Task 16) |
| `ota_fingerprint_mismatch` | `ota embed` | The bundle's fingerprint is not the fingerprint of the binary (`fingerprint --configuration release`, or `debug` with `--debug`). The message names both values (review of Task 16) |
| `worklets_reload_crash` (a warning) | `ota patch`, `ota embed` | The app's `react-native-worklets` is below 0.14.0: an in-session reload can crash the app on iOS (facts file, N3). Exit code unchanged |
| `E_UPDATES_REFUSED`, `E_UPDATES_BAD_UPDATE` | launcher to JavaScript | Section 10, changes 4 and 8 |
| `ios_group_not_linked` | `ota publish`, `serve --native`, `serve --prebuilt-native` (iOS) | The update uses a One feature group or SDK framework that the link-set record of its fingerprint does not hold (section 6) |
| `ios_link_set_invalid` | `fingerprint`, `build-native`, the store (iOS) | `ios/one-link-set.json`, a link-set record, One's `ios-link-set.json` or One's SDK manifest cannot be read, has another form, or names a group that One's catalog does not have |
| `ios_link_set_missing` | `fingerprint` (release), `ota embed` (iOS release), the store | The app has no `ios/one-link-set.json` (run `one prebuild --platform ios`), `ota embed` finds no compiled `One.release.xcconfig` (run `pod install`), or the store has no link-set record for the fingerprint of an iOS update |
| `ios_link_set_mismatch` | `ota embed` (iOS release) | The set that the Release pod compiled is not the set of `ios/one-link-set.json`, or the bundle's set is not the compiled set (section 6) |
| `fingerprint_mismatch` | `build-native --platform ios --fingerprint` | The value is not the fingerprint of the app's native tree with the bundle's link set (section 6) |

Each `BuildError` and each command error has one stable code, as in parts 5a and 5b.

## 17. Proof

### First tasks of the plan (spikes)

| # | Task | Proves |
|---|---|---|
| S0 | Done for this spec: on Linux, `build-native --plain-js --no-minify` of `e2e-native/fixture` and a search of `bundle.js` | N6, the part that needs no device (result below) |
| S1 | Write the whole patch (section 10) for One 2.24.0, build the fixture's two binaries with it, and run on the simulator and the emulator: a 426 through `check()` with one manifest request in the server log; the embedded id named with no asset request; a bundle that throws before the root layout; a bundle that the test kills before the proof; the same update named again (no download); a launch file of bytecode 98 | N1, N2, N3, N6 |
| S2 | A CI job that prints `ferrobase fingerprint` of `e2e-native/fixture` for iOS and Android on the three targets and fails when they differ | N4 |
| S3 | The same job prints the SHA-256 of the fixture's `bundle.hbc` and the update id | N5 |

The result of S0 is in section 21.

### Tests

1. **Update id (Rust, unit).** Fixed vectors: a manifest text and its id. The same vectors are a file that the device test of the launcher reads (S1), so the three implementations (Rust, Swift, Kotlin) agree. An id changes with the runtime version, the launch hash, an asset hash, an asset path and the asset order.
2. **Manifest (Rust and vitest).** The manifest of a bundle is the same bytes in two directories. One's own `parseUpdateManifest` accepts it (the client test reads a manifest that the Rust test wrote). A path with a control character is refused.
3. **Store (Rust, integration).** Import twice gives one directory; a changed file is `ota_bundle_invalid`; the 11th release removes the oldest that is not current and its directory; rollback, rollback with `--to`, rollback with no earlier release; `retire`; a `serve` release after a rollback changes nothing; a new fingerprint of `publish` sets the other fingerprints inactive (a `serve` release sets none) and a `publish` sets one active again; two `publish` processes at the same time both end in the list; a change that stops after each step leaves a store that reads, and the next change sweeps the directory that no list names.
4. **HTTP (Rust, against `ferrobase serve`).** Each row of the request and refusal tables; `HEAD`; the headers; hostile paths (`..`, an encoded slash, a NUL byte, a long part) give 400 or 404 and never a file; an asset of another fingerprint's update is 404; an `ota publish` beside the running server changes the next manifest answer; an asset of the release before is still served; an `index.json` that does not parse keeps the old answers and logs one error.
5. **`serve --native` (Rust, on a host with the Hermes compiler: CI).** The ready line has the update of each platform; the manifest's files have the listed hashes; a second start runs no Hermes step (the test counts the `hermes_compile` spans); `--prebuilt-native` with a changed file stops the start.
6. **Patch (Rust).** The lock of the two unpatched files; `ota patch` writes the patch and `--check` reads the marker; `fingerprint` refuses an app without it.
7. **Client module (vitest, with a stand-in for One's native object).** Each step of "At start"; the gate; `usable`; the URL rule; `staged` and `applyUpdate`; no reload by the module at run time.
8. **Devices (local, `e2e-native/run.sh <platform> ota`).** The fixture gets the client module, a "connect" screen and a start line with its update id. The binary has the patch. The server is `ferrobase serve` (two instances for two servers), and the steps use `ferrobase ota`. Each step asserts from the app log and the server log, as in part 5b. Steps: the 8 steps of spike 2 Q4 (first update, newer, release rollback with no download, another server with an older bundle, back with no download, the same again, the server down, a damaged file); the steps of S1; a channel change; a 404 server. Three runs on each platform must pass.
9. **Real phones.** The owner's checklist of spike 2 Q7 with the product binary: one iPhone, one Android phone. Not a gate of this part.
10. **The iOS link set (Rust, vectors).** `tools/one-link-set-vectors.mjs` runs One's own analysis, DOM test, SDK scan and member rewrite on the cases of `tests/fixture-ota/link-set-vectors.json` and `one-members-vectors.json`; the port gives One's result for each (groups, `all`, names, keys; the rewritten code and its escapes). The build: the rewrite runs in the iOS bundle only; the SDK frameworks are those of the namespaces that the app reads, and every framework of the bundle after an escape; two bundles with other groups have other iOS fingerprints; a `--fingerprint` that is not the value of the bundle's set is refused; the e2e fixture's binary value (its committed `ios/one-link-set.json`) equals the value of a `--fingerprint` build of the same source. The store: a publish of a bundle that uses `media` to a fingerprint whose record holds `maps` only is refused; the same with a record `"all"` passes; a server whose app directory has no `ios/one-link-set.json` still refuses by the record (Tasks 13, 15).

The Rust tests of items 1 to 4 and 6 need no Hermes compiler: they use plain JavaScript bundles with the test flag, so they run on a host without CMake.

## 18. What later parts need from this part

- **Sub-project 4 (packages).** `ferrobase::ota::Store` with `import`, `release` and `rollback`, in process: step 8 of an install releases the bundle that step 3 built; a failed step before it changes no release. An upgrade that changes native modules changes the fingerprint, and the rule "one fingerprint for the server's own bundles" then gives old binaries 426. Sub-project 4 also takes the refusal of a stale client at `hello`.
- **Sub-project 7 (admin).** The store functions behind scoped tokens; `ota status` as the OTA state; the 426 log line as the report "a new store binary is necessary".
- **Sub-project 8 (test server, native e2e).** The plain JavaScript test flag; the request log; a listener that a phone can reach.
- **Part 5e (native dev mode).** A listener on a LAN address and the HTTP rule of the client module.
- **Part 1c (auth) and the client shell.** Delete the session and the local data of a server before `connectUpdates` to another server. Open the app's screens only for the states of section 11.
- **Each One upgrade.** Write the patch again, update the lock, run the device steps.

## 19. Decisions made in this spec

`Ruling`: easy to reverse; the owner can veto. `Owner`: hard to reverse, security-sensitive, a public format, or a product choice.

| # | Decision | Options | Choice | Why | Cost if wrong | Mark |
|---|---|---|---|---|---|---|
| 1 | What the manifest `id` is | (a) the bundle id of 5b, compared by the launcher; (b) a hash of the manifest's content that the launcher verifies | (b), the update id | With (a) a server can give its own code another server's id (section 13). (b) is about 15 lines in each launcher (estimate) | A wrong formula is in each store binary: a new binary to change it | Owner |
| 2 | Auth of the OTA requests | (a) none; (b) a token in the URL path | (a) | The launcher sends no header (F1); a bundle is public as the web bundle is | A bundle with a secret is public; a token in the path needs a new URL form | Owner |
| 3 | The URL form | (a) `/ota/v1/<channel>/hbc-<n>/<platform>/<fingerprint>/…`; (b) the spike's `/hbc-<n>/…` at the root; (c) the channel as a host name | (a) | A version and a prefix keep the root for the app; One appends the last three parts (F1) | Each store binary holds the form: the server must serve the old form for as long as old binaries exist | Owner |
| 4 | Which fingerprints a server serves | (a) only the fingerprint of its own app directory, and those that the operator publishes; (b) each fingerprint whose native modules cover the bundle | (a) | No list of native modules exists at run time (F17); (b) needs manifests of sub-project 4 | More "Update the app" answers than necessary; each org must run a package set that fits the store binary | Owner |
| 5 | Who can publish in 5c | (a) file access to the data directory only; (b) an HTTP endpoint with a token | (a) | No auth exists yet (1c); a wrong endpoint gives code to each phone | Remote publish waits for sub-project 7 | Owner |
| 6 | Form of the launcher changes | (a) one pnpm patch of One; (b) a fork of One; (c) an own native module that replaces One.Updates | (a) | Decided 2026-12-05; the patch is now about 120 lines for each platform, still in two files | Each One release costs a patch review; (c) later is a new fingerprint | Owner |
| 7 | Where the channel comes from | (a) a run-time value beside the server URL; (b) a value of the binary | (a) | One store binary serves all orgs; a tester changes the channel with no new binary | A user can ask for `staging`: a channel is not an access rule | Owner |
| 8 | A native path that ends a hostile bundle | (a) none in 5c; (b) a reset that the launcher handles before it selects a bundle | (a) | (b) needs a change of the app delegate and the activity, outside the two launcher files | A hostile server's bundle keeps the app until a new install | Owner |
| 9 | A refused update | (a) refused for 24 hours, then one new try; (b) for ever; (c) no list (the spike) | (a) | (c) is a download loop (F10); (b) keeps a good update away after one chance failure | A bundle that always fails costs one download and one failed start each day on each phone | Owner |
| 10 | The fallback of a failed update | (a) `previous`, else embedded; (b) embedded always (the spike) | (a) | `previous` is nearer to the server's state; the app does not open its screens in both cases | N3 false: (b) | Ruling |
| 11 | The refusal carrier | (a) a rejection with a code and JSON; (b) JSON in `manifestJson` of a `none` result; (c) a new result type in the Nitro spec | (a) | (c) changes generated C++, Swift and Kotlin; (a) changes two files (F7) | N1 false: (b) | Ruling |
| 12 | 404 from `check()` | (a) a refusal as each other status; (b) One's `none` | (a) | With `none` the app cannot tell "no app here" from "you have the right update", and would run another server's bundle | None seen | Ruling |
| 13 | One refusal text for an older and a newer binary | (a) one neutral text; (b) the client sends a build number | (a) | The server knows no order of fingerprints | A user installs the current app and it still does not fit | Ruling |
| 14 | When the server builds | (a) at start; (b) at the first request (design text); (c) in the background after the listener is up | (a) | The manifest answer must be fast (F13); (b) lets a request with no auth start a build; the web build is at start too | A start is slower by one JavaScript bundle step for each platform | Ruling |
| 15 | `--native` is off by default | (a) off; (b) on when the app has `react-native` | (a) | A binary can have no Hermes compiler; web tests do not pay for it | One more flag for a native app | Ruling |
| 16 | `serve` releases its build to the channel by itself | (a) yes, unless the update was released before; (b) only `ota publish` releases | (a) | `serve --native` works alone; a restart does not undo a rollback | A restart with changed source releases at once: no staging step for the server's own build | Ruling |
| 17 | How a running server sees a change of the store | (a) a file check at each request; (b) a file watcher; (c) a socket in the data directory | (a) | One system call; no thread and no new dependency | A file system with coarse times could miss a change; the inode and the size are also compared | Ruling |
| 18 | `createdAt` | (a) a constant; (b) the release time | (a) | The date has no meaning under change 2; the manifest stays a pure function of the bundle | One's `getStaged` (by date) gives nothing useful; the client module does not call it | Ruling |
| 19 | The `hello` comparison | (a) not in 5c; (b) in 5c with a protocol version | (a) | It needs the web path and an upgrade to test against | A stale native client is found only by its next check | Ruling |
| 20 | An update at run time | (a) fetch in the background, run at the next start, offer a restart; (b) reload at once | (a) | A reload loses work that is not saved | A user stays on an old bundle until a restart | Ruling |
| 21 | The start gate | (a) wait 3 s for the check, then go on; (b) wait until the check ends; (c) no wait | (a) | (b) blocks an offline start for 30 s (F13); (c) shows the old app and then reloads | A slow network shows the old bundle one more time | Ruling |
| 22 | Asset URLs | (a) `assets/<hash>` relative to the manifest; (b) one path for all channels | (a) | The spike proved it; the server can bound it to the releases of the key | Longer URLs | Ruling |
| 23 | History length | 10 | 10 | The design says "the last N" | More disk, or a rollback target that is gone | Ruling |
| 24 | Plain JavaScript bundles | (a) only with a test flag; (b) never; (c) always | (a) | The design has no plain JavaScript in production; tests on a host with no compiler need it | A test path that production does not use | Ruling |
| 25 | Where the store lives | (a) files under `<data>/ota`; (b) tables of the database | (a) | A command beside a running server cannot write the database (one writer) | The backup of sub-project 1e must include the directory | Ruling |
| 26 | The bytecode check | (a) the launcher compares the version of the file, the manifest and the embedded bundle; (b) the server's check only | (a) | A wrong version is a fatal error at start (F16); the check is 10 lines | A binary whose embedded bundle is plain JavaScript refuses bytecode updates | Ruling |
| 27 | `isEnabled` with no build-time URL | (a) change it in the patch; (b) the scaffold writes a placeholder URL | (a) | A placeholder is a request to a wrong host at the first check | One more changed line of One | Ruling |
| 28 | One's iOS link set and updates | (a) the link set in the fingerprint: the binary's from `ios/one-link-set.json`, an update's from its bundle, by a Rust port of One's analysis and member rewrite, checked by vectors of One's code; and a record of the binary that the server checks; (b) run One's analysis in Node; (c) a key scan of the text (the interim guard) | (a) | The build runs no Node (One's analysis needs `oxc-parser`, a native Node module); (c) had no `all` state and false groups (review of Task 10); the SDK frameworks are exact only with One's member rewrite (ruling 2026-12-10), which also makes the iOS bundle One's | An update that only drops a group needs a new binary; each One upgrade regenerates the vectors | Ruling |

## 20. Open risks

1. **The binary is newer than the server.** A new store binary reaches phones before an org upgrades its server. Each such phone gets 426 until the upgrade. The design has no answer other than the text of the refusal (decision 13).
2. **One upgrades.** The patch touches about 120 lines of each launcher. A One release that reorders that code costs a new patch and a full device run.
3. **The first failed update run of spike 1** still has no proved cause (spike 2 Q3).
4. **A release rollback and the schema.** The earlier bundle runs against the present schema. Nothing checks that they fit.
5. **`previous` can be another server's update.** The rule of section 11 keeps the app's screens closed then. A shell that does not follow the rule breaks it.
6. **The fingerprint's gaps** (F18).
7. **Real phones** (N7).

## 21. Results of the first probe

S0, 2026-12-07, Linux x64, the branch of this spec: `pnpm install --frozen-lockfile` in `e2e-native/fixture`, then `ferrobase build-native --app e2e-native/fixture --platform ios --plain-js --no-minify`, then a count of names in `bundle.js`.

| Name | Lines of `bundle.js` that hold it |
|---|---|
| `markLaunchSuccessful` | 4 |
| `launchCanRollBack` | 2 |
| `E_UPDATES_DISABLED` | 1 |

- The bundle holds the native file of One's launch proof (`launchProof.native.ts`: the function calls `native().markLaunchSuccessful`), not the empty web file.
- The router's root layout component calls it (`return markLaunchSuccessful();` in an effect), as in One's `useScreens.tsx` 436-439.
- The bundle holds One's native `Updates` object (the text `E_UPDATES_DISABLED` is in `src/platform/updates/index.native.ts` only).
- Not proved by this probe: that the call runs on a device with updates on, and that the native side then counts the launch (S1).

## 22. Corrections

2026-12-07, found when the plan (`docs/plans/2026-12-07-build-5c-ota.md`) was written:

| Section | Correction | Reason |
|---|---|---|
| 9, 12 | `ota embed` takes `--app <dir>` | Sections 10 and 16 say that `ota embed` refuses an app whose installed One has no patch. The command had no app directory to read |
| 11, step 4 | An `E_UPDATES_REFUSED` whose body is no refusal of section 7 is `offline`, not `refused` | A 502 of a reverse proxy during a server restart, or the page of a captive portal, closed the screens of an app that runs the right update and can work offline |
| 11 | At most one reload for one update id | Section 1 promises no loop. Changes 7 and 8 stop a loop of failed launches; nothing stopped a loop of reloads when the launcher does not start the update that the module fetched |
| 8, "Import" | An update directory is verified with `manifest.json` permitted | `read_native_manifest` refuses a file that `native.json` does not list, and the store puts `manifest.json` into the directory |

2026-12-07, found by the review of the launcher patch (Task 1, fix round 1):

| Section | Correction | Reason |
|---|---|---|
| 6, 13 | The grammar of each field of the update id (no control character; a hash is 43 characters of base64url) | The fields are joined by a line feed with no length prefix: two different asset lists gave one id |
| 10 (change 6), 14 | When the server names the running update, `selected` becomes it (nil for the embedded bundle) | After a release rollback, a phone with the bad release staged launched it at the next start |
| 13, 14 | A manifest of another `runtimeVersion` is refused (`E_UPDATES_CHECK` from `check()`, `E_UPDATES_FETCH` from `fetch()`, as each other refused manifest) | One answered `none`, and the app opened its screens for a server that did not name the running update |
| 10 (changes 4, 5) | A body that is not valid UTF-8 is refused, not decoded leniently | The two platforms decoded bad bytes differently |
| 10 (change 1) | One rule for the URL file: an unreadable file or an empty text is "no URL"; trim of ASCII space, tab, CR, LF only; a small URL grammar | The two platforms read the file differently |
| 10 (change 8) | An entry of a later time than now leaves the refused list; a bad entry is dropped; a state file without `refused` is invalid | A clock that was set back kept the app closed; one bad entry discarded the whole state |

2026-12-10, found by the review of Tasks 7 and 8 (One's iOS link set):

| Section | Correction | Reason |
|---|---|---|
| 5 (F18), 16 | `build-native` refuses an iOS bundle that uses a One feature group that the app's `ios/one-link-set.json` does not link (`ios_group_not_linked`, `ios_link_set_invalid`). Interim: the exact link set in the fingerprint is plan Task 20a | An update that starts to use a new group had the binary's fingerprint, but the native code of the group is not in an iOS release binary |
| 5 (F18) | Each file of an autolinked package is an input unless a deny list names it (in place of a list of native extensions) | The extension list missed native inputs: `AndroidManifest.xml`, `res/**/*.xml`, ProGuard files, `.aar`, `.jar`, `.so`, `.aidl`, `PrivacyInfo.xcprivacy`, `Info.plist`, `.xcframework` binaries, `.a`, `.xib`, `.modulemap`, `.metal`, `.hh`, `.cxx`, `.S`, upper-case `.CPP` (review of Task 9) |

2026-12-10, Task 20a (rulings of the reviews of Tasks 7, 8 and 10):

| Section | Correction | Reason |
|---|---|---|
| 5 (F18), 6, 16, 17, 19 | One's iOS link set is a line of the iOS fingerprint (the binary's from `ios/one-link-set.json`, an update's from its bundle), computed by a port of One's analysis and member rewrite with vectors of One's code; the binary records its link set, and the server and `ota publish` check an update against that record; the interim guard is deleted | The guard's key scan had no `all` state, found false groups, and refused nothing with no `ios/one-link-set.json` (review of Task 10) |
| 6 | The iOS native build runs One's member rewrite (iOS only) | Without it One's object stays in the bundle, and the SDK frameworks of the bundle are not those that One's prebuild writes for the binary (13 for the generated app, where One finds none) |

2026-12-10, the review of Task 11:

| Section | Correction | Reason |
|---|---|---|
| 8 | The import syncs each file and directory; an import of an id whose directory does not verify deletes it and imports again; a copy that does not verify is `ota_bundle_invalid`; `updates/` is no symlink; an empty extra directory fails the verification; only a missing update is `ota_unknown_update` | After a power loss an update could hold short files, and the store refused that id for good; other errors had the wrong code |
| 5 (F18) | A codegen source is an input of both platforms wherever it is, also below `ios/`, `android/`, a build, hidden or `node_modules` directory | A spec below `ios/` changed only the iOS value: a false "equal" on Android |
| 5 (F18), 10 | The patch of One also changes One's link-set analysis (change 11): a re-export of `One`, a namespace given to a place that does not read it, and decorators count; the port and the vectors follow the patched One | A re-export through an app module, `use(N.One.iOS)`, `({ ...One.iOS })` and `@One.Camera()` gave no group: a false "equal" fingerprint that One's own analysis has too (review of Task 20a) |
| 6 (decision 28), 16 | The binary's record is read from what the Release pod compiled (the xcconfig flags), and `ota embed` refuses a compiled set that is not the set of `ios/one-link-set.json` (`ios_link_set_mismatch`) | The record came from the file, which is what `one prebuild` wrote, not what Xcode compiled (review of Task 20a) |
| 6, F18 | A debug binary's iOS line is `ios-link-set all` (`fingerprint --configuration debug`) | Debug and release binaries had one value but other records (review of Task 20a) |
| 8 | The store directory is synced after the first creation of `updates/` and after the deletion of a `tmp-` entry or of an update by a failed import or a sweep | A power loss could lose a new `updates/` entry or bring back a deleted entry (review of Task 20a) |
| 9, 16 | `ota register` keeps a binary's link-set record (`<data>/ota/binaries/ios/<fingerprint>.json`); `ota retire` of a line that does not exist is `ota_unknown_line` | The record had no command; a retire with a wrong fingerprint must not pass as done (Task 13) |
| 5 (F18), 10 | The link-set analysis of the patch has a closed list of safe uses of a namespace; each other use is every group (change 11) | Each form that the analysis did not list counted as safe: an exported alias, `import O = require('one')`, `` require(`one`) ``, `<One />` gave a false "equal" (review of Task 12) |
| 8 | A read of the index also checks that each release names an update of the store filed under its own platform and fingerprint with its bundle id, and that `releasedAt` and `bundleId` have their strict forms; the repair of a damaged update replaces its files in place after the new copy verifies; a failed sync after the rename of the index leaves the change done (a warning) and the sweep runs; `<data>` is synced after `<data>/ota` is made | An index could name an absent or misfiled update; a crash in a repair could leave the index naming an absent update; a reported failure could hide a live index (review of Task 12) |
| 8, 9, 16 | Readers take the shared lock; a damaged update stops only a publish and a server load; `rollback` of a retired line is `line_retired` and of an unknown fingerprint `ota_unknown_line`; `ota register --replace` with an audit line | A read raced with a sweep (2 false `ota_store_invalid` in 8,533 reads); one damaged update blocked `retire` and `status`; a rollback moved `current` of a retired line; a damaged record could not be replaced (review of Task 13) |
| 5 (F18), 10 | The analysis of the patch has tighter safe places (an assignment only as a statement, `await` only on `import('one')`, a static read only of a step, a catalog name or a member that the member rewrite resolves, `require` only as a direct call), and the plugin counts every group for a module that the member rewrite cannot follow | More forms gave a false "equal": `(a = One)`, `await One`, `One.valueOf()`, `const r = require` (review of Task 13). A static read of catalog names only made `One.Updates` and `One.FileSystem` `all`, and the fixture's iOS build failed (ruling (b), review of Task 14) |
| 8, 9 | Each `ota` command and each server start reconcile the file `generation` with the index's own `generation` (the file is written again in either direction; `ota status` does not reconcile: final review, S3); the server keeps the index's own generation of what it loaded and loads again for a file of another pair, in either direction; the window that is left is stated | A change that stopped between its two renames stayed unseen by a running server until the next change, and a call that changed nothing was the only repair (review of Task 14) |
| 8 | `serve` sets the line of each fingerprint that it builds active again (one warning when the line was inactive) and still never moves `current` | A server that built A, then B, then A again gave its own binary of A a 426 (concern 2 of Task 12; ruling 2026-12-10) |
| 7, 8, 9, 16 | The server fails closed: a load that fails leaves no index (503 `ota_unavailable`), never the old one; the load works line by line (a retired line is not verified; a line whose current release does not verify is closed alone); a damaged store does not stop `serve` (the start said "the store does not verify: stop" before); a generation that goes back loads; one load at a time in a task of its own; `ota register` refuses a record that a live release does not fit (`ota_record_conflict`); a gone asset is 404; the debug field is `length`; `If-None-Match` checks each value; `hbc-<n>` has no leading zero; the window of a record write is stated | A failed reload kept the old map, so a retire or a rollback had no effect; one damaged release stopped each server start and no command repaired it; a narrower record replaced a record that a live release needed; a restored backup was not seen (review of Task 14) |
| 9, 16 | `ota embed` takes `--record-out <file>` (necessary for an iOS bundle) and `--debug`; `ota patch` refuses an app with no One (`package_missing`); both print the warning `worklets_reload_crash` | The record needs a path that is not in the bundle directory (`read_native_manifest` refuses a file that `native.json` does not list); a patch for an app with no One cannot be installed (Task 16) |
| 8, 9, 16 | The generation is a pair (counter and a random nonce of each change) in the index and the file; `serve` never sets another line inactive (a new line of `ota publish` does, with a `warn` line), a `--prebuilt-native` bundle of another fingerprint than the app's is a `warn` line, and the `ios_link_set_missing` stop names both fingerprints when `ios/one-link-set.json` is another set; a release rollback and a new record check the release against the record (`ota_record_conflict`), also a release whose `native.json` does not read; `--replace "all"` warns; `index.json` is read up to 64 MiB; a ready line with no loaded line is an `error` line, not a stop | A counter that came back to the loaded number was not seen; a `serve` release retired a line that the operator published, with no message; a rollback restored a release that the record no longer holds (review of Task 15) |

2026-12-11, the ruling after Task 19:

| Section | Correction | Reason |
|---|---|---|
| 10 (change 10), 11 | With no URL, `select()` launches the embedded bundle and clears `selected` and `previous` (the pure function `launch`, with vectors) | `disconnectUpdates` left the app on the update that it selected last: the screens stayed closed (`no-server`) over another server's code, and review 18 asked for a reset to the bundle of the binary |
| 5 (F18), 12 | A native file of an installed package that One's prebuild patched (it keeps the installed bytes as `<file>.vxrn.original`) is an input with its installed bytes | The fingerprint after the prebuild was another value (React Native's `RCTTurboModule.mm`): `ota embed` after the binary build refused the binary's own bundle (`ota_fingerprint_mismatch`; found by the first `build-binaries.sh ios` of Task 20) |

2026-12-11, Task 21 (the ruling after Task 20 and the review of Task 20):

| Section | Correction | Reason |
|---|---|---|
| 5 (F18) | A `.vxrn.original` is trusted only when the installed One version's table has the file, the original is a regular file in the package with the published bytes, and the file is vxrn's patch of it; else the file counts with its own bytes | A hand edit next to a hand-made original (or a genuine one), or a link to a file out of the package, gave the value of the clean install: a false "equal" |
| 10 | A download whose manifest URL changed before it ends records and selects nothing (`keepsFetch`) | A connect to another server during a download selected the old server's update for the next start |
| 11, 13 | `confirmConnect` is a convention for the app's own code, not a security boundary | The app's code can call `connectUpdates` with any URL; only a link is kept from changing the server by itself |
| Status, 2, 5 | Part 5c is built; each row of "Not proved" has its result | Task 21 |

2026-12-11, the fix pass after the final review:

| Section | Correction | Reason |
|---|---|---|
| 8, 9 | A missing `index.json` in a store whose file `generation` is above 0, or whose `updates/` has an entry, is `ota_store_invalid`; a change writes the empty index before the first update; `ota status` writes nothing and does not reconcile | The store read a lost index as empty: `ota status` deleted the file `generation`, and a publish swept every update (final review, S3) |
| 8 | A release whose update directory is missing does not stop a release; a publish or a `serve` release to its line replaces it; the server closes that line only | An index put back from a backup that named a swept update blocked each publish and each `serve` release, so the store could not be repaired (final review, S4) |
| 7, 8, 9 | `ota register` of the same record again commits the index with the next generation; a server load reads the file `generation` under the shared lock, with the index; `ota register` with `"all"` warns as `--replace` does | A register that stopped between its record and its commit could not be committed by a second run; a change between the two reads of a load gave it the file of one change and the index of another; only `--replace "all"` warned (final review, S7, S8) |
| 7, 8 | A verified update keeps the stamp (size, modification time, inode) of each file; a load that keeps it and each asset answer check the stamp, and a changed file is hashed again (other bytes fail closed) | A file that changed on the disk after its verification was served, and each later load kept the update as verified (final review, S6) |
| 7, 9 | `serve` reserves `/ota/v1` only with a native flag, or when the store has a line at start (or does not load); only then the ready line has `updates` | Each `serve` took the prefix from the web app, also a server that serves no updates (final review, S10) |
| 10, 11, 13 | `select()` refuses an update that it drops before its first proven launch (`launchPlace`); `E_UPDATES_BAD_UPDATE` follows the pair rule (`offline`, `usable: true` with the last current pair; else `refused` `bad_update`) | A staged update that `select()` dropped (a hash that fails on the device) kept the reload guard: each start was `offline` `E_UPDATES_NOT_APPLIED` with `usable: false`, for good (final review, S1) |
| 10 | The decisions of the glue (`servedVerdict`, `usableFields`, `finishAction`) are in the pure block, with vectors; `bytecodeFits` refuses a bytecode launch file of a manifest with no numeric `bytecodeVersion` | The runtime-version compare of the manifest answer, the early return of `keepsFetch` and the gate of `contentVerdict` had no test (a mutant passed); a manifest with no version let any bytecode through (final review, S2, S5) |
